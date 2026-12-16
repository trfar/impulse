//! Floating pill player bar.
//!
//! Owns itself as a separate entity: playback position/volume updates only
//! re-render this small view, so the Shell root (and every page under it)
//! stays untouched while music plays.

use crate::app::state::{AppState, ViewMode};
use crate::icons;
use crate::shell::{art_placeholder, format_duration, set_volume, stream_now};
use crate::theme::Theme;
use gpui::{
    div, img, px, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, StyledImage, Window,
};
use impulse_player::PlaybackState;

/// Distance from the window bottom, in px.
pub const PILL_BOTTOM_MARGIN: f32 = 12.0;

pub struct PlayerBar {
    controller: crate::app::Controller,
}

impl PlayerBar {
    pub fn new(
        controller: crate::app::Controller,
        app_state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        Self { controller }
    }

    fn view(&self, theme: Theme, state: &AppState) -> impl IntoElement {
        let (title, artist) = match &state.current_track {
            Some(t) => (t.title.clone(), format!("{} — {}", t.artist, t.album)),
            None => ("Nothing playing".to_string(), String::new()),
        };

        let (progress, time_current, time_total) = match &state.current_track {
            Some(track) if track.duration.as_millis() > 0 => {
                let frac =
                    (state.position.as_secs_f32() / track.duration.as_secs_f32()).clamp(0.0, 1.0);
                (
                    frac,
                    format_duration(state.position),
                    format_duration(track.duration),
                )
            }
            _ => (0.0f32, "0:00".to_string(), "0:00".to_string()),
        };

        let is_playing = matches!(
            state.playback_state,
            crate::app::events::PlaybackState::Playing
        );
        let filled = (state.volume * 10.0).round() as usize;

        // Wide bar centered at the bottom, like the reference.
        div()
            .absolute()
            .bottom(px(PILL_BOTTOM_MARGIN))
            .left(px(0.0))
            .right(px(0.0))
            .flex()
            .justify_center()
            .px(px(260.0))
            .child(
                div()
                    .id("player-bar")
                    .debug_selector(|| "player-bar".into())
                    // The bar floats over the track list. Without this, gpui
                    // dispatches the click to every hitbox under the cursor,
                    // so pressing pause also "clicked" the row behind it and
                    // started that song. BlockMouseExceptScroll keeps scroll
                    // wheel events reaching the list.
                    .block_mouse_except_scroll()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w_full()
                    .px_4()
                    .py_2()
                    .rounded(px(12.0))
                    .bg(theme.bg1)
                    // Album art thumbnail — click to open/close the full Player view.
                    .child(
                        div()
                            .id("player-bar-art")
                            .debug_selector(|| "player-bar-art".into())
                            .cursor_pointer()
                            .on_click(|_, _, cx| {
                                if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                    s.view_mode = match s.view_mode {
                                        ViewMode::Library => ViewMode::Player,
                                        ViewMode::Player => ViewMode::Library,
                                    };
                                    s.dirty.view_mode_changed = true;
                                }
                            })
                            .child(
                                match state
                                    .current_track
                                    .as_ref()
                                    .and_then(|t| t.image_url.clone())
                                {
                                    Some(url) => img(url)
                                        .with_fallback(move || {
                                            art_placeholder(
                                                theme, 48.0, 6.0, false, "♫", 20.0, theme.bg3,
                                            )
                                        })
                                        .w(px(48.0))
                                        .h(px(48.0))
                                        .rounded(px(6.0))
                                        .into_any_element(),
                                    None => art_placeholder(
                                        theme, 48.0, 6.0, false, "♫", 20.0, theme.bg3,
                                    ),
                                },
                            ),
                    )
                    // 2-line info
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(180.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.fg)
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.fg_dim)
                                    .truncate()
                                    .child(artist),
                            ),
                    )
                    // Heart
                    .child(
                        div()
                            .id("pill-heart")
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click(|_, _, _| {
                                // TODO: like/unlike track
                            })
                            .child(icons::icon(icons::HEART, 18.0, theme.fg_dim)),
                    )
                    // Progress bar with time labels below the ends
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .h(px(4.0))
                                    .rounded(px(2.0))
                                    .bg(theme.bg3)
                                    .overflow_hidden()
                                    .child(div().h(px(4.0)).flex_grow(progress).bg(theme.fg))
                                    .child(div().h(px(4.0)).flex_grow(1.0 - progress)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.comment)
                                            .child(time_current),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.comment)
                                            .child(time_total),
                                    ),
                            ),
                    )
                    // Transport
                    .child(
                        div()
                            .id("bar-prev")
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click({
                                let controller = self.controller.clone();
                                move |_, _, cx| {
                                    let prev = crate::app::engine::with(|e| e.previous()).flatten();
                                    if let Some(track) = prev {
                                        stream_now(&controller, track, cx);
                                    }
                                }
                            })
                            .child(icons::icon(icons::SKIP_BACK, 20.0, theme.fg_dim)),
                    )
                    .child(
                        div()
                            .id("bar-play-pause")
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .rounded_full()
                            .bg(theme.fg)
                            .p(px(8.0))
                            .on_click(move |_, _, _| {
                                crate::app::engine::with(|engine| match engine.state() {
                                    PlaybackState::Playing => engine.pause(),
                                    _ => engine.resume(),
                                });
                            })
                            .child(icons::icon(
                                if is_playing {
                                    icons::PAUSE
                                } else {
                                    icons::PLAY
                                },
                                20.0,
                                theme.bg_deep,
                            )),
                    )
                    .child(
                        div()
                            .id("bar-next")
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click({
                                let controller = self.controller.clone();
                                move |_, _, cx| {
                                    let next =
                                        crate::app::engine::with(|e| e.next_track()).flatten();
                                    if let Some(track) = next {
                                        stream_now(&controller, track, cx);
                                    }
                                }
                            })
                            .child(icons::icon(icons::SKIP_FWD, 20.0, theme.fg_dim)),
                    )
                    // Volume
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icons::icon(
                                if state.volume > 0.5 {
                                    icons::VOLUME
                                } else {
                                    icons::VOLUME_LOW
                                },
                                18.0,
                                theme.fg_dim,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .w(px(90.0))
                                    // Taller hit area than the 10px ticks so
                                    // near-misses above/below still land; the
                                    // bar row is 48px-tall art, so the bar's
                                    // outer size does not change.
                                    .h(px(26.0))
                                    .children((0..10usize).map(|i| {
                                        let active = i < filled;
                                        div()
                                            .id(("bar-vol-seg", i))
                                            .flex_1()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                set_volume((i + 1) as f32 / 10.0, cx)
                                            })
                                            .child(
                                                div().w(px(3.0)).h(px(10.0)).rounded(px(1.0)).bg(
                                                    if active { theme.fg } else { theme.gutter },
                                                ),
                                            )
                                    })),
                            )
                            // Trailing hit area: missing the strip maxes volume.
                            .child(
                                div()
                                    .id("bar-vol-max")
                                    .flex()
                                    .items_center()
                                    .h_full()
                                    .w(px(28.0))
                                    .cursor_pointer()
                                    .on_click(|_, _, cx| set_volume(1.0, cx)),
                            ),
                    ),
            )
    }
}

