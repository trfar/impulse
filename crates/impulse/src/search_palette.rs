//! Keybind search palette (`s`): a centered, animation-free overlay with a
//! real text input and grouped fuzzy results (artists, albums, tracks).
//!
//! Rendered by the Shell on top of everything while `AppState.search_open`.
//! Typing is handled by `gpui_ce_elements::text_input` (caret, IME, paste);
//! the Shell's keystroke router owns open/close, arrow selection, and Enter,
//! and this entity owns the input state plus the `TextChanged` → worker
//! search dispatch. Results arrive as `Result::SearchHits` and land in
//! `AppState`; the entity re-renders on `search_changed` only.

use crate::app::state::AppState;
use crate::app::Controller;
use crate::theme::Theme;
use gpui::context::AppContextEntity;
use gpui::{
    div, px, Context, Entity, Focusable, InteractiveElement, IntoElement, ParentElement, Render,
    Rgba, StatefulInteractiveElement, Styled, Subscription, Window,
};
use gpui_ce_elements::editable_text::{text_input, EditableTextState, StringStorage, TextChanged};
use impulse_core::{HitKind, SearchHit};

pub struct SearchPalette {
    app_state: Entity<AppState>,
    controller: Controller,
    input: Entity<EditableTextState>,
    _text_sub: Subscription,
}

impl SearchPalette {
    pub fn new(
        controller: Controller,
        app_state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
        let search_controller = controller.clone();
        let text_sub = cx.subscribe(&input, move |_, _input, _: &TextChanged, cx| {
            let query = _input.read(cx).as_str().to_string();
            let is_open = cx
                .try_read_global::<AppState>()
                .map(|s| s.search_open)
                .unwrap_or(false);
            if !is_open {
                return;
            }
            if query.trim().is_empty() {
                if let Some(mut s) = cx.try_mut_global::<AppState>() {
                    s.search_hits.clear();
                    s.search_selected = 0;
                    s.dirty.search_changed = true;
                }
                return;
            }
            let generation = {
                let mut s = match cx.try_mut_global::<AppState>() {
                    Some(s) => s,
                    None => return,
                };
                s.search_generation += 1;
                s.search_generation
            };
            search_controller.search(query, generation);
        });
        // Re-render only when search state changes; the Shell's observer is
        // registered last and clears the dirty flags after this runs.
        let observed = app_state.clone();
        let palette = Self {
            app_state,
            controller,
            input,
            _text_sub: text_sub,
        };
        cx.observe(&observed, |_, entity, cx| {
            let changed = entity.read(cx).dirty.search_changed;
            if changed {
                cx.notify();
            }
        })
        .detach();
        palette
    }

    /// Open the palette: clear the input and any previous hits, bump the
    /// generation so in-flight results from an earlier session are dropped.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        if let Some(mut s) = cx.try_mut_global::<AppState>() {
            s.search_open = true;
            s.search_hits.clear();
            s.search_selected = 0;
            s.search_generation += 1;
            s.dirty.search_changed = true;
        }
        self.input.update(cx, |input, cx| input.emplace("", cx));
    }

    pub fn close(cx: &mut gpui::App) {
        if let Some(mut s) = cx.try_mut_global::<AppState>() {
            if s.search_open {
                s.search_open = false;
                s.search_hits.clear();
                s.search_selected = 0;
                s.dirty.search_changed = true;
            }
        }
    }

    fn hit_row(theme: Theme, hit: &SearchHit, selected: bool) -> impl IntoElement {
        let (kind_label, kind_color) = match hit.kind {
            HitKind::Artist => ("ARTIST", theme.ember),
            HitKind::Album => ("ALBUM", theme.fg_dim),
            HitKind::Track => ("TRACK", theme.comment),
        };
        let row = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py(px(8.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .text_color(if selected { theme.fg } else { theme.fg_dim })
            .child(
                div()
                    .w(px(52.0))
                    .text_size(px(10.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(kind_color)
                    .child(kind_label),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(theme.fg)
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(hit.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.fg_dim)
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(hit.subtitle.clone()),
                    ),
            );
        if selected {
            row.bg(theme.bg2)
        } else {
            row.hover_style(|s| s.bg(theme.bg1))
        }
    }
}

impl Render for SearchPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");
        let (search_hits, search_selected) = {
            let s = self.app_state.read(cx);
            (s.search_hits.clone(), s.search_selected)
        };
        let hits = display_order(&search_hits);
        let selected = search_selected.min(hits.len().saturating_sub(1));

        // Keep the input focused while the palette is open.
        let focus_handle = self.input.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);

        let mut panel = div()
            .id("search-palette-panel")
            .debug_selector(|| "search-palette".into())
            .w(px(640.0))
            .max_w(px(720.0))
            .max_h(px(480.0))
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .bg(theme.bg1)
            .border_1()
            .border_color(theme.bg3)
            .text_color(theme.fg)
            // Swallow clicks inside the panel so they don't hit the backdrop.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_3()
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(theme.bg3)
                    .child(
                        text_input("search-palette-input")
                            .state(self.input.downgrade())
                            .placeholder("Search artists, albums, tracks…")
                            .placeholder_color(theme.comment)
                            .text_size(px(15.0))
                            .px_2()
                            .py(px(4.0)),
                    ),
            );

        if hits.is_empty() {
            let query = self.input.read(cx).as_str().to_string();
            let hint = if query.trim().is_empty() {
                "Type to search your library"
            } else {
                "No matches"
            };
            panel = panel.child(
                div()
                    .px_4()
                    .py(px(16.0))
                    .text_size(px(13.0))
                    .text_color(theme.comment)
                    .child(hint),
            );
        } else {
            let mut list = div()
                .id("search-palette-list")
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .py_2()
                .overflow_y_scroll();
            for (row_ix, hit_ix) in hits.iter().enumerate() {
                let hit = &search_hits[*hit_ix];
                let (kind, id) = (hit.kind, std::sync::Arc::new(hit.id.as_str().to_string()));
                let controller = self.controller.clone();
                list = list.child(
                    div()
                        .id(("palette-hit", row_ix))
                        .on_click(move |_, _, cx| {
                            Self::close(cx);
                            controller.open_search_hit(kind, (*id).clone());
                        })
                        .child(Self::hit_row(theme, hit, row_ix == selected)),
                );
            }
            panel = panel.child(list);
        }

        div()
            .id("search-palette-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(Rgba::new(0.0, 0.0, 0.0, 0.55))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(120.0))
            .on_click(|_, _, cx| Self::close(cx))
            .child(panel)
    }
}

/// Indices into `hits`, grouped Artists → Albums → Tracks, preserving the
/// worker's score order within each kind. Shared by the palette render and
/// the Shell's Enter/arrow handling.
pub(crate) fn display_order(hits: &[SearchHit]) -> Vec<usize> {
    let mut out = Vec::with_capacity(hits.len());
    for kind in [HitKind::Artist, HitKind::Album, HitKind::Track] {
        out.extend(
            hits.iter()
                .enumerate()
                .filter(|(_, h)| h.kind == kind)
                .map(|(i, _)| i),
        );
    }
    out
}
