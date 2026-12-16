//! Repro for the virtualized-list height collapse: `list(...).flex_1()` inside
//! the tracks-page structure lays out with height 0, so the List renders only
//! its overdraw rows once and never paints anything.
//!
//! Isolates the flex chain level by level:
//!   A. plain `div().flex_1()` in the same structure (control — must get height)
//!   B. `list(...).h(px(300.))` with an explicit height (must render rows)
//!   C. `list(...).flex_1()` in the full tracks-page structure (the bug)

use gpui::{
    canvas, context::AppContextWindow, div, list, px, size, Bounds, Context, IntoElement,
    ListAlignment, ListState, ParentElement, Pixels, Render, Styled, TestAppContext, Window,
};
use std::{cell::RefCell, rc::Rc};

const ITEM_COUNT: usize = 100;

struct Probe {
    /// Which variant to render.
    variant: &'static str,
    list_state: ListState,
    render_calls: Rc<RefCell<usize>>,
    list_bounds: Rc<RefCell<Bounds<Pixels>>>,
}

impl Render for Probe {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let list_state = self.list_state.clone();
        let render_calls = self.render_calls.clone();
        let list_bounds = self.list_bounds.clone();

        let page = div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(29.0))
            .gap_4()
            .child(div().h(px(40.0)))
            .child(div().h(px(20.0)));

        let page = match self.variant {
            "A-plain-div" => {
                let bounds_recorder = list_bounds.clone();
                page.child(
                    div().flex_1().child(
                        canvas(
                            move |bounds, _, _| *bounds_recorder.borrow_mut() = bounds,
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    ),
                )
            }
            "F-explicit-canvas-size" => {
                // Same spot as A, but the canvas uses explicit dimensions
                // instead of 100% — isolates percentage resolution.
                let bounds_recorder = list_bounds.clone();
                page.child(
                    div().flex_1().child(
                        canvas(
                            move |bounds, _, _| *bounds_recorder.borrow_mut() = bounds,
                            |_, _, _, _| {},
                        )
                        .w(px(200.0))
                        .h(px(500.0)),
                    ),
                )
            }
            "G-canvas-h-full-parent" => {
                // flex_1 parent, canvas child with h_full only.
                let bounds_recorder = list_bounds.clone();
                page.child(
                    div().flex_1().child(
                        canvas(
                            move |bounds, _, _| *bounds_recorder.borrow_mut() = bounds,
                            |_, _, _, _| {},
                        )
                        .w_full()
                        .h_full(),
                    ),
                )
            }
            "J-list-h-full" => {
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(48.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p(px(29.0))
                            .gap_4()
                            .child(div().h(px(40.0)))
                            .child(div().h(px(20.0)))
                            .child(
                                self.make_list(list_state, render_calls, list_bounds)
                                    .h_full(),
                            ),
                    );
            }
            "K-list-flex-grow-only" => {
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(48.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p(px(29.0))
                            .gap_4()
                            .child(div().h(px(40.0)))
                            .child(div().h(px(20.0)))
                            .child(
                                self.make_list(list_state, render_calls, list_bounds)
                                    .flex_grow(1.0),
                            ),
                    );
            }
            "L-div-wrapper-list-h-full" => {
                // Workaround probe: div flex_1 wrapper, list h_full inside.
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(48.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p(px(29.0))
                            .gap_4()
                            .child(div().h(px(40.0)))
                            .child(div().h(px(20.0)))
                            .child(
                                div().flex_1().child(
                                    self.make_list(list_state, render_calls, list_bounds)
                                        .h_full(),
                                ),
                            ),
                    );
            }
            "N-list-direct-root-child" => {
                // Minimal case: list flex_1 directly under the sized root.
                return div().size_full().flex().flex_col().child(
                    self.make_list(list_state, render_calls, list_bounds)
                        .flex_1(),
                );
            }
            "H-list-no-wrapper" => {
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(48.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p(px(29.0))
                            .gap_4()
                            .child(div().h(px(40.0)))
                            .child(div().h(px(20.0)))
                            .child(
                                self.make_list(list_state, render_calls, list_bounds)
                                    .flex_1(),
                            ),
                    );
            }
            "D-no-row-wrapper" => {
                // Same page structure but parented directly to the root's
                // flex_col — no row-flex stretch involved.
                let bounds_recorder = list_bounds.clone();
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(48.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p(px(29.0))
                            .gap_4()
                            .child(div().h(px(40.0)))
                            .child(div().h(px(20.0)))
                            .child(
                                div().flex_1().child(
                                    canvas(
                                        move |bounds, _, _| *bounds_recorder.borrow_mut() = bounds,
                                        |_, _, _, _| {},
                                    )
                                    .size_full(),
                                ),
                            ),
                    );
            }
            "E-row-wrapper-h-full" => {
                let bounds_recorder = list_bounds.clone();
                let inner = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .p(px(29.0))
                    .gap_4()
                    .child(div().h(px(40.0)))
                    .child(div().h(px(20.0)))
                    .child(
                        div().flex_1().child(
                            canvas(
                                move |bounds, _, _| *bounds_recorder.borrow_mut() = bounds,
                                |_, _, _, _| {},
                            )
                            .size_full(),
                        ),
                    );
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(48.0)))
                    .child(div().flex().flex_1().overflow_hidden().child(inner));
            }
            "B-list-explicit-height" => page.child(
                self.make_list(list_state, render_calls, list_bounds)
                    .h(px(300.0)),
            ),
            _ => page.child(
                self.make_list(list_state, render_calls, list_bounds)
                    .flex_1(),
            ),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().h(px(48.0)))
            .child(div().flex().flex_1().overflow_hidden().child(page))
    }
}