impl Render for PlayerBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");
        let Some(state) = cx.try_read_global::<AppState>() else {
            return div().into_any_element();
        };
        self.view(theme, state).into_any_element()
    }
}

#[cfg(test)]
mod click_through_tests {
    use super::*;
    use crate::theme::Depth;
    use gpui::{
        context::{AppContextEntity, AppContextGlobal},
        size, Bounds, Modifiers, Pixels, Point, ScrollDelta, ScrollWheelEvent, TestAppContext,
        TouchPhase, VisualTestContext,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    /// Mirrors `Shell::render`'s stacking: a full-bleed "track row" strip
    /// occupies the bottom of the window and the floating player bar is drawn
    /// on top of it. Used to verify the bar swallows mouse events instead of
    /// letting clicks reach the row behind it.
    struct RowBehindProbe {
        player_bar: Entity<PlayerBar>,
        row_clicks: Rc<Cell<usize>>,
        row_scrolls: Rc<Cell<usize>>,
    }

    impl Render for RowBehindProbe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let row_clicks = self.row_clicks.clone();
            let row_scrolls = self.row_scrolls.clone();
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .id("probe-row")
                        .debug_selector(|| "probe-row".into())
                        .absolute()
                        .bottom(px(0.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .h(px(80.0))
                        .on_click(move |_, _, _| row_clicks.set(row_clicks.get() + 1))
                        .on_scroll_wheel(move |_, _, _| row_scrolls.set(row_scrolls.get() + 1)),
                )
                .child(self.player_bar.clone())
        }
    }

