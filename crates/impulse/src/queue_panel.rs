//! Collapsible queue panel for player mode: a virtualized list of the play
//! queue with current-track highlight, click-to-play and remove.
//!
//! Efficiency: `render` reads only a shared snapshot (`Rc<RefCell<..>>`),
//! never `AppState`. The observer only rebuilds the snapshot when
//! `queue_changed` or `track_changed` is set, so playback position ticks
//! never touch this view; the list is virtualized so only visible rows are
//! laid out.

use crate::app::state::AppState;
use crate::app::Controller;
use crate::icons;
use crate::shell::{art_placeholder, stream_now};
use crate::theme::Theme;
use gpui::{
    div, img, px, uniform_list, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, StyledImage, Window,
};
use impulse_core::{ItemId, Track};
use std::cell::RefCell;
use std::rc::Rc;

/// Fixed row height. The uniform_list contract: every row must be exactly
/// this or mid-render misalignment follows (it measures row 0).
const ROW_H: f32 = 56.0;
/// Panel width. ~20% wider than the original 400 so the queue reads as a
/// first-class "vertical tab" beside the now-playing pane.
const PANEL_W: f32 = 480.0;
/// Fixed hitbox for the per-row remove (X) button. Giving it a constant
/// width — and the row a definite width — keeps every X on one vertical
/// centerline a fixed distance from the panel's right edge, independent of
/// song-title length.
const REMOVE_HIT: f32 = 26.0;

/// Display fields snapshotted out of AppState.
struct QueueSnapshot {
    queue: Vec<Track>,
    current: Option<ItemId>,
}

pub struct QueuePanel {
    controller: Controller,
    snapshot: Rc<RefCell<QueueSnapshot>>,
}

impl QueuePanel {
    /// Test-only: current snapshot length, for cross-module verification tests.
    #[cfg(test)]
    pub(crate) fn snapshot_queue_len(&self) -> usize {
        self.snapshot.borrow().queue.len()
    }

    pub fn new(
        controller: Controller,
        app_state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = Rc::new(RefCell::new(QueueSnapshot {
            queue: app_state.read(cx).play_queue.clone(),
            current: app_state
                .read(cx)
                .current_track
                .as_ref()
                .map(|t| t.id.clone()),
        }));
        let me = Self {
            controller,
            snapshot: snapshot.clone(),
        };

        // Gated observer: position ticks notify AppState ~4 Hz but skip this
        // view entirely unless the queue or the current track moved.
        cx.observe(&app_state, {
            let snapshot = snapshot.clone();
            let app_state = app_state.clone();
            move |_, _, cx| {
                let s = app_state.read(cx);
                if !s.dirty.queue_changed && !s.dirty.track_changed {
                    return;
                }
                let next = QueueSnapshot {
                    queue: s.play_queue.clone(),
                    current: s.current_track.as_ref().map(|t| t.id.clone()),
                };
                let mut cur = snapshot.borrow_mut();
                if next.queue != cur.queue || next.current != cur.current {
                    *cur = next;
                    drop(cur);
                    cx.notify();
                }
            }
        })
        .detach();

        me
    }
}

