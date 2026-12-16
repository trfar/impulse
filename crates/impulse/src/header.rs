//! Header bar — view tabs, window controls, sidebar toggle, scan status.
//!
//! Extracted from Shell so that hover/click events on the header don't
//! re-render the sidebar or content area.
//!
//! Efficiency: `render` never reads `AppState`, so this entity is not
//! auto-tracked against playback notifications. A gated observer snapshots
//! the few fields the bar displays into shared state and dirties the view
//! only when one of them actually changed — position/volume ticks during
//! playback therefore never rebuild the bar. The snapshot lives in an
//! `Rc<RefCell<..>>` (not in the view) because the observer runs
//! synchronously on every AppState notification, including ones fired from
//! this view's own click handlers, where `entity.update` would re-enter.
//!
//! The bar is the window's drag region (client-side decorations, no native
//! titlebar). Interactive children call `stop_propagation` on mouse-down so
//! pressing a button acts instead of arming `start_window_move`.

use crate::app::state::{AppState, ViewMode};
use crate::icons;
use crate::theme::Theme;
use gpui::{
    div, px, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window,
};
use std::cell::RefCell;
use std::rc::Rc;

const HEADER_HEIGHT: f32 = 44.0;

/// The AppState fields the header displays, snapshotted for cheap renders.
#[derive(Clone, Copy, PartialEq)]
struct HeaderSnapshot {
    scanning: bool,
    scan_done: u32,
    scan_total: u32,
    sidebar_open: bool,
    view_mode: ViewMode,
}

impl HeaderSnapshot {
    fn from_state(s: &AppState) -> Self {
        Self {
            scanning: s.scanning,
            scan_done: s.scan_done,
            scan_total: s.scan_total,
            sidebar_open: s.sidebar_open,
            view_mode: s.view_mode,
        }
    }

    /// Copy into `self` if anything differs; true if the view must re-render.
    fn sync_from(&mut self, s: &AppState) -> bool {
        let next = Self::from_state(s);
        if next == *self {
            return false;
        }
        *self = next;
        true
    }
}

pub struct Header {
    snapshot: Rc<RefCell<HeaderSnapshot>>,
    #[cfg(test)]
    renders: usize,
}

impl Header {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let snapshot = Rc::new(RefCell::new(HeaderSnapshot::from_state(app_state.read(cx))));
        let me = Self {
            snapshot: snapshot.clone(),
            #[cfg(test)]
            renders: 0,
        };

        // Gated observer: runs on every AppState notification (including the
        // ~4 Hz position ticks while playback is live), but only dirties this
        // view when a displayed field actually changed.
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

    /// Centered Library/Player segmented control, bound to `AppState.view_mode`.
    fn tab_strip(&self, theme: Theme) -> impl IntoElement {
        div()
            .id("view-tabs")
            .flex()
            .items_center()
            .gap(px(3.0))
            .p(px(3.0))
            .rounded_full()
            .bg(theme.bg1)
            .child(self.tab(theme, "tab-library", "Library", ViewMode::Library))
            .child(self.tab(theme, "tab-player", "Player", ViewMode::Player))
    }

    fn tab(
        &self,
        theme: Theme,
        id: &'static str,
        label: &'static str,
        mode: ViewMode,
    ) -> impl IntoElement {
        let snap = self.snapshot.borrow();
        let active = snap.view_mode == mode;
        div()
            .id(id)
            .debug_selector(|| id.into())
            .px_4()
            .py(px(4.0))
            .rounded_full()
            .cursor_pointer()
            .bg(if active { theme.bg3 } else { theme.bg1 })
            .text_size(px(17.0))
            .text_color(if active { theme.fg } else { theme.fg_dim })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                if let Some(mut s) = cx.try_mut_global::<AppState>() {
                    s.view_mode = mode;
                    s.dirty.view_mode_changed = true;
                }
            })
            .child(label)
    }
}

impl Render for Header {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");
        let snap = self.snapshot.borrow();

        // Background-scan status chip; empty when no scan is running.
        let scan_chip = if snap.scanning {
            let label = if snap.scan_total > 0 {
                format!("Scanning library… {}/{}", snap.scan_done, snap.scan_total)
            } else {
                "Scanning library…".to_string()
            };
            div()
                .px_3()
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(theme.bg1)
                .text_size(px(12.0))
                .text_color(theme.fg_dim)
                .child(label)
        } else {
            div()
        };

