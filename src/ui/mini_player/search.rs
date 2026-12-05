use std::time::Duration;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, InteractiveElement, IntoElement,
    ParentElement, ScrollWheelEvent, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, div, px,
};

use super::MiniPlayer;
use crate::api::ytdlp;
use crate::model::{Playlist, Track, looks_like_url};
use crate::runtime;
use crate::state::player::PlayState;
use crate::state::search::{SearchMode, SearchStore};
use crate::ui::components::smooth_scroll::SmoothScroll;
use crate::ui::components::spinner::{spinner_fill, spinner_sized};
use crate::ui::components::text_input::{TextInput, TextInputEvent};
use crate::ui::components::track_row::thumbnail;
use crate::ui::icons::{Icon, icon};
use crate::ui::pages::search::message;
use crate::ui::theme;

const NOTICE_TIME: Duration = Duration::from_millis(2500);
const ERROR_TIME: Duration = Duration::from_millis(5000);

pub(super) struct TraySearch {
    input: Entity<TextInput>,
    store: Entity<SearchStore>,
    pub(super) showing: bool,
    pub(super) scroll: SmoothScroll,
    loading_playlist: Option<(String, Task<()>)>,
    notice: Option<(SharedString, bool)>,
    notice_task: Option<Task<()>>,
}