    fn absolute_center(b: &Bounds<Pixels>) -> Point<Pixels> {
        Point::new(
            b.origin.x + b.size.width / 2.0,
            b.origin.y + b.size.height / 2.0,
        )
    }

    #[test]
    fn clicks_on_the_bar_do_not_reach_the_rows_behind_it() {
        let mut cx = TestAppContext::single();

        // Register the globals exactly like `main.rs` does, plus a controller
        // whose worker end is dropped — commands go nowhere, which is fine:
        // the test only observes UI-side effects.
        let (app_state, controller) = cx.update(|cx| {
            let theme = cx.new(|_| Theme::dark(Depth::Hard));
            cx.insert_global_by_type(theme);
            let app_state = cx.new(|_| AppState::default());
            cx.insert_global_by_type(app_state.clone());
            let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
            (app_state, crate::app::Controller::new(cmd_tx))
        });

        let row_clicks = Rc::new(Cell::new(0));
        let row_scrolls = Rc::new(Cell::new(0));
        let (app_state_w, row_clicks_w, row_scrolls_w) =
            (app_state.clone(), row_clicks.clone(), row_scrolls.clone());
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| RowBehindProbe {
            player_bar: cx.new(|cx| PlayerBar::new(controller.clone(), app_state_w.clone(), cx)),
            row_clicks: row_clicks_w,
            row_scrolls: row_scrolls_w,
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);

        // One frame so hitboxes and mouse listeners are registered.
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let pill = vc.debug_bounds("player-bar").expect("pill painted");
        let art = vc
            .debug_bounds("player-bar-art")
            .expect("art thumbnail painted");
        let row = vc.debug_bounds("probe-row").expect("probe row painted");

        // 1. The bar's own control still works: clicking the art thumbnail —
        //    which sits right over the row strip — toggles the view mode.
        vc.simulate_click(absolute_center(&art), Modifiers::default());
        assert!(
            cx.update(|cx| app_state.read(cx).view_mode) == ViewMode::Player,
            "clicking the bar's art thumbnail should toggle the player view"
        );

        // 2. A click on the bar's background (just right of the thumbnail,
        //    still inside the row strip) must not reach the row behind it.
        vc.simulate_click(
            Point::new(
                art.origin.x + art.size.width + px(10.0),
                absolute_center(&pill).y,
            ),
            Modifiers::default(),
        );
        assert_eq!(
            row_clicks.get(),
            0,
            "clicks on the bar must not click through to the row behind"
        );

        // 3. Wheel scrolls over the bar still reach the row behind, so the
        //    list stays scrollable with the pointer over the bar.
        vc.simulate_event(ScrollWheelEvent {
            position: absolute_center(&pill),
            delta: ScrollDelta::Pixels(Point::new(px(0.0), px(-40.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::default(),
        });
        assert_eq!(
            row_scrolls.get(),
            1,
            "wheel scrolls over the bar should still scroll the list behind"
        );

        // 4. The row stays clickable where the bar does not cover it.
        vc.simulate_click(
            Point::new(px(20.0), absolute_center(&row).y),
            Modifiers::default(),
        );
        assert_eq!(
            row_clicks.get(),
            1,
            "row clicks outside the bar must still fire"
        );
    }
}