impl Probe {
    fn make_list(
        &self,
        list_state: ListState,
        render_calls: Rc<RefCell<usize>>,
        list_bounds: Rc<RefCell<Bounds<Pixels>>>,
    ) -> gpui::List {
        let counter = render_calls.clone();
        let bounds_recorder = list_bounds.clone();
        list(list_state, move |_ix, _window, _cx| {
            *counter.borrow_mut() += 1;
            // Record the item's own bounds so we know where rows land.
            let bounds_recorder = bounds_recorder.clone();
            canvas(
                move |bounds, _, _| *bounds_recorder.borrow_mut() = bounds,
                |_, _, _, _| {},
            )
            .w(px(200.0))
            .h(px(50.0))
            .into_any_element()
        })
    }
}

fn run(variant: &'static str) -> (usize, Bounds<Pixels>, Bounds<Pixels>) {
    let mut cx = TestAppContext::single();
    let render_calls = Rc::new(RefCell::new(0));
    let list_bounds = Rc::new(RefCell::new(Bounds::default()));
    let state = ListState::new(ITEM_COUNT, ListAlignment::Top, px(240.0));

    let rc_calls = render_calls.clone();
    let rc_bounds = list_bounds.clone();
    let rc_state = state.clone();
    let window = cx.open_window(size(px(1280.0), px(760.0)), move |_, _| Probe {
        variant,
        list_state: rc_state,
        render_calls: rc_calls,
        list_bounds: rc_bounds,
    });

    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .expect("test window should draw");

    let calls = *render_calls.borrow();
    let bounds = *list_bounds.borrow();
    let viewport = state.viewport_bounds();
    eprintln!("[probe] {variant}: calls={calls} item={bounds:?} viewport={viewport:?}");
    (calls, bounds, viewport)
}

#[test]
fn plain_flex_div_gets_height() {
    let (_, bounds, _) = run("A-plain-div");
    assert!(
        bounds.size.height > px(400.0),
        "control: plain flex_1 div must fill the remaining ~600px, got {:?}",
        bounds.size
    );
}

#[test]
fn div_wrapper_with_list_h_full_works() {
    let (calls, _, viewport) = run("L-div-wrapper-list-h-full");
    eprintln!("L result: calls={calls} viewport={viewport:?}");
    assert!(
        calls > 8,
        "div flex_1 wrapper + list h_full must fill height, got {calls} calls, viewport {viewport:?}"
    );
}

#[test]
fn list_flex_1_direct_root_child() {
    let (calls, _, viewport) = run("N-list-direct-root-child");
    eprintln!("N result: calls={calls} viewport={viewport:?}");
    assert!(
        calls > 8,
        "list flex_1 as direct root child must fill height, got {calls} calls, viewport {viewport:?}"
    );
}

#[test]
fn list_h_full_gets_height() {
    let (calls, _, viewport) = run("J-list-h-full");
    assert!(
        calls > 8,
        "list with h_full must fill height, got {calls} render_item calls, viewport {viewport:?}"
    );
}

#[test]
fn list_flex_grow_only_gets_height() {
    let (calls, _, viewport) = run("K-list-flex-grow-only");
    assert!(
        calls > 8,
        "list with flex_grow(1) must fill height, got {calls} render_item calls, viewport {viewport:?}"
    );
}

#[test]
fn list_flex_1_without_row_wrapper() {
    // Variant H: page directly under the flex_col root (no row wrapper),
    // measured by the List's own render behavior — not a canvas proxy.
    let (calls, bounds, viewport) = run("H-list-no-wrapper");
    assert!(
        calls > 8,
        "list flex_1 without row wrapper must fill height, got {calls} render_item calls, viewport {viewport:?}"
    );
    let _ = bounds;
}

#[test]
fn explicit_canvas_size_in_flex_parent() {
    let (_, bounds, _) = run("F-explicit-canvas-size");
    assert!(
        bounds.size.height >= px(500.0),
        "explicit-size canvas must lay out at its size, got {:?}",
        bounds.size
    );
}

#[test]
fn page_directly_under_flex_col_root_gets_height() {
    let (_, bounds, _) = run("D-no-row-wrapper");
    assert!(
        bounds.size.height > px(400.0),
        "page flex_1 directly under flex_col root must fill remaining height, got {:?}",
        bounds.size
    );
}

#[test]
fn page_with_h_full_in_row_wrapper_gets_height() {
    let (_, bounds, _) = run("E-row-wrapper-h-full");
    assert!(
        bounds.size.height > px(400.0),
        "page with h_full inside row wrapper must fill height, got {:?}",
        bounds.size
    );
}

#[test]
fn list_with_explicit_height_renders_rows() {
    let (calls, bounds, _) = run("B-list-explicit-height");
    assert!(
        calls > 4,
        "explicit-height list must render many rows, got {calls} render_item calls"
    );
    assert!(
        bounds.size.height > px(0.0),
        "explicit-height list rows must have height, got {:?}",
        bounds.size
    );
}

#[test]
fn list_with_flex_1_gets_height_in_tracks_structure() {
    let (calls, bounds, _) = run("C-list-flex-1");
    assert!(
        calls > 8,
        "flex_1 list in the tracks structure must fill the remaining height and render \
         ~10+ rows, got {calls} render_item calls (height collapse regression)"
    );
    assert!(
        bounds.size.height > px(0.0),
        "flex_1 list rows must have height, got {:?}",
        bounds.size
    );
}
