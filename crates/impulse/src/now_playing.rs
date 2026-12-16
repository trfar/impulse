//! Full-player view as its own entity: big artwork, track info, the control
//! row (heart/shuffle/prev/play/next/repeat/queue), progress and volume.
//!
//! Efficiency: same play as [`crate::header::Header`] — `render` reads only a
//! shared snapshot (`Rc<RefCell<..>>`), never `AppState`, so the view is not
//! auto-tracked. A gated observer syncs the snapshot on each AppState
//! notification and only dirties the view when a displayed field changed;
//! the Track is only cloned when its id actually changes, so 4 Hz position
//! ticks cost a few field comparisons instead of allocations.

use crate::app::events::PlaybackState;
use crate::app::image_cache::BoundedImageCache;
use crate::app::state::AppState;
use crate::app::Controller;
use crate::icons;
use crate::shell::{art_placeholder, format_duration, set_volume, stream_now};
use crate::theme::Theme;
use gpui::{
    div, img, px, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, StyledImage, Window,
};
use impulse_core::Track;
use impulse_player::{PlaybackState as EnginePlayback, Repeat};
use impulse_server::{hi_res_variant, HI_RES_MAX_SIDE};
use std::cell::RefCell;
use std::rc::Rc;

/// Display fields snapshotted out of AppState.
struct NowSnapshot {
    track: Option<Track>,
    playback: PlaybackState,
    position: std::time::Duration,
    volume: f32,
    shuffle: bool,
    repeat: Repeat,
    queue_open: bool,
    /// Hi-res album-art URL: the current track's queue-thumbnail URL rewritten
    /// to [`HI_RES_MAX_SIDE`]. Recomputed only when the track id moves, so
    /// position ticks never allocate.
    hi_res_url: Option<String>,
    /// Mirrors [`AppState::hi_res_epoch`]. A bump forces one re-render that
    /// re-checks the disk cache, so freshly prefetched art swaps in even while
    /// paused (no position ticks to repaint at 4 Hz).
    hi_res_epoch: u64,
}

impl NowSnapshot {
    fn sync_from(&mut self, s: &AppState) -> bool {
        // Compare cheap fields first; only clone the Track when its id moved.
        let track_same = match (&self.track, &s.current_track) {
            (None, None) => true,
            (Some(a), Some(b)) => a.id == b.id,
            _ => false,
        };
        let epoch_same = self.hi_res_epoch == s.hi_res_epoch;
        // The hi-res URL is only recomputed when the track changes; an epoch
        // bump keeps the same URL but still forces a repaint (the bytes may
        // have just landed on disk).
        let next_hi_res_url = if track_same {
            None
        } else {
            s.current_track
                .as_ref()
                .and_then(|t| t.image_url.as_deref())
                .and_then(|u| hi_res_variant(u, HI_RES_MAX_SIDE))
        };
        let hi_res_url_changed = match &next_hi_res_url {
            Some(u) => Some(u) != self.hi_res_url.as_ref(),
            None => false,
        };
        let changed = self.playback != s.playback_state
            || self.position != s.position
            || (self.volume - s.volume).abs() > 0.001
            || self.shuffle != s.shuffle
            || self.repeat != s.repeat
            || self.queue_open != s.queue_open
            || !track_same
            || !epoch_same
            || hi_res_url_changed;
        if !changed {
            return false;
        }
        self.playback = s.playback_state;
        self.position = s.position;
        self.volume = s.volume;
        self.shuffle = s.shuffle;
        self.repeat = s.repeat;
        self.queue_open = s.queue_open;
        self.hi_res_epoch = s.hi_res_epoch;
        if !track_same {
            self.track = s.current_track.clone();
            self.hi_res_url = next_hi_res_url;
        }
        true
    }
}

pub struct NowPlaying {
    controller: Controller,
    snapshot: Rc<RefCell<NowSnapshot>>,
    /// Hi-res art cache this view's `img` is scoped to (see [`Render`]).
    hi_res_cache: Entity<BoundedImageCache>,
}

impl NowPlaying {
    pub fn new(
        controller: Controller,
        app_state: Entity<AppState>,
        hi_res_cache: Entity<BoundedImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = Rc::new(RefCell::new(NowSnapshot {
            track: app_state.read(cx).current_track.clone(),
            playback: app_state.read(cx).playback_state,
            position: app_state.read(cx).position,
            volume: app_state.read(cx).volume,
            shuffle: app_state.read(cx).shuffle,
            repeat: app_state.read(cx).repeat,
            queue_open: app_state.read(cx).queue_open,
            hi_res_url: app_state
                .read(cx)
                .current_track
                .as_ref()
                .and_then(|t| t.image_url.as_deref())
                .and_then(|u| hi_res_variant(u, HI_RES_MAX_SIDE)),
            hi_res_epoch: app_state.read(cx).hi_res_epoch,
        }));
        let me = Self {
            controller,
            snapshot: snapshot.clone(),
            hi_res_cache,
        };

        cx.observe(&app_state, {
            let snapshot = snapshot.clone();
            let app_state = app_state.clone();
            move |_, _, cx| {
                let s = app_state.read(cx);
                let mut snap = snapshot.borrow_mut();
                if snap.sync_from(s) {
                    drop(snap);
                    cx.notify();
                }
            }
        })
        .detach();

        me
    }
}

