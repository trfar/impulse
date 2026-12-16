//! Regression test for the player-bar layout bug: the bar must pin to the
//! bottom of the window, not float mid-window with empty space below.
//!
//! Mirrors the root structure of `Shell::render` headlessly: `size_full()`
//! root -> `flex_1` middle section -> fixed-height player bar. A `canvas`
//! inside the bar records its laid-out bounds, which must reach the bottom
//! of the viewport. (Text is deliberately absent — the test platform's text
//! system is a stub.)

use gpui::{
    canvas, context::AppContextWindow, div, px, size, Bounds, Context, IntoElement, ParentElement,
    Pixels, Render, Size, Styled, TestAppContext, Window,
};
use std::{cell::RefCell, rc::Rc};

const PLAYER_BAR_HEIGHT: f32 = 80.0;

struct LayoutProbe {
    bar_bounds: Rc<RefCell<Bounds<Pixels>>>,
}

impl Render for LayoutProbe {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let bar_bounds = self.bar_bounds.clone();

        // Mirrors Shell::render: size_full root, flex_1 middle section,
        // fixed-height player bar last.
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .overflow_hidden()
                    .child(div().w(px(220.0)).h_full())
                    .child(div().flex_1()),
            )
            .child(
                div().h(px(PLAYER_BAR_HEIGHT)).child(
                    canvas(
                        move |bounds, _, _| *bar_bounds.borrow_mut() = bounds,
                        |_, _, _, _| {},
                    )
                    .size_full(),
                ),
            )
    }
}

/// Opens a headless window at `viewport`, draws one frame, and asserts the
/// player bar sits flush with the window bottom.
fn assert_bar_at_bottom(viewport: Size<Pixels>) {
    let mut cx = TestAppContext::single();
    let bar_bounds = Rc::new(RefCell::new(Bounds::default()));
    let recorder = bar_bounds.clone();

    let window = cx.open_window(viewport, move |_, _| LayoutProbe {
        bar_bounds: recorder,
    });

    let actual_viewport = cx
        .update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            window.viewport_size()
        })
        .expect("test window should draw");

    assert_eq!(
        actual_viewport, viewport,
        "test platform should honor the requested window size"
    );

    let bar = *bar_bounds.borrow();
    assert_eq!(
        bar.size.height,
        px(PLAYER_BAR_HEIGHT),
        "player bar must keep its fixed height"
    );
    assert_eq!(
        bar.bottom(),
        viewport.height,
        "player bar bottom must coincide with the window bottom"
    );
    assert!(
        bar.origin.y > px(0.0),
        "player bar must not collapse to the top of the window"
    );
}

#[test]
fn player_bar_pins_to_window_bottom_at_launch_size() {
    assert_bar_at_bottom(size(px(1280.0), px(760.0)));
}

#[test]
fn player_bar_pins_to_window_bottom_at_min_size() {
    assert_bar_at_bottom(size(px(880.0), px(560.0)));
}