impl TraySearch {
    pub(super) fn new(cx: &mut Context<MiniPlayer>) -> Self {
        let input = cx.new(|cx| TextInput::new("Search or paste a link", cx));
        let store = cx.new(|_| SearchStore::without_channels());
        cx.subscribe(&input, |this, _, ev: &TextInputEvent, cx| match ev {
            TextInputEvent::Submit => this.submit_search(cx),
            TextInputEvent::Cancel => this.close_search(cx),
            TextInputEvent::Changed => {}
        })
        .detach();
        cx.observe(&store, |this, store, cx| {
            let store = store.read(cx);
            let ids: Vec<String> = store
                .results
                .iter()
                .map(|t| t.id.clone())
                .chain(store.playlists.iter().map(|p| p.thumb_id.clone()))
                .filter(|id| !id.is_empty())
                .collect();
            this.stores.thumbs.update(cx, |t, cx| {
                for id in &ids {
                    t.ensure(id, cx);
                }
            });
            cx.notify();
        })
        .detach();
        Self {
            input,
            store,
            showing: false,
            scroll: SmoothScroll::new(),
            loading_playlist: None,
            notice: None,
            notice_task: None,
        }
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<MiniPlayer>) {
        self.showing = false;
        self.notice = None;
        self.input.update(cx, |input, cx| input.select_all(cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }
}

impl MiniPlayer {
    fn submit_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let (bin, limit) = {
            let p = &self.stores.prefs.read(cx).prefs;
            (p.ytdlp_path.clone(), p.search_limit)
        };
        self.search.showing = true;
        self.search.notice = None;
        self.search.scroll.reset();
        self.search.store.update(cx, |s, cx| {
            if looks_like_url(&query) {
                s.set_mode(SearchMode::Videos, cx);
            }
            s.run(query, bin, limit, cx).detach();
        });
        cx.notify();
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search.showing = false;
        cx.notify();
    }

    fn notify_in_popup(
        &mut self,
        text: impl Into<SharedString>,
        error: bool,
        cx: &mut Context<Self>,
    ) {
        self.search.notice = Some((text.into(), error));
        let time = if error { ERROR_TIME } else { NOTICE_TIME };
        self.search.notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(time).await;
            this.update(cx, |this, cx| {
                this.search.notice = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn play_result(&mut self, ix: usize, cx: &mut Context<Self>) {
        let tracks = self.search.store.read(cx).results.clone();
        self.search.loading_playlist = None;
        self.stores
            .player
            .update(cx, |p, cx| p.play_tracks_in_place(tracks, ix, cx));
        self.close_search(cx);
    }

    fn play_playlist(&mut self, playlist: &Playlist, cx: &mut Context<Self>) {
        if matches!(&self.search.loading_playlist, Some((id, _)) if *id == playlist.id) {
            return;
        }
        let bin = self.stores.prefs.read(cx).prefs.ytdlp_path.clone();
        let id = playlist.id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result =
                runtime::run(async move { ytdlp::playlist_videos(&bin, &id, 1, ytdlp::ALL).await })
                    .await;
            this.update(cx, |this, cx| {
                this.search.loading_playlist = None;
                match result {
                    Ok(page) if page.tracks.iter().any(|t| !t.unavailable) => {
                        this.stores
                            .player
                            .update(cx, |p, cx| p.play_all_in_place(page.tracks, cx));
                        this.close_search(cx);
                    }
                    Ok(_) => this.notify_in_popup("Nothing here is playable.", true, cx),
                    Err(e) => {
                        tracing::warn!("loading the playlist failed: {e}");
                        this.notify_in_popup(e.to_string(), true, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.search.loading_playlist = Some((playlist.id.clone(), task));
        cx.notify();
    }

    pub(super) fn search_box(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .h(px(32.0))
            .pl(px(12.0))
            .pr(px(4.0))
            .rounded_full()
            .bg(theme::bg_panel())
            .border_1()
            .border_color(theme::border_subtle())
            .child(icon(Icon::Search, px(14.0)).text_color(theme::text_muted()))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                        if this.search.store.read(cx).searched {
                            this.search.showing = true;
                            cx.notify();
                        }
                    }))
                    .child(self.search.input.clone()),
            )
            .children(self.search.showing.then(|| {
                round_button("mini-search-close", Icon::Close, 14.0)
                    .on_click(cx.listener(|this, _, _, cx| this.close_search(cx)))
            }))
    }

    pub(super) fn search_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let store = self.search.store.read(cx);
        let mode = store.mode;
        let loading = store.loading;
        let error = store.error.clone();
        let playlist_mode = mode == SearchMode::Playlists;
        let rows = if playlist_mode {
            self.playlist_rows(cx)
        } else {
            self.video_rows(cx)
        };

        let body = if !rows.is_empty() {
            div()
                .id("mini-results")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.search.scroll.handle)
                .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                    if this.search.scroll.on_wheel(ev) {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .children(rows)
                .into_any_element()
        } else if loading {
            spinner_fill().into_any_element()
        } else {
            let empty = if playlist_mode {
                "No playlists found"
            } else {
                "No results"
            };
            message(error.unwrap_or_else(|| empty.to_string())).into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(6.0))
                    .child(self.chip("mini-videos", "Videos", SearchMode::Videos, mode, cx))
                    .child(self.chip(
                        "mini-playlists",
                        "Playlists",
                        SearchMode::Playlists,
                        mode,
                        cx,
                    )),
            )
            .child(body)
            .child(self.now_playing_strip(cx))
    }

    fn chip(
        &self,
        id: &'static str,
        label: &'static str,
        mode: SearchMode,
        current: SearchMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = mode == current;
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(22.0))
            .px(px(10.0))
            .rounded_full()
            .cursor_pointer()
            .text_size(px(11.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(if active {
                theme::on_accent()
            } else {
                theme::text_muted()
            })
            .bg(if active {
                theme::accent()
            } else {
                theme::bg_panel()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.search.store.read(cx).mode != mode {
                    this.search.scroll.reset();
                    this.search.store.update(cx, |s, cx| s.set_mode(mode, cx));
                    cx.notify();
                }
            }))
            .child(label)
    }

    fn video_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let playing_id = self.stores.player.read(cx).current().map(|t| t.id.clone());
        let results: Vec<Track> = self.search.store.read(cx).results.clone();
        results
            .into_iter()
            .enumerate()
            .map(|(ix, track)| {
                let current = playing_id.as_ref() == Some(&track.id);
                let thumb = self.stores.thumbs.read(cx).get(&track.id);
                row(("mini-video", ix))
                    .child(
                        row_target(("mini-video-play", ix))
                            .on_click(cx.listener(move |this, _, _, cx| this.play_result(ix, cx)))
                            .child(thumbnail(thumb, 56.0, 32.0))
                            .child(labels(&track.title, &track.channel, current)),
                    )
                    .child(
                        round_button(("mini-video-add", ix), Icon::Plus, 16.0).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.stores
                                    .player
                                    .update(cx, |p, cx| p.enqueue(track.clone(), cx));
                                this.notify_in_popup("Added to queue", false, cx);
                            }),
                        ),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn playlist_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let playlists = self.search.store.read(cx).playlists.clone();
        playlists
            .into_iter()
            .enumerate()
            .map(|(ix, playlist)| {
                let thumb = self.stores.thumbs.read(cx).get(&playlist.thumb_id);
                let busy =
                    matches!(&self.search.loading_playlist, Some((id, _)) if *id == playlist.id);
                let target = row_target(("mini-playlist-play", ix))
                    .child(thumbnail(thumb, 56.0, 32.0))
                    .child(labels(&playlist.title, &playlist.owner, false))
                    .on_click(cx.listener(move |this, _, _, cx| this.play_playlist(&playlist, cx)));
                row(("mini-playlist", ix))
                    .child(target)
                    .children(busy.then(|| spinner_sized(16.0)))
                    .into_any_element()
            })
            .collect()
    }

    fn now_playing_strip(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let player = self.stores.player.read(cx);
        let state = player.state;
        let current = player.current();
        let enabled = current.is_some() && state != PlayState::Loading;
        let (text, color) = match &self.search.notice {
            Some((text, true)) => (text.clone(), theme::error()),
            Some((text, false)) => (text.clone(), theme::accent()),
            None => (
                current.map_or("Nothing playing".into(), |t| t.title.clone().into()),
                theme::text_muted(),
            ),
        };
        let glyph = if state == PlayState::Playing {
            Icon::Pause
        } else {
            Icon::Play
        };
        let mut play =
            round_button("mini-strip-play", glyph, 16.0).opacity(if enabled { 1.0 } else { 0.35 });
        if enabled {
            play = play.on_click(cx.listener(|this, _, _, cx| {
                this.stores.player.update(cx, |p, cx| p.toggle(cx));
            }));
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(color)
                    .child(text),
            )
            .child(play)
    }
}

fn row(id: (&'static str, usize)) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .h(px(42.0))
        .px(px(4.0))
        .rounded(px(8.0))
        .hover(|s| s.bg(theme::bg_row_hover()))
}

fn row_target(id: (&'static str, usize)) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
}

fn labels(title: &str, subtitle: &str, current: bool) -> impl IntoElement + use<> {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if current {
                    theme::accent()
                } else {
                    theme::text()
                })
                .child(title.to_string()),
        )
        .child(
            div()
                .truncate()
                .text_size(px(10.0))
                .text_color(theme::text_muted())
                .child(subtitle.to_string()),
        )
}

fn round_button(
    id: impl Into<gpui::ElementId>,
    glyph: Icon,
    size: f32,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .rounded_full()
        .cursor_pointer()
        .hover(|s| s.bg(theme::hover()))
        .child(icon(glyph, px(size)).text_color(theme::text_muted()))
}