        // One builder for the right-hand icon buttons: identical geometry and
        // drag-suppression, per-button action and hover style.
        macro_rules! header_button {
            ($id:expr, $glyph:expr, $hover:expr, $click:expr) => {{
                let mut d = div()
                    .id($id)
                    .debug_selector(|| $id.into())
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(px(6.0))
                    .p(px(6.0))
                    // Keep presses on the button out of the bar's drag handler.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                if $hover {
                    d = d.hover_style(|s| s.bg(theme.cinder));
                }
                d.on_click($click)
                    .child(icons::icon($glyph, 18.0, theme.fg_dim))
            }};
        }

        div()
            .id("header-bar")
            .flex()
            .items_center()
            .h(px(HEADER_HEIGHT))
            .px_3()
            .bg(theme.bg0)
            // Left: scan chip. Right: sidebar toggle + window controls. The
            // whole bar drags the window; buttons/tabs above suppress it.
            .child(div().flex_1().flex().items_center().child(scan_chip))
            .child(self.tab_strip(theme))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child(header_button!(
                        "sidebar-toggle",
                        icons::PANEL,
                        false,
                        |_, _, cx| {
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                s.sidebar_open = !s.sidebar_open;
                            }
                        }
                    ))
                    .child(header_button!(
                        "help-btn",
                        icons::HELP,
                        false,
                        |_, _, cx| {
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                s.help_open = !s.help_open;
                            }
                        }
                    ))
                    .child(header_button!(
                        "min-btn",
                        icons::MINIMIZE,
                        false,
                        |_, window, _| window.minimize_window()
                    ))
                    .child(header_button!(
                        "max-btn",
                        icons::MAXIMIZE,
                        false,
                        |_, window, _| window.zoom_window()
                    ))
                    .child(header_button!(
                        "close-btn",
                        icons::CLOSE,
                        true,
                        |_, window, _| window.remove_window()
                    )),
            )
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                window.start_window_move();
            })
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

    fn absolute_center(b: &gpui::Bounds<gpui::Pixels>) -> gpui::Point<gpui::Pixels> {
        gpui::Point::new(
            b.origin.x + b.size.width / 2.0,
            b.origin.y + b.size.height / 2.0,
        )
    }

    #[test]
    fn tabs_switch_view_mode_and_help_button_toggles_the_dialog() {
        let (mut cx, app_state) = setup();
        let window_app_state = app_state.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            Header::new(window_app_state, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let player = vc.debug_bounds("tab-player").expect("player tab painted");
        let library = vc.debug_bounds("tab-library").expect("library tab painted");
        let help = vc.debug_bounds("help-btn").expect("help button painted");

        vc.simulate_click(absolute_center(&player), Modifiers::default());
        assert!(
            cx.update(|cx| app_state.read(cx).view_mode) == ViewMode::Player,
            "clicking the Player tab should switch to the player view"
        );

        vc.simulate_click(absolute_center(&library), Modifiers::default());
        assert!(
            cx.update(|cx| app_state.read(cx).view_mode) == ViewMode::Library,
            "clicking the Library tab should switch back"
        );

        vc.simulate_click(absolute_center(&help), Modifiers::default());
        assert!(
            cx.update(|cx| app_state.read(cx).help_open),
            "clicking the help button should open the keybinds dialog"
        );
    }

    #[test]
    fn playback_ticks_do_not_dirty_the_header_snapshot() {
        let (cx, app_state) = setup();
        let header = cx.update(|cx| cx.new(|cx| Header::new(app_state.clone(), cx)));

        // A position tick alone must leave the snapshot clean: the bar
        // displays nothing playback-driven, so the view is never dirtied.
        // Observer deliveries are queued; run_until_parked flushes them
        // (TestAppContext::update does not run pending tasks by itself).
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.position = std::time::Duration::from_secs(30);
                s.dirty.position_changed = true;
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                header.read(cx).snapshot.borrow().view_mode,
                ViewMode::Library,
                "position ticks must not re-render the header"
            );
        });

        // A view-mode change must land in the snapshot (active tab).
        cx.update(|cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.view_mode = ViewMode::Player;
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                header.read(cx).snapshot.borrow().view_mode,
                ViewMode::Player,
                "view-mode changes must reach the header snapshot"
            );
        });
    }
}
