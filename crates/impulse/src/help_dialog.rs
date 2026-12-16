//! Modal keybinds dialog (header `?` button), rendered by the Shell on top of
//! everything while `AppState.help_open`. Theodore-style: dimmed backdrop,
//! centered hairline panel, sections with a fixed key column and dim
//! descriptions. Rows marked "(planned)" are placeholders until the real
//! keybind map lands.

use crate::app::state::AppState;
use crate::theme::Theme;
use gpui::{
    div, px, InteractiveElement, IntoElement, ParentElement, Rgba, StatefulInteractiveElement,
    Styled,
};

/// (key, description) rows per section.
const SECTIONS: [(&str, &[(&str, &str)]); 3] = [
    (
        "GENERAL",
        &[("?", "Show / hide this dialog"), ("Esc", "Close dialog")],
    ),
    (
        "LIBRARY",
        &[
            ("h / j / k / l", "Move (planned)"),
            ("Enter", "Open / play (planned)"),
            ("Space", "Play / pause (planned)"),
            ("/", "Fuzzy search (planned)"),
        ],
    ),
    (
        "PLAYBACK",
        &[
            ("n / p", "Next / previous track (planned)"),
            ("[ / ]", "Volume down / up (planned)"),
        ],
    ),
];

pub fn view(theme: Theme) -> impl IntoElement {
    div()
        .id("help-backdrop")
        .absolute()
        .inset_0()
        // Modal: block clicks and scroll to the UI behind.
        .occlude()
        .bg(Rgba::new(0.0, 0.0, 0.0, 0.55))
        .flex()
        .items_center()
        .justify_center()
        .on_click(|_, _, cx| {
            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                s.help_open = false;
            }
        })
        .child(
            div()
                .id("help-dialog")
                .debug_selector(|| "help-dialog".into())
                .w(px(560.0))
                .max_h(px(480.0))
                .flex()
                .flex_col()
                .rounded(px(10.0))
                .bg(theme.bg1)
                .border_1()
                .border_color(theme.bg3)
                // Swallow clicks inside the panel so they don't reach the
                // backdrop's click-to-close handler.
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(16.0))
                        .py(px(12.0))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .text_color(theme.fg)
                                .child("Keybindings"),
                        )
                        .child(
                            div()
                                .id("help-close")
                                .debug_selector(|| "help-close".into())
                                .cursor_pointer()
                                .rounded(px(6.0))
                                .p(px(4.0))
                                .hover_style(|s| s.bg(theme.cinder))
                                .on_click(|_, _, cx| {
                                    if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                        s.help_open = false;
                                    }
                                })
                                .child(crate::icons::icon(crate::icons::CLOSE, 14.0, theme.fg_dim)),
                        ),
                )
                .child(
                    div()
                        .id("help-scroll")
                        .flex()
                        .flex_col()
                        .gap_4()
                        .px(px(16.0))
                        .pb(px(16.0))
                        .overflow_y_scroll()
                        .children(SECTIONS.iter().map(|(title, rows)| {
                            let section = div().flex().flex_col().gap_2().child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.comment)
                                    .child(*title),
                            );
                            section.children(rows.iter().map(|(key, desc)| {
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_4()
                                    .child(
                                        div()
                                            .w(px(140.0))
                                            .text_size(px(13.0))
                                            .text_color(theme.fg)
                                            .child(*key),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(theme.fg_dim)
                                            .child(*desc),
                                    )
                            }))
                        })),
                ),
        )
}
