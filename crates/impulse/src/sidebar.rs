//! Sidebar view — navigation, libraries, search.
//!
//! Extracted from Shell so that hover/click events on the sidebar don't
//! re-render the header or content area. Observes only the AppState fields
//! it actually displays.

use crate::app::state::{AppState, AuthState};
use crate::app::Controller;
use crate::icons;
use crate::theme::{Page, Theme};
use gpui::{
    div, px, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window,
};

const SIDEBAR_WIDTH: f32 = 240.0;

pub struct Sidebar {
    app_state: Entity<AppState>,
}

impl Sidebar {
    pub fn new(
        _controller: Controller,
        app_state: Entity<AppState>,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self { app_state }
    }

    fn nav_item(
        &self,
        theme: Theme,
        label: &str,
        page: Page,
        active: bool,
        icon: &[u8],
    ) -> impl IntoElement {
        let bg = if active { theme.bg2 } else { theme.bg0 };
        let fg = if active { theme.fg } else { theme.fg_dim };
        let page_idx: usize = match page {
            Page::Home => 0,
            Page::Tracks => 1,
            Page::Albums => 2,
            Page::Artists => 3,
            Page::Search => 5,
            Page::Settings => 6,
            Page::AlbumDetail => 7,
            Page::ArtistDetail => 8,
        };

        div()
            .id(("nav", page_idx))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(bg)
            .text_color(fg)
            .text_size(px(14.0))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                if let Some(mut s) = cx.try_mut_global::<AppState>() {
                    s.page = page;
                    s.dirty.page_changed = true;
                }
            })
            .child(icons::icon(icon, 16.0, fg))
            .child(label.to_string())
    }

    fn library_item(
        &self,
        theme: Theme,
        name: &str,
        selected: bool,
        index: usize,
    ) -> impl IntoElement {
        let bg = if selected { theme.bg2 } else { theme.bg0 };
        let fg = if selected { theme.fg } else { theme.fg_dim };

        div()
            .id(("lib", index))
            .flex()
            .items_center()
            .px_2()
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(bg)
            .text_color(fg)
            .text_size(px(13.0))
            .cursor_pointer()
            .hover_style(|s| s.bg(theme.bg1))
            .child(name.to_string())
    }
}

impl Render for Sidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app_state.read(cx);
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");

        let mut sidebar = div()
            .flex()
            .flex_col()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .bg(theme.bg0)
            .px_2()
            .gap_2();

        // Search box
        let search_box = div()
            .id("sidebar-search")
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(theme.bg1)
            .text_size(px(13.0))
            .text_color(theme.fg_dim)
            .child(icons::icon(icons::SEARCH, 14.0, theme.fg_dim))
            .child("Search…");

        sidebar = sidebar.child(search_box);

        // Navigation
        sidebar = sidebar.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.nav_item(
                    theme,
                    "Albums",
                    Page::Albums,
                    state.page == Page::Albums,
                    icons::DISC,
                ))
                .child(self.nav_item(
                    theme,
                    "Artists",
                    Page::Artists,
                    state.page == Page::Artists,
                    icons::USER,
                ))
                .child(self.nav_item(
                    theme,
                    "Tracks",
                    Page::Tracks,
                    state.page == Page::Tracks,
                    icons::MUSIC,
                )),
        );

        // Libraries (only when logged in)
        if state.auth_state == AuthState::LoggedIn && !state.libraries.is_empty() {
            sidebar = sidebar.child(
                div()
                    .mt_2()
                    .text_size(px(11.0))
                    .text_color(theme.fg_dim)
                    .child("LIBRARIES"),
            );

            for (idx, lib) in state.libraries.iter().enumerate() {
                let selected = state.selected_library.as_deref() == Some(lib.id.as_str());
                sidebar = sidebar.child(self.library_item(theme, &lib.name, selected, idx));
            }
        }

        // System
        sidebar = sidebar.child(
            div()
                .mt_2()
                .text_size(px(11.0))
                .text_color(theme.fg_dim)
                .child("SYSTEM"),
        );
        sidebar = sidebar.child(self.nav_item(
            theme,
            "Settings",
            Page::Settings,
            state.page == Page::Settings,
            icons::GEAR,
        ));

        sidebar.into_any_element()
    }
}