impl Render for QueuePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");
        let len = self.snapshot.borrow().queue.len();
        let snap_rc = self.snapshot.clone();
        let controller = self.controller.clone();

        // The list sets its own overflow to scroll; overriding it here
        // (overflow_hidden on the UniformList itself) would strip the
        // scroll state uniform_list needs at prepaint. Mirror the shell:
        // clip via a wrapping div instead.
        let list = uniform_list("queue-list", len, {
            let snap_rc = snap_rc.clone();
            move |range, _window, _cx| {
                let snap = snap_rc.borrow();
                range
                    .map(|ix| {
                        let Some(track) = snap.queue.get(ix) else {
                            return div().into_any_element();
                        };
                        let is_current = snap.current.as_ref() == Some(&track.id);
                        let track = track.clone();
                        let ctrl = controller.clone();
                        let track_for_click = track.clone();

                        div()
                            .id(("queue-row", ix))
                            .h(px(ROW_H))
                            // Definite width so the flex_1 title column has
                            // free space to absorb: that pins the remove (X)
                            // button to the right edge on every row instead of
                            // letting it track the song-title length.
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if is_current { theme.bg1 } else { theme.bg0 })
                            .hover_style(|s| s.bg(theme.bg2))
                            .on_click(move |_, _, cx| {
                                crate::app::engine::with(|e| {
                                    e.queue_mut().play_at(ix);
                                });
                                stream_now(&ctrl, track_for_click.clone(), cx);
                            })
                            .child(match track.image_url.clone() {
                                Some(url) => img(url)
                                    .with_fallback(move || {
                                        art_placeholder(
                                            theme, 40.0, 6.0, false, "♫", 16.0, theme.bg3,
                                        )
                                    })
                                    .w(px(40.0))
                                    .h(px(40.0))
                                    .rounded(px(6.0))
                                    .into_any_element(),
                                None => {
                                    art_placeholder(theme, 40.0, 6.0, false, "♫", 16.0, theme.bg3)
                                }
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if is_current {
                                                theme.ember
                                            } else {
                                                theme.fg
                                            })
                                            .truncate()
                                            .child(track.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(theme.fg_dim)
                                            .truncate()
                                            .child(track.artist.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("queue-remove", ix))
                                    .debug_selector(move || format!("queue-remove-{ix}"))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .rounded(px(6.0))
                                    .w(px(REMOVE_HIT))
                                    .h(px(REMOVE_HIT))
                                    .hover_style(|s| s.bg(theme.bg2))
                                    .on_click(move |_, _, cx| {
                                        // Keep the press off the row's click.
                                        cx.stop_propagation();
                                        crate::app::engine::with(|e| {
                                            e.queue_mut().remove(ix);
                                        });
                                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                            if ix < s.play_queue.len() {
                                                s.play_queue.remove(ix);
                                            }
                                            s.dirty.queue_changed = true;
                                        }
                                    })
                                    .child(icons::icon(icons::CLOSE, 14.0, theme.fg_dim)),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<gpui::AnyElement>>()
            }
        });

        div()
            .id("queue-panel")
            .debug_selector(|| "queue-panel".into())
            .flex()
            .flex_col()
            .w(px(PANEL_W))
            .h_full()
            .bg(theme.bg0)
            // Header: queue title + clear + collapse.
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py(px(10.0))
                    .child(
                        div()
                            .text_size(px(24.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.fg_dim)
                            .child("QUEUE"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            // Clear the whole queue (engine + mirror). The
                            // engine is the source of truth for ordering; the
                            // mirror is what the queue views render from.
                            .child(
                                div()
                                    .id("qp-clear")
                                    .debug_selector(|| "qp-clear".into())
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .cursor_pointer()
                                    .rounded(px(6.0))
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .hover_style(|s| s.bg(theme.bg2))
                                    .on_click(|_, _, cx| {
                                        crate::app::engine::with(|e| {
                                            e.queue_mut().clear();
                                        });
                                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                            s.play_queue.clear();
                                            s.dirty.queue_changed = true;
                                        }
                                    })
                                    .child(icons::icon(icons::TRASH, 16.0, theme.fg_dim))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(theme.fg_dim)
                                            .child("Clear"),
                                    ),
                            )
                            // Close the right-hand queue tab (mirrored panel icon).
                            .child(
                                div()
                                    .id("qp-collapse")
                                    .debug_selector(|| "qp-collapse".into())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .rounded(px(6.0))
                                    .p(px(6.0))
                                    .on_click(|_, _, cx| {
                                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                            s.queue_open = false;
                                        }
                                    })
                                    .child(icons::icon(icons::PANEL_RIGHT, 18.0, theme.fg_dim)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(list.size_full()),
            )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Depth, Theme};
    use gpui::{
        context::{AppContextEntity, AppContextGlobal},
        size, Modifiers, TestAppContext, VisualTestContext,
    };

    fn setup() -> (TestAppContext, Entity<AppState>) {
        let cx = TestAppContext::single();
        let app_state = cx.update(|cx| {
            let theme = cx.new(|_| Theme::dark(Depth::Hard));
            cx.insert_global_by_type(theme);
            let s = cx.new(|_| AppState::default());
            cx.insert_global_by_type(s.clone());
            s
        });
        (cx, app_state)
    }

    fn controller() -> Controller {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        Controller::new(tx)
    }

    #[test]
    fn snapshot_only_follows_queue_changed() {
        let (cx, app_state) = setup();
        let panel =
            cx.update(|cx| cx.new(|cx| QueuePanel::new(controller(), app_state.clone(), cx)));

        // A queue mutation without the dirty flag is invisible to the view.
        // Mutate via try_mut_global (the production path): a plain
        // entity.update defers the observer notification.
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.play_queue.push(sample_track("a"));
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(panel.read(cx).snapshot.borrow().queue.is_empty());
        });

        // With the flag, the snapshot picks it up.
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.dirty.queue_changed = true;
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(panel.read(cx).snapshot.borrow().queue.len(), 1);
        });
    }

    #[test]
    fn collapse_button_closes_the_panel() {
        let (mut cx, app_state) = setup();
        let window_app_state = app_state.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            QueuePanel::new(controller(), window_app_state, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let collapse = vc.debug_bounds("qp-collapse").expect("collapse painted");
        vc.simulate_click(
            gpui::Point::new(
                collapse.origin.x + collapse.size.width / 2.0,
                collapse.origin.y + collapse.size.height / 2.0,
            ),
            Modifiers::default(),
        );
        assert!(
            !cx.update(|cx| app_state.read(cx).queue_open),
            "collapse button should close the queue panel"
        );
    }

    fn sample_track(id: &str) -> Track {
        Track {
            id: impulse_core::ItemId::new(id),
            source: impulse_core::SourceId::jellyfin("test"),
            title: format!("Track {id}"),
            track_number: None,
            disc_number: None,
            duration: std::time::Duration::from_secs(60),
            album: String::new(),
            album_id: None,
            artist: String::new(),
            artist_id: None,
            year: None,
            genre: None,
            format: None,
            image_url: None,
            normalization_gain: None,
            album_normalization_gain: None,
        }
    }

    fn track_title(id: &str, title: &str) -> Track {
        let mut t = sample_track(id);
        t.title = title.into();
        t
    }

    /// Every row's remove (X) button must sit on one vertical centerline — a
    /// fixed distance from the panel's right edge — no matter how long the
    /// song title is. Regression guard for the X drifting with the title text.
    #[test]
    fn remove_buttons_align_on_their_centerline() {
        let (mut cx, app_state) = setup();
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.play_queue.push(sample_track("a"));
                s.play_queue.push(track_title(
                    "b",
                    "A Very Long Song Title That Goes On And On And On",
                ));
                s.dirty.queue_changed = true;
            }
        });
        cx.run_until_parked();
        let window_app_state = app_state.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            QueuePanel::new(controller(), window_app_state, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let r0 = vc.debug_bounds("queue-remove-0").expect("row 0 X painted");
        let r1 = vc.debug_bounds("queue-remove-1").expect("row 1 X painted");
        assert_eq!(
            r0.origin.x, r1.origin.x,
            "X buttons are not on a common centerline: {:?} vs {:?}",
            r0.origin.x, r1.origin.x
        );
        // And they sit a small fixed inset from the panel's right edge. The
        // panel is PANEL_W wide at the window's left edge (x = 0), so its right
        // edge is at x = PANEL_W.
        let panel_right = px(PANEL_W);
        let x_right = r0.origin.x + r0.size.width;
        assert!(x_right <= panel_right, "X overflows the panel");
        let inset = panel_right - x_right;
        assert!(
            inset > px(0.0) && inset < px(40.0),
            "X should be a small fixed inset from the right edge, got {inset:?}"
        );
    }

    /// The header Clear button empties the queue mirror (and flags the queue
    /// views). The engine isn't installed in tests, so its clear is a no-op
    /// here; QueueManager::clear is unit-tested in impulse-player.
    #[test]
    fn clear_button_empties_the_queue() {
        let (mut cx, app_state) = setup();
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.play_queue.push(sample_track("a"));
                s.play_queue.push(sample_track("b"));
                s.dirty.queue_changed = true;
            }
        });
        cx.run_until_parked();
        let window_app_state = app_state.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            QueuePanel::new(controller(), window_app_state, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let clear = vc.debug_bounds("qp-clear").expect("clear button painted");
        vc.simulate_click(
            gpui::Point::new(
                clear.origin.x + clear.size.width / 2.0,
                clear.origin.y + clear.size.height / 2.0,
            ),
            Modifiers::default(),
        );

        let len = cx.update(|cx| app_state.read(cx).play_queue.len());
        assert_eq!(len, 0, "clear button must empty the queue mirror");
    }
}