impl Render for NowPlaying {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");
        let snap = self.snapshot.borrow();

        let Some(track) = snap.track.as_ref() else {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(theme.fg_dim)
                .child("Nothing playing")
                .into_any_element();
        };

        let is_playing = snap.playback == PlaybackState::Playing;
        let (progress, time_current, time_total) = if track.duration.as_millis() > 0 {
            let frac = (snap.position.as_secs_f32() / track.duration.as_secs_f32()).clamp(0.0, 1.0);
            (
                frac,
                format_duration(snap.position),
                format_duration(track.duration),
            )
        } else {
            (0.0f32, "0:00".to_string(), "0:00".to_string())
        };
        let filled = (snap.volume * 10.0).round() as usize;

        // Small round control buttons; `color` tints the glyph.
        macro_rules! ctl {
            ($id:expr, $glyph:expr, $color:expr, $click:expr) => {{
                div()
                    .id($id)
                    .debug_selector(|| $id.into())
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded_full()
                    .p(px(8.0))
                    .on_click($click)
                    .child(icons::icon($glyph, 20.0, $color))
            }};
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_5()
            .p(px(32.0))
            // Scope this subtree's `img` to the hi-res cache: the shell's
            // outer scope serves grid thumbnails, and the 1200px sleeve must
            // not compete with them for that budget (or resolve from it).
            .image_cache(self.hi_res_cache.clone())
            // Album art
            .child(match snap.hi_res_url.clone() {
                Some(url) => img(url)
                    .with_fallback(move || {
                        art_placeholder(theme, 440.0, 12.0, false, "♫", 64.0, theme.bg2)
                    })
                    .w(px(440.0))
                    .h(px(440.0))
                    .rounded(px(12.0))
                    .into_any_element(),
                None => art_placeholder(theme, 440.0, 12.0, false, "♫", 64.0, theme.bg2),
            })
            // Track info
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(28.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.fg)
                            .child(track.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(17.0))
                            .text_color(theme.fg_dim)
                            .child(track.artist.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(theme.comment)
                            .child(track.album.clone()),
                    ),
            )
            // Control row
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(ctl!("np-heart", icons::HEART, theme.fg_dim, |_, _, _| {
                        // TODO: like/unlike track
                    }))
                    .child(ctl!(
                        "np-shuffle",
                        icons::SHUFFLE,
                        if snap.shuffle {
                            theme.ember
                        } else {
                            theme.fg_dim
                        },
                        |_, _, cx| {
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                s.shuffle = !s.shuffle;
                                s.dirty.controls_changed = true;
                            }
                            let on = cx
                                .try_read_global::<AppState>()
                                .map(|s| s.shuffle)
                                .unwrap_or(false);
                            if on {
                                // Re-shuffle the engine queue and mirror the
                                // new order into AppState so the queue panel
                                // stays consistent.
                                if let (Some(order), Some(mut s)) = (
                                    crate::app::engine::with(|e| {
                                        e.queue_mut().shuffle();
                                        e.queue_mut().tracks().to_vec()
                                    }),
                                    cx.try_mut_global::<AppState>(),
                                ) {
                                    s.play_queue = order;
                                    s.dirty.queue_changed = true;
                                }
                            }
                        }
                    ))
                    .child(ctl!("np-prev", icons::SKIP_BACK, theme.fg_dim, {
                        let controller = self.controller.clone();
                        move |_, _, cx| {
                            let prev = crate::app::engine::with(|e| e.previous()).flatten();
                            if let Some(t) = prev {
                                stream_now(&controller, t, cx);
                            }
                        }
                    }))
                    .child(
                        div()
                            .id("np-play-pause")
                            .debug_selector(|| "np-play-pause".into())
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .rounded_full()
                            .bg(theme.fg)
                            .p(px(14.0))
                            .on_click(|_, _, _| {
                                crate::app::engine::with(|engine| match engine.state() {
                                    EnginePlayback::Playing => engine.pause(),
                                    _ => engine.resume(),
                                });
                            })
                            .child(icons::icon(
                                if is_playing {
                                    icons::PAUSE
                                } else {
                                    icons::PLAY
                                },
                                28.0,
                                theme.bg_deep,
                            )),
                    )
                    .child(ctl!("np-next", icons::SKIP_FWD, theme.fg_dim, {
                        let controller = self.controller.clone();
                        move |_, _, cx| {
                            let next = crate::app::engine::with(|e| e.next_track()).flatten();
                            if let Some(t) = next {
                                stream_now(&controller, t, cx);
                            }
                        }
                    }))
                    .child(ctl!(
                        "np-repeat",
                        match snap.repeat {
                            Repeat::One => icons::REPEAT_ONE,
                            _ => icons::REPEAT,
                        },
                        if snap.repeat == Repeat::Off {
                            theme.fg_dim
                        } else {
                            theme.ember
                        },
                        |_, _, cx| {
                            let next = if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                s.repeat = match s.repeat {
                                    Repeat::Off => Repeat::All,
                                    Repeat::All => Repeat::One,
                                    Repeat::One => Repeat::Off,
                                };
                                s.dirty.controls_changed = true;
                                s.repeat
                            } else {
                                return;
                            };
                            crate::app::engine::with(|e| e.queue_mut().set_repeat(next));
                        }
                    ))
                    .child(ctl!(
                        "np-queue",
                        icons::LIST,
                        if snap.queue_open {
                            theme.ember
                        } else {
                            theme.fg_dim
                        },
                        |_, _, cx| {
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                s.queue_open = !s.queue_open;
                            }
                        }
                    )),
            )
            // Progress bar with time labels
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w(px(560.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.comment)
                            .child(time_current),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .h(px(6.0))
                            .rounded(px(3.0))
                            .bg(theme.bg3)
                            .overflow_hidden()
                            .child(div().h(px(6.0)).flex_grow(progress).bg(theme.ember))
                            .child(div().h(px(6.0)).flex_grow(1.0 - progress)),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.comment)
                            .child(time_total),
                    ),
            )
            // Volume
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icons::icon(
                        if snap.volume > 0.5 {
                            icons::VOLUME
                        } else {
                            icons::VOLUME_LOW
                        },
                        20.0,
                        theme.fg_dim,
                    ))
                    .child(
                        div()
                            .flex()
                            .w(px(160.0))
                            // Taller hit area than the 17px ticks so
                            // near-misses above/below still land.
                            .h(px(36.0))
                            .children((0..10usize).map(|i| {
                                let active = i < filled;
                                div()
                                    .id(("np-vol-seg", i))
                                    .flex_1()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .on_click(move |_, _, cx| set_volume((i + 1) as f32 / 10.0, cx))
                                    .child(
                                        div()
                                            .w(px(4.0))
                                            .h(px(17.0))
                                            .rounded(px(1.0))
                                            .bg(if active { theme.ember } else { theme.gutter }),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .id("np-vol-max")
                            .flex()
                            .items_center()
                            .h_full()
                            .w(px(28.0))
                            .cursor_pointer()
                            .on_click(|_, _, cx| set_volume(1.0, cx)),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Depth, Theme};
    use gpui::{
        context::{AppContextEntity, AppContextGlobal},
        TestAppContext,
    };

    fn setup() -> (TestAppContext, Entity<AppState>, Entity<BoundedImageCache>) {
        let cx = TestAppContext::single();
        let (app_state, hi_cache) = cx.update(|cx| {
            let theme = cx.new(|_| Theme::dark(Depth::Hard));
            cx.insert_global_by_type(theme);
            let s = cx.new(|_| AppState::default());
            cx.insert_global_by_type(s.clone());
            let hi_disk = impulse_server::ImageCache::open(
                std::env::temp_dir().join("impulse-now-playing-test-hi"),
            );
            let hi_cache = BoundedImageCache::hires_entity(cx, hi_disk);
            (s, hi_cache)
        });
        (cx, app_state, hi_cache)
    }

    /// The view renders from the snapshot only: unrelated AppState churn must
    /// leave it alone, while displayed fields must land in the snapshot.
    #[test]
    fn snapshot_covers_displayed_fields_only() {
        let (cx, app_state, hi_cache) = setup();
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let now = cx.update(|cx| {
            cx.new(|cx| {
                NowPlaying::new(
                    Controller::new(cmd_tx),
                    app_state.clone(),
                    hi_cache.clone(),
                    cx,
                )
            })
        });

        // Unrelated state (artists list) must not dirty the snapshot.
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.artists.push(impulse_core::Artist {
                    id: impulse_core::ItemId::new("artist-1"),
                    source: impulse_core::SourceId::jellyfin("test"),
                    name: "Someone".into(),
                    album_count: Some(1),
                    biography: None,
                    image_url: None,
                });
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let snap = now.read(cx).snapshot.borrow();
            assert!(
                snap.track.is_none(),
                "library data must not touch the snapshot"
            );
            assert_eq!(snap.playback, PlaybackState::Stopped);
        });

        // Displayed control fields must reach the snapshot.
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.playback_state = PlaybackState::Playing;
                s.shuffle = true;
                s.repeat = Repeat::All;
                s.queue_open = false;
                s.volume = 0.3;
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let snap = now.read(cx).snapshot.borrow();
            assert_eq!(snap.playback, PlaybackState::Playing);
            assert!(snap.shuffle);
            assert_eq!(snap.repeat, Repeat::All);
            assert!(!snap.queue_open);
            assert!((snap.volume - 0.3).abs() < 0.001);
        });

        // An epoch bump (hi-res art landed on disk) must reach the snapshot
        // even when no other displayed field moved — it forces the sleeve to
        // re-check disk and swap in the freshly prefetched bytes.
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.hi_res_epoch += 1;
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(now.read(cx).snapshot.borrow().hi_res_epoch, 1);
        });
    }
}
