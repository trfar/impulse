//! The root GPUI view for the impulse shell: a draggable header bar with window
//! controls, a sectioned sidebar, a content region, and a floating pill-shaped
//! player bar. The full Player view opens by clicking the player bar's album art.
//!
//! State lives in the `AppState` global; the view re-renders via `observe_global`
//! when state changes.

use crate::app::image_cache::BoundedImageCache;
use crate::app::state::{AppState, LoginFocus, ViewMode};
use crate::app::Controller;
use crate::icons;
use crate::now_playing::NowPlaying;
use crate::player_bar::PlayerBar;
use crate::queue_panel::QueuePanel;
use crate::theme::Theme;
use gpui::context::AppContextEntity;
use gpui::{
    div, image_cache, img, list, px, uniform_list, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, KeystrokeEvent, ListAlignment, ListState, ParentElement, Render,
    StatefulInteractiveElement, Styled, StyledImage, Window,
};

/// Layout constants (px), sized for the ~1.2× UI scale.
const SIDEBAR_WIDTH: f32 = 240.0;

/// Format a duration as MM:SS
pub(crate) fn format_duration(d: std::time::Duration) -> String {
    let total_secs = d.as_secs();
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{}:{:02}", mins, secs)
}

/// Neutral tile drawn in place of artwork: either the item has no image URL,
/// or the URL's bytes are not in the disk cache yet and the `img` element
/// failed to load (the library scan's pre-warm fills the cache in; scrolling
/// never fetches — see [`crate::app::image_cache`]).
///
/// Kept cheap: gpui re-runs the `with_fallback` closure on every layout while
/// the fallback is shown.
#[allow(clippy::too_many_arguments)]
pub(crate) fn art_placeholder(
    theme: Theme,
    size: f32,
    radius: f32,
    full_round: bool,
    glyph: &str,
    glyph_size: f32,
    bg: gpui::Rgba,
) -> gpui::AnyElement {
    let mut d = div()
        .w(px(size))
        .h(px(size))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(glyph_size))
        .text_color(theme.fg_dim);
    d = if full_round {
        d.rounded_full()
    } else {
        d.rounded(px(radius))
    };
    d.child(glyph.to_string()).into_any_element()
}

/// Explicit column widths (px) for the track tables.
///
/// List rows are laid out as layout roots, where auto/percentage widths size to
/// content instead of the list, so flex_grow columns would collapse to text
/// width. Computing widths from the window width keeps header and rows aligned
/// at any window size.
#[derive(Clone, Copy)]
struct TrackCols {
    title: f32,
    artist: f32,
    album: f32,
    duration: f32,
}

/// Which track table a header/row belongs to.
///
/// The Tracks page and the Album detail page share one table renderer; the
/// variant selects which columns are drawn and which list a row click queues.
/// The Album variant drops the columns that are redundant inside a single
/// album (the per-row art and the album name), and the title takes the art's
/// place so the row starts at the left edge.
#[derive(Clone, Copy, PartialEq)]
enum TrackTable {
    /// Tracks page: art thumb + album column; rows queue the library tracks.
    Library,
    /// Album detail: no art/album columns; rows queue the selected album's
    /// tracks (from `tracks_cache`, never the mutable play queue).
    Album,
}

/// Shared overhead of the header and the table rows: root padding (29 * 2),
/// row side padding (px_3 * 2 = 14.4 * 2), the # column (28), the art column
/// (48), and the five gap_3 (14.4) gaps between the six columns.
const TRACK_ROW_OVERHEAD: f32 = 58.0 + 28.8 + 28.0 + 48.0 + 72.0;

/// Width of the per-row "add to queue" button slot: two 26px hitboxes with a
/// 6px gap. Fixed width keeps the glyphs vertically aligned across rows, and
/// because the slot sits *before* the duration column, the duration stays
/// pinned at the right edge.
const QUEUE_BTN_COL_W: f32 = 58.0;
/// The gap_3 (14.4px) an extra column adds to a row. Subtracting it together
/// with [`QUEUE_BTN_COL_W`] from the flexible allocation means adding the
/// button column shrinks the text columns instead of moving the duration.
const COL_GAP: f32 = 14.4;

fn track_cols(table: TrackTable, window_w: f32, sidebar_open: bool) -> TrackCols {
    let sidebar = if sidebar_open { SIDEBAR_WIDTH } else { 0.0 };
    // The button column (and its gap) comes out of the flexible allocation:
    // duration stays pinned right while the text columns shift left.
    let (overhead, total_weight) = match table {
        TrackTable::Library => (TRACK_ROW_OVERHEAD, 5.4),
        // Album detail: no art column (the title takes its place) and no album
        // column, so the freed width flows into the remaining three at the
        // same title : artist : duration ratios as the Tracks page. Fixed
        // costs: root padding (29 * 2), row px_3 (14.4 * 2), the # column, and
        // the three gap_3 gaps between #/title/artist/duration; the button
        // column and its gap are subtracted below like on the Tracks page.
        TrackTable::Album => (58.0 + 28.8 + 28.0 + 3.0 * COL_GAP, 4.0),
    };
    let grow = (window_w - sidebar - overhead - QUEUE_BTN_COL_W - COL_GAP).max(300.0);
    let unit = grow / total_weight;
    TrackCols {
        title: unit * 2.0,
        artist: unit * 1.4,
        album: match table {
            TrackTable::Library => unit * 1.4,
            // Not drawn in the Album table.
            TrackTable::Album => 0.0,
        },
        duration: unit * 0.6,
    }
}

/// Total width of a search/album row (the list's content width): window width
/// minus sidebar minus the tracks-page root padding (29 * 2).
fn track_row_width(window_w: f32, sidebar_open: bool) -> f32 {
    let sidebar = if sidebar_open { SIDEBAR_WIDTH } else { 0.0 };
    (window_w - sidebar - 58.0).max(300.0)
}

/// Where an added track lands in the play queue.
#[derive(Clone, Copy, PartialEq)]
enum QueueAddPos {
    /// Right after the current track (plays next); position 0 when idle.
    Top,
    /// Append at the end.
    Bottom,
}

/// Insert `track` into the play queue at `pos`.
///
/// The engine is the source of truth for ordering; `AppState.play_queue` is
/// the mirror the queue views render from, so both take the same insert and
/// the queue is flagged dirty. Repeated clicks stack copies — no dedupe.
fn add_to_queue(cx: &mut gpui::App, track: impulse_core::Track, pos: QueueAddPos) {
    crate::app::engine::with(|e| {
        let q = e.queue_mut();
        let idx = match pos {
            QueueAddPos::Top => q.current_index().map(|i| i + 1).unwrap_or(0),
            QueueAddPos::Bottom => q.len(),
        };
        q.insert_at(idx, track.clone());
    });
    if let Some(mut s) = cx.try_mut_global::<AppState>() {
        let idx = match pos {
            QueueAddPos::Top => s
                .current_track
                .as_ref()
                .and_then(|cur| s.play_queue.iter().position(|t| t.id == cur.id))
                .map(|i| i + 1)
                .unwrap_or(0),
            QueueAddPos::Bottom => s.play_queue.len(),
        };
        let len = s.play_queue.len();
        s.play_queue.insert(idx.min(len), track);
        s.dirty.queue_changed = true;
    }
}

/// The two per-row queue buttons (add to top / add to bottom) in a fixed-width
/// slot, right-aligned so the glyphs line up across rows and sit one gap_3
/// away from the duration column. Glyphs grow on hover via [`icons::icon_grow`]
/// — a pure style refinement, so rows full of buttons cost nothing idle.
fn queue_add_buttons(theme: Theme, idx: usize, track: &impulse_core::Track) -> impl IntoElement {
    let button = |data: &[u8], pos: QueueAddPos, id: &'static str, debug: String| {
        let t = track.clone();
        div()
            .id((id, idx))
            .debug_selector(move || debug.clone())
            .flex()
            .items_center()
            .justify_center()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover_style(|s| s.bg(theme.bg2))
            .on_click(move |_, _, cx| {
                // Keep the press off the row's play click.
                cx.stop_propagation();
                add_to_queue(cx, t.clone(), pos);
            })
            .child(icons::icon_grow(data, 16.0, 21.0, theme.fg_dim))
    };
    div()
        .id(("queue-btns", idx))
        .flex()
        .items_center()
        .justify_end()
        .gap(px(6.0))
        .w(px(QUEUE_BTN_COL_W))
        .child(button(
            icons::QUEUE_ADD_TOP,
            QueueAddPos::Top,
            "queue-add-top",
            format!("queue-add-top-{idx}"),
        ))
        .child(button(
            icons::QUEUE_ADD_BOTTOM,
            QueueAddPos::Bottom,
            "queue-add-bottom",
            format!("queue-add-bottom-{idx}"),
        ))
}

/// Grid geometry for the album and artist pages. Both lay out a fixed
/// [`GRID_COLS`]-wide grid and derive the card width from the available
/// width, so tiles scale with the window (a wider window means bigger art)
/// instead of wrapping at a fixed card size. The album gutter matches
/// `gap_4` (4 spacing steps × 0.25rem/step × 19.2px/rem = 19.2px), the
/// artist gutter `gap_6`. Used to virtualize the album grid so only visible
/// rows' artwork is decoded.
const GRID_COLS: usize = 6;
const ALBUM_GRID_GAP: f32 = 19.2;
const ARTIST_GRID_GAP: f32 = 28.8;
/// Floor for tile width. Below it we drop a column instead of shrinking
/// tiles: 160px art read as "too small" on a 2K panel, so a half-width
/// window shows three comfortable columns rather than five tiny ones.
const GRID_CARD_MIN_W: f32 = 300.0;

/// Card width for a `GRID_COLS`-column grid with `gap` gutters inside
/// `avail` px.
fn grid_card_w(avail: f32, gap: f32) -> f32 {
    ((avail - (GRID_COLS as f32 - 1.0) * gap) / GRID_COLS as f32).max(GRID_CARD_MIN_W)
}

/// Columns that actually fit at [`grid_card_w`]: [`GRID_COLS`] everywhere the
/// derived width fits, fewer on very narrow windows where the minimum card
/// width would overflow a fixed-width row. Checked by direct fit (not a
/// division) so an exact six-across fill is not truncated by float error.
fn grid_cols(avail: f32, gap: f32) -> usize {
    let card_w = grid_card_w(avail, gap);
    let mut cols = GRID_COLS;
    while cols > 1 && cols as f32 * card_w + (cols as f32 - 1.0) * gap > avail + 0.5 {
        cols -= 1;
    }
    cols
}

/// Final tile width: the six-column derived width re-solved at the chosen
/// column count so a reduced grid still fills the row exactly (no trailing
/// whitespace) instead of leaving six-column-sized tiles beside empty space.
fn grid_tile_w(avail: f32, gap: f32) -> f32 {
    let cols = grid_cols(avail, gap) as f32;
    ((avail - (cols - 1.0) * gap) / cols).max(GRID_CARD_MIN_W)
}

/// Mark the UI as buffering and ask the worker to stream `track`.
pub(crate) fn stream_now(controller: &Controller, track: impulse_core::Track, cx: &mut gpui::App) {
    let kb = cx
        .try_read_global::<AppState>()
        .map(|s| s.stream_buffer_kb)
        .unwrap_or(1048);
    if let Some(mut s) = cx.try_mut_global::<AppState>() {
        s.buffering = true;
        s.current_track = Some(track.clone());
    }
    controller.stream_track(track, kb);
}

/// Set engine volume and mirror it in AppState.
pub(crate) fn set_volume(v: f32, cx: &mut gpui::App) {
    let v = v.clamp(0.0, 1.0);
    crate::app::engine::with(|engine| engine.set_volume(v));
    if let Some(mut s) = cx.try_mut_global::<AppState>() {
        s.volume = v;
    }
}

/// Root view of the GPUI shell.
pub struct Shell {
    controller: Controller,
    app_state: Entity<AppState>,
    /// LRU-bounded decoded-image cache scoped around the whole shell.
    image_cache: Entity<BoundedImageCache>,
    /// Header bar as its own entity so hover/click events don't re-render content.
    header: Entity<crate::header::Header>,
    /// Sidebar as its own entity so hover/click events don't re-render content.
    sidebar: Entity<crate::sidebar::Sidebar>,
    /// Floating pill player bar; its own entity so playback updates don't
    /// re-render the shell.
    player_bar: Entity<PlayerBar>,
    /// Full-player view (player mode) as its own entity.
    now_playing: Entity<NowPlaying>,
    /// Collapsible queue panel (player mode).
    queue_panel: Entity<QueuePanel>,
    /// Virtualized list states (only visible rows are laid out per frame).
    search_list: ListState,
}

impl Shell {
    pub fn new(
        controller: Controller,
        app_state: Entity<AppState>,
        image_cache: Entity<BoundedImageCache>,
        hi_res_image_cache: Entity<BoundedImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_controller = controller.clone();
        let login_controller = controller.clone();
        cx.observe_keystrokes(
            move |_: &mut Shell,
                  event: &KeystrokeEvent,
                  _: &mut Window,
                  cx: &mut Context<Shell>| {
                let mods = &event.keystroke.modifiers;
                if mods.control || mods.alt || mods.platform {
                    return;
                }
                if event.keystroke.key.as_str() == "escape" {
                    let open = cx
                        .try_read_global::<AppState>()
                        .map(|s| s.help_open)
                        .unwrap_or(false);
                    if open {
                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                            s.help_open = false;
                        }
                    }
                    return;
                }
                // The login form is showing (not authenticated): route
                // keystrokes to the focused field instead of the library. The
                // form is a set of styled boxes, not native inputs, so text
                // editing is handled here and focus is tracked in AppState.
                let on_login = cx
                    .try_read_global::<AppState>()
                    .map(|s| s.auth_state != crate::app::state::AuthState::LoggedIn)
                    .unwrap_or(false);
                if on_login {
                    if let Some(ch) = &event.keystroke.key_char {
                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                            match s.login.focus {
                                LoginFocus::ServerUrl => s.login.server_url.push_str(ch),
                                LoginFocus::Username => s.login.username.push_str(ch),
                                LoginFocus::Password => s.login.password.push_str(ch),
                            }
                        }
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "backspace" => {
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                match s.login.focus {
                                    LoginFocus::ServerUrl => s.login.server_url.pop(),
                                    LoginFocus::Username => s.login.username.pop(),
                                    LoginFocus::Password => s.login.password.pop(),
                                };
                            }
                        }
                        "tab" => {
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                s.login.focus = if mods.shift {
                                    s.login.focus.prev()
                                } else {
                                    s.login.focus.next()
                                };
                            }
                        }
                        "enter" => {
                            let mut creds = None;
                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                if s.auth_state != crate::app::state::AuthState::LoggingIn {
                                    let server = s.login.server_url.trim().to_string();
                                    let user = s.login.username.trim().to_string();
                                    let pass = s.login.password.clone();
                                    if !server.is_empty() && !user.is_empty() && !pass.is_empty() {
                                        s.auth_state = crate::app::state::AuthState::LoggingIn;
                                        s.dirty.auth_changed = true;
                                        creds = Some((server, user, pass));
                                    }
                                }
                            }
                            if let Some((server, user, pass)) = creds {
                                login_controller.authenticate(server, user, pass);
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                let on_search = cx
                    .try_read_global::<AppState>()
                    .map(|s| s.page == crate::theme::Page::Search)
                    .unwrap_or(false);
                if !on_search {
                    if event.keystroke.key_char.as_deref() == Some("?") {
                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                            s.help_open = !s.help_open;
                        }
                    }
                    return;
                }
                if let Some(ch) = &event.keystroke.key_char {
                    if let Some(mut state) = cx.try_mut_global::<AppState>() {
                        state.search_query.push_str(ch);
                    }
                    return;
                }
                match event.keystroke.key.as_str() {
                    "backspace" => {
                        if let Some(mut state) = cx.try_mut_global::<AppState>() {
                            state.search_query.pop();
                        }
                    }
                    "enter" => {
                        if let Some(mut state) = cx.try_mut_global::<AppState>() {
                            let query = state.search_query.clone();
                            if !query.is_empty() && !state.search_loading {
                                state.search_loading = true;
                                search_controller.search(query);
                            }
                        }
                    }
                    _ => {}
                }
            },
        )
        .detach();

        let header = cx.new(|cx| crate::header::Header::new(app_state.clone(), cx));
        let sidebar =
            cx.new(|cx| crate::sidebar::Sidebar::new(controller.clone(), app_state.clone(), cx));
        let player_bar = cx.new(|cx| PlayerBar::new(controller.clone(), app_state.clone(), cx));
        let now_playing = cx.new(|cx| {
            NowPlaying::new(
                controller.clone(),
                app_state.clone(),
                hi_res_image_cache.clone(),
                cx,
            )
        });
        let queue_panel = cx.new(|cx| QueuePanel::new(controller.clone(), app_state.clone(), cx));

        // Register LAST among the AppState observers: this one consumes the
        // dirty flags (it resets them wholesale once it has decided whether the
        // shell re-renders), and the child views above gate their snapshot syncs
        // on those same flags. Observers fire in registration order, so the
        // children must run — and read their flags — before this clears them.

        cx.observe(&app_state, {
            let controller = controller.clone();
            move |_, entity, cx| {
                let mut need_load_libs = false;
                let mut need_load_albums = None;
                let mut need_load_artists = false;
                let mut need_load_tracks = None;

                // Check if we need to re-render based on dirty flags.
                // Position/volume changes only affect the player bar, which is always visible,
                // so we always re-render for those. But we can skip re-render for changes
                // that don't affect the current view.
                let mut should_notify = false;

                entity.update(cx, |state, _| {
                    // Check for data loading needs (only when authenticated).
                    if state.auth_state == crate::app::state::AuthState::LoggedIn {
                        if state.libraries.is_empty() && !state.loading_libraries {
                            need_load_libs = true;
                            state.loading_libraries = true;
                            state.dirty.loading_changed = true;
                        }

                        if let Some(lib_id) = &state.selected_library {
                            if state.albums.is_empty() && !state.loading_albums {
                                need_load_albums = Some(lib_id.clone());
                                state.loading_albums = true;
                                state.dirty.loading_changed = true;
                            }
                        }

                        if state.page == crate::theme::Page::Artists
                            && state.artists.is_empty()
                            && !state.loading_artists
                        {
                            need_load_artists = true;
                            state.loading_artists = true;
                            state.dirty.loading_changed = true;
                        }

                        if state.page == crate::theme::Page::Tracks
                            && state.library_tracks.is_empty()
                            && !state.loading_library_tracks
                        {
                            if let Some(lib_id) = &state.selected_library {
                                need_load_tracks = Some(lib_id.clone());
                                state.loading_library_tracks = true;
                                state.dirty.loading_changed = true;
                            }
                        }
                    }

                    // Determine if we should re-render based on what changed.
                    // Page-aware: only re-render for changes relevant to the current view.
                    let page = state.page;

                    // Always re-render for: playback changes, track changes, position updates,
                    // view mode changes, page changes, sidebar changes, loading changes, errors, auth.
                    // Player bar is visible when current_track.is_some(), so playback changes
                    // should always trigger re-renders when a track is playing.
                    // Playback-driven widgets (NowPlaying, QueuePanel,
                    // PlayerBar) observe AppState themselves; the shell only
                    // re-renders when the track changes (shows/hides the bar)
                    // — position ticks never rebuild the whole shell.
                    if state.dirty.track_changed {
                        should_notify = true;
                    }

                    // Always re-render for these regardless of view mode.
                    if state.dirty.view_mode_changed
                        || state.dirty.page_changed
                        || state.dirty.sidebar_changed
                        || state.dirty.loading_changed
                        || state.dirty.error_changed
                        || state.dirty.auth_changed
                    {
                        should_notify = true;
                    }

                    // Page-aware: only re-render for data changes if the relevant page is visible.
                    if !should_notify {
                        match page {
                            crate::theme::Page::Home => {
                                // Home page shows recent/featured content - no specific data dependency.
                            }
                            crate::theme::Page::Tracks => {
                                // Tracks page needs tracks_changed or loading_changed.
                                if state.dirty.tracks_changed {
                                    should_notify = true;
                                }
                            }
                            crate::theme::Page::Albums => {
                                // Albums page needs albums_changed.
                                if state.dirty.albums_changed {
                                    should_notify = true;
                                }
                            }
                            crate::theme::Page::Artists => {
                                // Artists page needs artists_changed.
                                if state.dirty.artists_changed {
                                    should_notify = true;
                                }
                            }
                            crate::theme::Page::Search => {
                                // Search page needs search_changed.
                                if state.dirty.search_changed {
                                    should_notify = true;
                                }
                            }
                            crate::theme::Page::AlbumDetail => {
                                // Album detail needs tracks_changed (for album tracks).
                                if state.dirty.tracks_changed {
                                    should_notify = true;
                                }
                            }
                            crate::theme::Page::ArtistDetail => {
                                // Artist detail needs tracks_changed or albums_changed.
                                if state.dirty.tracks_changed || state.dirty.albums_changed {
                                    should_notify = true;
                                }
                            }
                            crate::theme::Page::Settings => {
                                // Settings page - no specific data changes needed.
                            }
                        }
                    }

                    // Clear flags after checking by resetting to default.
                    state.dirty = crate::app::state::DirtyFlags::default();
                });

                if need_load_libs {
                    controller.load_libraries();
                }
                if let Some(lib_id) = need_load_albums {
                    controller.load_albums(lib_id, 0, 100);
                }
                if need_load_artists {
                    controller.load_artists(0, 100);
                }
                if let Some(lib_id) = need_load_tracks {
                    controller.load_library_tracks(lib_id, 0, 100);
                }

                if should_notify {
                    cx.notify();
                }
            }
        })
        .detach();
        Shell {
            controller,
            app_state,
            image_cache,
            header,
            sidebar,
            player_bar,
            now_playing,
            queue_panel,
            search_list: ListState::new(0, ListAlignment::Top, px(240.0)),
        }
    }

    fn content(&mut self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        use crate::app::state::AuthState;
        use crate::theme::Page;

        if state.auth_state != AuthState::LoggedIn {
            return self.login_form(theme, state);
        }

        let page = match state.page {
            Page::Home => self.home_page(theme, state),
            Page::Tracks => self.tracks_page(theme, state, window_w),
            Page::Albums => self.albums_page(theme, state, window_w),
            Page::Artists => self.artists_page(theme, state, window_w),
            Page::Search => self.search_page(theme, state, window_w),
            Page::Settings => self.settings_page(theme, state),
            Page::AlbumDetail => self.album_detail_page(theme, state, window_w),
            Page::ArtistDetail => self.artist_detail_page(theme, state, window_w),
        };

        if let Some(err) = &state.error_message {
            let banner = div()
                .px_4()
                .py_2()
                .bg(theme.cinder)
                .text_color(theme.bg_deep)
                .text_size(px(14.0))
                .child(err.clone());
            return div().flex().flex_col().flex_1().child(banner).child(page);
        }

        page
    }

    // ── Pages ──

    fn home_page(&self, theme: Theme, _state: &AppState) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_4()
            .child(
                div()
                    .text_size(px(38.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.fg)
                    .child("Welcome"),
            )
            .child(
                div()
                    .text_size(px(17.0))
                    .text_color(theme.fg_dim)
                    .child("Your Jellyfin music library, streamlined."),
            )
            .child(
                div()
                    .text_size(px(14.0))
                    .text_color(theme.comment)
                    .child("Select Albums, Artists, or Tracks from the sidebar to get started."),
            )
    }

    fn tracks_page(&mut self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        let cols = track_cols(TrackTable::Library, window_w, state.sidebar_open);
        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(29.0))
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(31.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.fg)
                            .child("Tracks"),
                    )
                    .child(div().w(px(48.0)).h(px(3.0)).rounded(px(1.5)).bg(theme.fg)),
            )
            .child(Self::track_table_header(theme, cols, TrackTable::Library));

        let tracks = &state.library_tracks;
        let tracks_len = tracks.len();
        if tracks_len == 0 && !state.loading_library_tracks {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(17.0))
                    .text_color(theme.comment)
                    .child("No tracks found. Load your library to get started."),
            );
            return root;
        }

        // Uniform virtualized list: rows are equal-height and always laid out at
        // the list's full width, so table columns stay aligned with the header.
        let has_more =
            state.library_tracks_total > 0 && (tracks_len as u32) < state.library_tracks_total;
        let desired = tracks_len + usize::from(has_more);
        let controller = self.controller.clone();
        let library_id = state.selected_library.clone().unwrap_or_default();
        let offset = state.library_tracks_offset;
        let list_el = uniform_list("tracks-list", desired, move |range, _window, cx| {
            range
                .map(|ix| {
                    if ix < tracks_len {
                        if let Some(s) = cx.try_read_global::<AppState>() {
                            if let Some(track) = s.library_tracks.get(ix) {
                                let playing = s
                                    .current_track
                                    .as_ref()
                                    .map(|t| t.id == track.id)
                                    .unwrap_or(false);
                                return Shell::track_table_row(
                                    theme,
                                    controller.clone(),
                                    ix,
                                    track,
                                    playing,
                                    cols,
                                    TrackTable::Library,
                                )
                                .into_any_element();
                            }
                        }
                        div().into_any_element()
                    } else {
                        let controller = controller.clone();
                        let library_id = library_id.clone();
                        div()
                            .id("tracks-load-more")
                            .flex()
                            .items_center()
                            .justify_center()
                            .py_3()
                            .cursor_pointer()
                            .text_size(px(14.0))
                            .text_color(theme.fg_dim)
                            .on_click(move |_, _, cx| {
                                if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                    if !s.loading_library_tracks {
                                        s.loading_library_tracks = true;
                                        controller.load_more_tracks(
                                            library_id.clone(),
                                            offset,
                                            100,
                                        );
                                    }
                                }
                            })
                            .child("Load more…")
                            .into_any_element()
                    }
                })
                .collect::<Vec<_>>()
        });

        // Wrap in a bounded, full-width container and let the list fill it, so
        // every row lays out at the content width (aligns with the header).
        root = root.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .overflow_hidden()
                .child(list_el.size_full()),
        );
        root
    }

    /// Column header row for a track table. Mirrors the row children and
    /// widths so header and data share centerlines. The Album table omits the
    /// art spacer and the album column — neither is drawn in its rows.
    fn track_table_header(theme: Theme, cols: TrackCols, table: TrackTable) -> gpui::Div {
        let mut header = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.comment)
            .child(div().w(px(28.0)).child("#"));
        if table == TrackTable::Library {
            // Art spacer: keeps the title's start aligned with the rows' thumb
            // column.
            header = header.child(div().w(px(48.0)));
        }
        header = header.child(div().w(px(cols.title)).child("TITLE")).child(
            div()
                .w(px(cols.artist))
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .child("ARTIST"),
        );
        if table == TrackTable::Library {
            header = header.child(
                div()
                    .w(px(cols.album))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child("ALBUM"),
            );
        }
        header
            // Button column: fixed-width spacer, no title (the glyphs
            // are self-explanatory; duration stays pinned right).
            .child(div().w(px(QUEUE_BTN_COL_W)))
            .child(
                div()
                    .w(px(cols.duration))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child("DURATION"),
            )
    }

    /// Table row shared by the Tracks page and the Album detail page: relative
    /// number, title, artist, duration — plus the art thumb and album column on
    /// the Tracks page only (redundant inside a single album). Columns match
    /// the header row's widths so everything shares centerlines.
    fn track_table_row(
        theme: Theme,
        controller: Controller,
        idx: usize,
        track: &impulse_core::Track,
        playing: bool,
        cols: TrackCols,
        table: TrackTable,
    ) -> impl IntoElement {
        let track_clone = track.clone();
        let row_id = match table {
            TrackTable::Library => ("lib-track", idx),
            TrackTable::Album => ("album-track", idx),
        };

        let mut row = div()
            .id(row_id)
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(if playing { theme.bg2 } else { theme.bg0 })
            .hover_style(|s| s.bg(theme.bg1))
            .on_click(move |_, _, cx| {
                // Queue the whole list this row belongs to and jump to the
                // clicked track. The Album table queues the album's tracks from
                // the cache — never the mutable play queue.
                let (queue, index, buffer_kb) = cx
                    .try_read_global::<AppState>()
                    .map(|s| {
                        let all = match table {
                            TrackTable::Library => s.library_tracks.clone(),
                            TrackTable::Album => s
                                .selected_album
                                .as_ref()
                                .and_then(|a| s.tracks_cache.get(a.id.as_str()))
                                .cloned()
                                .unwrap_or_default(),
                        };
                        let index = all.iter().position(|t| t.id == track_clone.id);
                        (all, index, s.stream_buffer_kb)
                    })
                    .unwrap_or((Vec::new(), None, 1048));

                crate::app::engine::with(|engine| {
                    engine.set_queue(queue);
                    if let Some(i) = index {
                        engine.queue_mut().play_at(i);
                    }
                });
                if let Some(mut state) = cx.try_mut_global::<AppState>() {
                    state.buffering = true;
                    state.current_track = Some(track_clone.clone());
                }
                controller.stream_track(track_clone.clone(), buffer_kb);
            });

        row = row.child(
            div()
                .w(px(28.0))
                .text_size(px(14.0))
                .text_color(theme.fg_dim)
                .child(format!("{}", idx + 1)),
        );
        if table == TrackTable::Library {
            // Per-row art thumb; the Album table's title takes its place.
            row = row.child(match track.image_url.clone() {
                Some(url) => img(url)
                    .with_fallback(move || {
                        art_placeholder(theme, 48.0, 6.0, false, "♫", 18.0, theme.bg2)
                    })
                    .w(px(48.0))
                    .h(px(48.0))
                    .rounded(px(6.0))
                    .into_any_element(),
                None => art_placeholder(theme, 48.0, 6.0, false, "♫", 18.0, theme.bg2),
            });
        }
        row = row
            .child(
                div()
                    .w(px(cols.title))
                    .text_size(px(15.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.fg)
                    .truncate()
                    .child(track.title.clone()),
            )
            .child(
                div()
                    .w(px(cols.artist))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .text_size(px(13.0))
                    .text_color(theme.fg_dim)
                    .child(track.artist.clone()),
            );
        if table == TrackTable::Library {
            row = row.child(
                div()
                    .w(px(cols.album))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .text_size(px(13.0))
                    .text_color(theme.fg_dim)
                    .child(track.album.clone()),
            );
        }
        row = row.child(queue_add_buttons(theme, idx, track)).child(
            div()
                .w(px(cols.duration))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(theme.fg_dim)
                .child(format_duration(track.duration)),
        );
        row
    }

    fn albums_page(&self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        let mut root = div().flex().flex_col().flex_1().p(px(29.0)).gap_4().child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(31.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.fg)
                        .child("Albums"),
                )
                .child(div().w(px(48.0)).h(px(3.0)).rounded(px(1.5)).bg(theme.fg)),
        );
        if state.loading_albums {
            root = root.child(
                div()
                    .text_size(px(17.0))
                    .text_color(theme.fg_dim)
                    .child("Loading..."),
            );
        }

        if !state.albums.is_empty() {
            // Virtualized grid: each uniform_list row holds a fixed number of
            // album cards, so only the rows scrolled into view ever decode their
            // artwork. A plain flex_wrap rendered every cover at once, which spiked
            // RSS to ~200MB for a few hundred albums.
            let albums_len = state.albums.len();
            let has_more = state.albums_total > 0 && (albums_len as u32) < state.albums_total;
            let sidebar = if state.sidebar_open {
                SIDEBAR_WIDTH
            } else {
                0.0
            };
            let avail = (window_w - sidebar - 58.0).max(GRID_CARD_MIN_W);
            let cols = grid_cols(avail, ALBUM_GRID_GAP);
            let card_w = grid_tile_w(avail, ALBUM_GRID_GAP);
            let row_count = albums_len.div_ceil(cols);
            let desired = row_count + usize::from(has_more);
            let controller = self.controller.clone();
            let library_id = state.selected_library.clone().unwrap_or_default();
            let offset = state.albums_offset;

            let list = uniform_list("albums-grid", desired, move |range, _window, cx| {
                range
                    .map(|ix| {
                        if ix < row_count {
                            let start = ix * cols;
                            let mut row = div()
                                .id(("album-row", ix))
                                .flex()
                                .gap_4()
                                .w_full()
                                // Inter-row breathing room: the gap between a
                                // card's year line and the next row's covers is
                                // what tells the eye which label belongs to
                                // which sleeve while scrolling, so it needs to
                                // clearly exceed the gutter inside a card.
                                .py(px(28.0));
                            if let Some(s) = cx.try_read_global::<AppState>() {
                                for album in s.albums.iter().skip(start).take(cols) {
                                    row = row.child(Self::album_card(
                                        theme,
                                        controller.clone(),
                                        album,
                                        card_w,
                                    ));
                                }
                            }
                            row.into_any_element()
                        } else {
                            let controller = controller.clone();
                            let library_id = library_id.clone();
                            div()
                                .id("albums-load-more-row")
                                .flex()
                                .justify_center()
                                .w_full()
                                .py_3()
                                .child(
                                    div()
                                        .id("albums-load-more")
                                        .w(px(card_w))
                                        .h(px(card_w))
                                        .rounded(px(10.0))
                                        .bg(theme.bg1)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(14.0))
                                        .text_color(theme.fg_dim)
                                        .on_click(move |_, _, cx| {
                                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                                if !s.loading_albums {
                                                    s.loading_albums = true;
                                                    controller.load_more_albums(
                                                        library_id.clone(),
                                                        offset,
                                                        100,
                                                    );
                                                }
                                            }
                                        })
                                        .child("Load more…"),
                                )
                                .into_any_element()
                        }
                    })
                    .collect::<Vec<_>>()
            });

            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(list.size_full()),
            );
        } else if !state.loading_albums {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(17.0))
                    .text_color(theme.comment)
                    .child("No albums found. Load your library to get started."),
            );
        }

        root
    }

    fn artists_page(&self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        let mut root = div().flex().flex_col().flex_1().p(px(29.0)).gap_4().child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(31.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.fg)
                        .child("Artists"),
                )
                .child(div().w(px(48.0)).h(px(3.0)).rounded(px(1.5)).bg(theme.fg)),
        );

        if !state.artists.is_empty() {
            // Virtualized grid: same uniform_list approach as albums, but with
            // circular artwork. Each row holds a fixed number of tiles, so only
            // the rows scrolled into view ever decode their art. The old
            // flex_wrap rendered every circle at once; at 320px artwork the
            // painted set exceeded the image cache's 24 MiB budget, so the
            // cache evicted still-visible images and re-decoded them every
            // frame (flashing artwork, high CPU).
            let artists_len = state.artists.len();
            let has_more = state.artists_total > 0 && (artists_len as u32) < state.artists_total;
            let sidebar = if state.sidebar_open {
                SIDEBAR_WIDTH
            } else {
                0.0
            };
            let avail = (window_w - sidebar - 58.0).max(GRID_CARD_MIN_W);
            let cols = grid_cols(avail, ARTIST_GRID_GAP);
            let card_w = grid_tile_w(avail, ARTIST_GRID_GAP);
            let row_count = artists_len.div_ceil(cols);
            let desired = row_count + usize::from(has_more);
            let controller = self.controller.clone();
            let offset = state.artists_offset;

            let list = uniform_list("artists-grid", desired, move |range, _window, cx| {
                range
                    .map(|ix| {
                        if ix < row_count {
                            let start = ix * cols;
                            let mut row = div()
                                .id(("artist-row", ix))
                                .flex()
                                .gap_6()
                                .w_full()
                                // Breathing room between grid rows: without
                                // it a name sitting under its circle reads as
                                // belonging to the artwork below it.
                                .py(px(14.0));
                            if let Some(s) = cx.try_read_global::<AppState>() {
                                for artist in s.artists.iter().skip(start).take(cols) {
                                    row = row.child(Self::artist_circle(theme, artist, card_w));
                                }
                            }
                            row.into_any_element()
                        } else {
                            let controller = controller.clone();
                            div()
                                .id("artists-load-more-row")
                                .flex()
                                .justify_center()
                                .w_full()
                                .py_3()
                                .child(
                                    div()
                                        .id("artists-load-more")
                                        .w(px(card_w))
                                        .h(px(card_w))
                                        .rounded_full()
                                        .bg(theme.bg1)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(14.0))
                                        .text_color(theme.fg_dim)
                                        .on_click(move |_, _, cx| {
                                            if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                                if !s.loading_artists {
                                                    s.loading_artists = true;
                                                    controller.load_more_artists(offset, 100);
                                                }
                                            }
                                        })
                                        .child("Load more…"),
                                )
                                .into_any_element()
                        }
                    })
                    .collect::<Vec<_>>()
            });

            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(list.size_full()),
            );
        } else if !state.loading_artists {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(17.0))
                    .text_color(theme.comment)
                    .child("No artists found."),
            );
        }

        root
    }

    fn search_page(&mut self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(29.0))
            .gap_4()
            .child(
                div()
                    .text_size(px(31.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.fg)
                    .child("Search"),
            )
            .child(
                div()
                    .text_size(px(17.0))
                    .text_color(theme.fg_dim)
                    .child("Find tracks in your library"),
            );

        let search_input = div()
            .id("search-input")
            .flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(theme.bg1)
                    .text_color(if state.search_query.is_empty() {
                        theme.comment
                    } else {
                        theme.fg
                    })
                    .child(if state.search_query.is_empty() {
                        "Type to search…".to_string()
                    } else {
                        state.search_query.clone()
                    }),
            )
            .child(
                div()
                    .id("search-button")
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(theme.ember)
                    .cursor_pointer()
                    .text_color(theme.bg_deep)
                    .font_weight(FontWeight::MEDIUM)
                    .on_click({
                        let controller = self.controller.clone();
                        move |_, _, cx| {
                            if let Some(mut state) = cx.try_mut_global::<AppState>() {
                                let query = state.search_query.clone();
                                if !query.is_empty() && !state.search_loading {
                                    state.search_loading = true;
                                    controller.search(query);
                                }
                            }
                        }
                    })
                    .child("Search"),
            );

        root = root.child(search_input);

        if state.search_loading {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.fg_dim)
                    .child("Searching..."),
            );
        } else if state.search_results.is_empty() {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.comment)
                    .child("Enter a search query above"),
            );
        } else {
            let results_len = state.search_results.len();
            if self.search_list.item_count() != results_len {
                self.search_list.reset(results_len);
            }
            let controller = self.controller.clone();
            let row_w = track_row_width(window_w, state.sidebar_open);
            let results = list(self.search_list.clone(), move |ix, _window, cx| {
                if let Some(s) = cx.try_read_global::<AppState>() {
                    if let Some(track) = s.search_results.get(ix) {
                        let playing = s
                            .current_track
                            .as_ref()
                            .map(|t| t.id == track.id)
                            .unwrap_or(false);
                        return Shell::track_row(
                            theme,
                            controller.clone(),
                            ix,
                            track,
                            playing,
                            row_w,
                        )
                        .into_any_element();
                    }
                }
                div().into_any_element()
            });
            root = root.child(results.flex_1().w_full());
        }

        root
    }

    fn settings_page(&self, theme: Theme, state: &AppState) -> gpui::Div {
        use crate::theme::Depth;

        let depths = [
            ("Hard", Depth::Hard),
            ("Medium", Depth::Medium),
            ("Soft", Depth::Soft),
        ];
        let buffers = [256u32, 512, 1048, 2096, 4192];

        div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(29.0))
            .gap_2()
            .child(
                div()
                    .text_size(px(31.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.fg)
                    .child("Settings"),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_5()
                    .overflow_y_scroll()
                    .child({
                        let mut row = div().flex().gap_2();
                        for (label, depth) in depths.iter() {
                            let depth = *depth;
                            let active = state.theme_depth == depth;
                            row = row.child(
                                div()
                                    .id(*label)
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(if active { theme.ember } else { theme.bg1 })
                                    .text_color(if active { theme.bg_deep } else { theme.fg_dim })
                                    .on_click(move |_, _, cx| {
                                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                            s.theme_depth = depth;
                                        }
                                        if let Some(mut t) = cx.try_mut_global::<Theme>() {
                                            *t = Theme::dark(depth);
                                        }
                                    })
                                    .child(*label),
                            );
                        }
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.fg)
                                    .child("Appearance"),
                            )
                            .child(row)
                    })
                    .child({
                        let controller = self.controller.clone();
                        let controller_full = self.controller.clone();
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.fg)
                                    .child("Library index"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("rescan-incremental")
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .bg(theme.bg1)
                                            .text_color(theme.fg_dim)
                                            .on_click(move |_, _, _| {
                                                controller.scan(false);
                                            })
                                            .child("Rescan library"),
                                    )
                                    .child(
                                        div()
                                            .id("rescan-full")
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .bg(theme.bg1)
                                            .text_color(theme.fg_dim)
                                            .on_click(move |_, _, _| {
                                                controller_full.scan(true);
                                            })
                                            .child("Full rescan"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.comment)
                                    .child(
                                        "Browsing is served from the local index; a scan refreshes it \
                                         in the background. Full rescan also removes items deleted on \
                                         the server.",
                                    ),
                            )
                    })
                    .child({
                        let mut row = div().flex().gap_2();
                        for kb in buffers.iter() {
                            let kb = *kb;
                            let active = state.stream_buffer_kb == kb;
                            let label = if kb >= 1024 {
                                format!("{} MB", kb / 1024)
                            } else {
                                format!("{} KB", kb)
                            };
                            row = row.child(
                                div()
                                    .id(("stream-buf", kb))
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(if active { theme.ember } else { theme.bg1 })
                                    .text_color(if active { theme.bg_deep } else { theme.fg_dim })
                                    .on_click(move |_, _, cx| {
                                        if let Some(mut s) = cx.try_mut_global::<AppState>() {
                                            s.stream_buffer_kb = kb;
                                        }
                                    })
                                    .child(label),
                            );
                        }
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.fg)
                                    .child("Streaming buffer"),
                            )
                            .child(row)
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.comment)
                                    .child(
                                        "Audio is buffered before playback starts; the feeder keeps the \
                                         buffer topped up with backpressure. Higher values absorb network \
                                         jitter for steady playback at the cost of memory. Applies to the \
                                         next track.",
                                    ),
                            )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.fg)
                                    .child("About"),
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.comment)
                                    .child("impulse 0.1.0 — GPUI frontend. Direct stream (static=true), \
                                             no server transcoding."),
                            ),
                    )
            )
    }

    fn album_detail_page(&mut self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        let album = match &state.selected_album {
            Some(a) => a,
            None => {
                return div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.fg_dim)
                    .child("No album selected");
            }
        };

        // Length only: the rows themselves are read from `tracks_cache` inside
        // the list closure, so the page never clones the whole track list per
        // frame.
        let tracks_len = state
            .tracks_cache
            .get(album.id.as_str())
            .map(|v| v.len())
            .unwrap_or(0);
        let cols = track_cols(TrackTable::Album, window_w, state.sidebar_open);

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(29.0))
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        // The album sleeve. Same `img` path — and therefore the
                        // same disk-backed, budgeted cache and art quality — as
                        // the Albums grid. No back button: the sidebar and
                        // header tabs navigate away.
                        match album.image_url.clone() {
                            Some(url) => img(url)
                                .with_fallback(move || {
                                    art_placeholder(theme, 160.0, 10.0, false, "♫", 44.0, theme.bg2)
                                })
                                .w(px(160.0))
                                .h(px(160.0))
                                .rounded(px(10.0))
                                .into_any_element(),
                            None => {
                                art_placeholder(theme, 160.0, 10.0, false, "♫", 44.0, theme.bg2)
                            }
                        },
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(31.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.fg)
                                    .child(album.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(17.0))
                                    .text_color(theme.fg_dim)
                                    .child(album.artist.clone()),
                            ),
                    ),
            )
            .child(Self::track_table_header(theme, cols, TrackTable::Album));

        if state.loading_tracks {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.fg_dim)
                    .child("Loading tracks..."),
            );
        } else if tracks_len == 0 {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.fg_dim)
                    .child("No tracks found"),
            );
        } else {
            // Same virtualized uniform list as the Tracks page: only the rows
            // scrolled into view are laid out. Album tracks arrive in a single
            // fetch, so there is no "Load more" row.
            let controller = self.controller.clone();
            let album_id = album.id.0.clone();
            let list_el = uniform_list(
                "album-tracks-list",
                tracks_len,
                move |range, _window, cx| {
                    range
                        .map(|ix| {
                            if let Some(s) = cx.try_read_global::<AppState>() {
                                if let Some(list_tracks) = s.tracks_cache.get(album_id.as_str()) {
                                    if let Some(track) = list_tracks.get(ix) {
                                        let playing = s
                                            .current_track
                                            .as_ref()
                                            .map(|t| t.id == track.id)
                                            .unwrap_or(false);
                                        return Shell::track_table_row(
                                            theme,
                                            controller.clone(),
                                            ix,
                                            track,
                                            playing,
                                            cols,
                                            TrackTable::Album,
                                        )
                                        .into_any_element();
                                    }
                                }
                            }
                            div().into_any_element()
                        })
                        .collect::<Vec<_>>()
                },
            );

            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(list_el.size_full()),
            );
        }

        root
    }

    fn artist_detail_page(&self, theme: Theme, state: &AppState, window_w: f32) -> gpui::Div {
        let artist = match &state.selected_artist {
            Some(a) => a,
            None => {
                return div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.fg_dim)
                    .child("No artist selected");
            }
        };

        let artist_albums: Vec<_> = state
            .albums
            .iter()
            .filter(|a| a.artist == artist.name)
            .cloned()
            .collect();

        let mut root = div().flex().flex_col().flex_1().p(px(29.0)).gap_4().child(
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .id("back-to-artists")
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.bg1)
                        .cursor_pointer()
                        .text_color(theme.fg)
                        .on_click(|_, _, cx| {
                            if let Some(mut state) = cx.try_mut_global::<AppState>() {
                                state.page = crate::theme::Page::Artists;
                            }
                        })
                        .child(icons::icon(icons::ARROW_LEFT, 16.0, theme.fg))
                        .child("Back"),
                )
                .child(
                    div()
                        .text_size(px(31.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.fg)
                        .child(artist.name.clone()),
                ),
        );

        if artist_albums.is_empty() {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.fg_dim)
                    .child("No albums found for this artist"),
            );
        } else {
            let sidebar = if state.sidebar_open {
                SIDEBAR_WIDTH
            } else {
                0.0
            };
            let avail = (window_w - sidebar - 58.0).max(GRID_CARD_MIN_W);
            let card_w = grid_tile_w(avail, ALBUM_GRID_GAP);
            let grid =
                div()
                    .id("artist-albums")
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .flex_1()
                    .overflow_y_scroll()
                    .content_start()
                    .children(artist_albums.iter().map(|album| {
                        Self::album_card(theme, self.controller.clone(), album, card_w)
                    }));
            root = root.child(grid);
        }

        root
    }

    // ── Reusable components ──

    fn album_card(
        theme: Theme,
        controller: Controller,
        album: &impulse_core::Album,
        card_w: f32,
    ) -> impl IntoElement {
        let year_text = album
            .year
            .map(|y| y.to_string())
            .unwrap_or_else(|| "Unknown".to_string());

        // Capture only the id for the click handler. Cloning the whole Album here
        // (as this did before) copied id/title/artist/genre/image_url on every
        // card on every frame; the click is rare, so look the album up in state
        // by id instead and keep the per-frame capture to a single short String.
        let album_id = album.id.0.clone();
        // Corner radii and label sizes scale with the card so the text under
        // the artwork grows proportionally with it on the 6-across grid.
        let scale = card_w / 216.0;

        div()
            .id(album_id.clone())
            .w(px(card_w))
            .flex()
            .flex_col()
            .gap_2()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                if let Some(mut state) = cx.try_mut_global::<AppState>() {
                    if let Some(found) = state.albums.iter().find(|a| a.id.0 == album_id).cloned() {
                        state.selected_album = Some(found);
                        state.page = crate::theme::Page::AlbumDetail;
                        if !state.loading_tracks {
                            state.loading_tracks = true;
                            controller.load_album_tracks(album_id.clone());
                        }
                    }
                }
            })
            .child(if let Some(ref image_url) = album.image_url {
                img(image_url.clone())
                    .with_fallback(move || {
                        art_placeholder(
                            theme,
                            card_w,
                            10.0 * scale,
                            false,
                            "♫",
                            38.0 * scale,
                            theme.bg2,
                        )
                    })
                    .w(px(card_w))
                    .h(px(card_w))
                    .rounded(px(10.0 * scale))
                    .into_any_element()
            } else {
                art_placeholder(
                    theme,
                    card_w,
                    10.0 * scale,
                    false,
                    "♫",
                    38.0 * scale,
                    theme.bg2,
                )
            })
            .child(
                // Deterministic label block, same pattern as artist_circle:
                // uniform_list measures row 0 and spaces every row by that one
                // height, so wrapping text must be clamped into a fixed box or
                // a tall title overlaps the next row's artwork. Title gets two
                // lines; artist and year are single lines with an ellipsis.
                // A one-line title is vertically centered in its two-line box
                // (sharing the midline a two-line title would occupy) while
                // the artist/year lines stay pinned, so labels align across
                // the row. Alignment is resolved by the same flex pass — no
                // extra layout work.
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .text_size(px(14.0 * scale))
                    .line_height(px(18.0 * scale))
                    .h(px(36.0 * scale))
                    .line_clamp(2)
                    .text_ellipsis()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.fg)
                    .child(album.title.clone()),
            )
            .child(
                div()
                    .text_size(px(12.0 * scale))
                    .line_height(px(16.0 * scale))
                    .h(px(16.0 * scale))
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_color(theme.fg_dim)
                    .child(album.artist.clone()),
            )
            .child(
                div()
                    .text_size(px(11.0 * scale))
                    .line_height(px(14.0 * scale))
                    .h(px(14.0 * scale))
                    .text_color(theme.comment)
                    .child(year_text),
            )
    }

    fn artist_circle(theme: Theme, artist: &impulse_core::Artist, card_w: f32) -> impl IntoElement {
        let album_count = artist
            .album_count
            .map(|c| format!("{} album{}", c, if c == 1 { "" } else { "s" }))
            .unwrap_or_default();

        let artist_clone = artist.clone();
        // Circles keep the old 200-in-216 inset ratio; glyphs and labels scale
        // with the column so the whole tile grows proportionally.
        let scale = card_w / 216.0;
        let circle_w = card_w * 200.0 / 216.0;

        div()
            .id(artist.id.to_string())
            .w(px(card_w))
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                if let Some(mut state) = cx.try_mut_global::<AppState>() {
                    state.selected_artist = Some(artist_clone.clone());
                    state.page = crate::theme::Page::ArtistDetail;
                }
            })
            .child(if let Some(ref image_url) = artist.image_url {
                img(image_url.clone())
                    .with_fallback(move || {
                        art_placeholder(theme, circle_w, 0.0, true, "👤", 48.0 * scale, theme.bg2)
                    })
                    .w(px(circle_w))
                    .h(px(circle_w))
                    .rounded_full()
                    .into_any_element()
            } else {
                art_placeholder(theme, circle_w, 0.0, true, "👤", 48.0 * scale, theme.bg2)
            })
            .child(
                // Fixed two-line name block. uniform_list measures row 0 and
                // spaces every row by that one height, so a wrapping name must
                // not make its row taller than the measured row (it would
                // overlap the next row's artwork). Clamp at two lines with an
                // ellipsis and reserve exactly two lines of height, so every
                // tile — and every row — has the same height.
                div()
                    .text_size(px(15.0 * scale))
                    .line_height(px(19.0 * scale))
                    .h(px(38.0 * scale))
                    .line_clamp(2)
                    .text_ellipsis()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.fg)
                    .child(artist.name.clone()),
            )
            .child(
                div()
                    .text_size(px(13.0 * scale))
                    .line_height(px(16.0 * scale))
                    .h(px(16.0 * scale))
                    .text_color(theme.fg_dim)
                    .child(album_count),
            )
    }

    fn track_row(
        theme: Theme,
        controller: Controller,
        idx: usize,
        track: &impulse_core::Track,
        playing: bool,
        row_w: f32,
    ) -> impl IntoElement {
        let track_clone = track.clone();

        let (row_bg, title_color) = if playing {
            (theme.bg2, theme.ember)
        } else {
            (theme.bg1, theme.fg)
        };

        div()
            .id(("track-row", idx))
            .flex()
            .w(px(row_w))
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(row_bg)
            .cursor_pointer()
            .hover_style(|style| style.bg(theme.bg2))
            .on_click(move |_, _, cx| {
                let (queue, index, buffer_kb) = cx
                    .try_read_global::<AppState>()
                    .map(|s| {
                        (
                            s.play_queue.clone(),
                            s.play_queue.iter().position(|t| t.id == track_clone.id),
                            s.stream_buffer_kb,
                        )
                    })
                    .unwrap_or((Vec::new(), None, 1048));

                crate::app::engine::with(|engine| {
                    engine.set_queue(queue);
                    if let Some(i) = index {
                        engine.queue_mut().play_at(i);
                    }
                });
                if let Some(mut state) = cx.try_mut_global::<AppState>() {
                    state.buffering = true;
                    state.current_track = Some(track_clone.clone());
                }
                controller.stream_track(track_clone.clone(), buffer_kb);
            })
            .child(
                div()
                    .w(px(29.0))
                    .text_size(px(14.0))
                    .text_color(theme.fg_dim)
                    .child(format!("{}", idx + 1)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(row_w
                        - 29.0
                        - 90.0
                        - 28.8
                        - 28.8
                        - QUEUE_BTN_COL_W
                        - COL_GAP))
                    .child(
                        div()
                            .text_size(px(17.0))
                            .text_color(title_color)
                            .child(track.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(theme.fg_dim)
                            .child(track.artist.clone()),
                    ),
            )
            .child(queue_add_buttons(theme, idx, track))
            .child(
                div()
                    .w(px(90.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .text_size(px(14.0))
                    .text_color(theme.fg_dim)
                    .child(format_duration(track.duration)),
            )
    }

    fn login_form(&self, theme: Theme, state: &AppState) -> gpui::Div {
        use crate::app::state::AuthState;

        const FIELD_W: f32 = 380.0;

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_4()
            .child(
                div()
                    .text_size(px(31.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.fg)
                    .child("Connect to Jellyfin"),
            )
            .child(
                div()
                    .text_size(px(17.0))
                    .text_color(theme.fg_dim)
                    .child("Enter your server credentials to continue"),
            );

        if let AuthState::LoginFailed { message } = &state.auth_state {
            let error_text = message.clone();
            root = root.child(
                div()
                    .text_size(px(14.0))
                    .text_color(theme.error)
                    .child(error_text),
            );
        }

        let fields = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(Self::login_field(
                theme,
                "Server",
                "https://jellyfin.example.com",
                &state.login.server_url,
                state.login.focus == LoginFocus::ServerUrl,
                LoginFocus::ServerUrl,
                false,
                0,
            ))
            .child(Self::login_field(
                theme,
                "Username",
                "your username",
                &state.login.username,
                state.login.focus == LoginFocus::Username,
                LoginFocus::Username,
                false,
                1,
            ))
            .child(Self::login_field(
                theme,
                "Password",
                "your password",
                &state.login.password,
                state.login.focus == LoginFocus::Password,
                LoginFocus::Password,
                true,
                2,
            ));
        root = root.child(fields);

        let logging_in = state.auth_state == AuthState::LoggingIn;
        let ready = !state.login.server_url.trim().is_empty()
            && !state.login.username.trim().is_empty()
            && !state.login.password.is_empty();
        let active = ready && !logging_in;
        let connect_bg = if active { theme.ember } else { theme.bg3 };
        let connect_fg = if active { theme.bg_deep } else { theme.fg_dim };
        let controller = self.controller.clone();
        root = root.child(
            div()
                .id("login-connect")
                .w(px(FIELD_W))
                .px_6()
                .py_2()
                .rounded_md()
                .bg(connect_bg)
                .cursor_pointer()
                .text_color(connect_fg)
                .font_weight(FontWeight::MEDIUM)
                .on_click(move |_, _, cx| {
                    if let Some(mut s) = cx.try_mut_global::<AppState>() {
                        if s.auth_state == AuthState::LoggingIn {
                            return;
                        }
                        let server = s.login.server_url.trim().to_string();
                        let user = s.login.username.trim().to_string();
                        let pass = s.login.password.clone();
                        if server.is_empty() || user.is_empty() || pass.is_empty() {
                            return;
                        }
                        s.auth_state = AuthState::LoggingIn;
                        s.dirty.auth_changed = true;
                        controller.authenticate(server, user, pass);
                    }
                })
                .child(if logging_in {
                    "Connecting…"
                } else {
                    "Connect"
                }),
        );

        root
    }

    /// One labeled login input, rendered as a styled box rather than a native
    /// text field: the shell's keystroke observer routes typed characters to
    /// whichever field holds `focus_target` (tracked in `AppState.login`).
    /// Clicking the box focuses it; the focused box gets an accent border.
    /// `masked` renders the value as bullets (password) so it is never shown.
    #[allow(clippy::too_many_arguments)]
    fn login_field(
        theme: Theme,
        label: &'static str,
        placeholder: &'static str,
        value: &str,
        focused: bool,
        focus_target: LoginFocus,
        masked: bool,
        id: usize,
    ) -> impl IntoElement {
        let display = if masked {
            "•".repeat(value.chars().count())
        } else {
            value.to_string()
        };
        let border = if focused { theme.ember } else { theme.bg3 };
        let text_color = if display.is_empty() {
            theme.comment
        } else {
            theme.fg
        };
        // `.id()` makes this a `Stateful<Div>`, which is what carries the
        // `on_click` handler (clicking anywhere on the field focuses it).
        div()
            .id(("login-field", id))
            .flex()
            .flex_col()
            .gap_1()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                if let Some(mut s) = cx.try_mut_global::<AppState>() {
                    s.login.focus = focus_target;
                }
            })
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme.fg_dim)
                    .child(label),
            )
            .child(
                div()
                    .w(px(380.0))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(theme.bg1)
                    .border_1()
                    .border_color(border)
                    .text_color(text_color)
                    .child(if display.is_empty() {
                        placeholder.to_string()
                    } else {
                        display
                    }),
            )
    }

    // ── Player full view ──

    // ── Floating pill player bar ── (moved to crate::player_bar as its own entity)
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx
            .try_read_global::<Theme>()
            .expect("Theme global not registered");

        let state = self.app_state.read(cx);

        window.set_rem_size(px(19.2));
        let window_w: f32 = window.bounds().size.width.into();

        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .bg(theme.bg_deep)
            .text_color(theme.fg)
            .child(self.header.clone());

        // Main area: sidebar + content (Library mode only shows sidebar).
        let main = if state.view_mode == ViewMode::Player {
            // Player mode: now-playing panel + collapsible queue, no sidebar.
            let mut m = div().flex().flex_1().overflow_hidden();
            m = m.child(self.now_playing.clone());
            if state.queue_open {
                m = m.child(self.queue_panel.clone());
            }
            m
        } else {
            let mut m = div().flex().flex_1().overflow_hidden();
            if state.auth_state == crate::app::state::AuthState::LoggedIn && state.sidebar_open {
                m = m.child(self.sidebar.clone());
            }
            m.child(self.content(theme, state, window_w))
        };
        root = root.child(main);

        // Floating pill player bar (only when something is playing). The bar is
        // its own entity, so position/volume updates re-render just the bar.
        if state.current_track.is_some() && state.view_mode == ViewMode::Library {
            root = root.child(self.player_bar.clone());
        }

        // Modal keybinds dialog (header `?` button) on top of everything.
        if state.help_open {
            root = root.child(crate::help_dialog::view(theme));
        }

        // Scope every `img` below to the LRU-bounded cache instead of the
        // unbounded app-wide asset cache.
        image_cache(self.image_cache.clone()).child(root)
    }
}
#[cfg(test)]
mod grid_tests {
    use super::*;

    /// Available content width for a given window width (sidebar + padding).
    fn avail(window_w: f32) -> f32 {
        (window_w - SIDEBAR_WIDTH - 58.0).max(GRID_CARD_MIN_W)
    }

    #[test]
    fn six_across_at_desktop_widths() {
        // A 2560px window leaves 2262px of content: six 361px cards plus five
        // 19.2px gutters fill it exactly, and seven cards cannot fit.
        let a = avail(2560.0);
        assert_eq!(grid_cols(a, ALBUM_GRID_GAP), 6);
        let card_w = grid_tile_w(a, ALBUM_GRID_GAP);
        let six = GRID_COLS as f32 * card_w + (GRID_COLS as f32 - 1.0) * ALBUM_GRID_GAP;
        assert!(
            (six - a).abs() < 0.5,
            "six cards should fill the row: {six} vs {a}"
        );
        assert!(
            (GRID_COLS as f32 + 1.0) * card_w + GRID_COLS as f32 * ALBUM_GRID_GAP > a,
            "seven cards must not fit"
        );
    }

    #[test]
    fn exact_fill_is_not_truncated_by_float_error() {
        // The derived card width makes the six-card row land on the available
        // width to within a float epsilon; a division-based column count would
        // truncate 5.9999.. to 5 here. Below ~2242px the derived width hits the
        // 300px floor and six no longer fit by design, so those widths are
        // covered by the scaling test instead.
        for window_w in [2250.0, 2560.0, 3440.0, 3840.0] {
            let a = avail(window_w);
            assert_eq!(grid_cols(a, ALBUM_GRID_GAP), 6, "window {window_w}");
        }
    }

    #[test]
    fn columns_scale_down_with_window_width() {
        // Half a 2560px window must show three columns, not five tiny ones:
        // the count steps down as width shrinks and tiles stay above the floor.
        for (window_w, cols) in [(2560.0, 6), (1920.0, 5), (1600.0, 4), (1280.0, 3)] {
            let a = avail(window_w);
            assert_eq!(grid_cols(a, ALBUM_GRID_GAP), cols, "window {window_w}");
            assert_eq!(grid_cols(a, ARTIST_GRID_GAP), cols, "window {window_w}");
            assert!(grid_tile_w(a, ALBUM_GRID_GAP) >= GRID_CARD_MIN_W - 0.5);
        }
    }

    #[test]
    fn narrow_windows_shrink_columns_not_overflow() {
        // Below the width where six minimum-size cards fit, drop a column
        // rather than overflow the fixed-width row.
        for window_w in [800.0, 1280.0, 1600.0, 1920.0] {
            let a = avail(window_w);
            let cols = grid_cols(a, ALBUM_GRID_GAP);
            let card_w = grid_tile_w(a, ALBUM_GRID_GAP);
            assert!(cols >= 1);
            assert!(card_w >= GRID_CARD_MIN_W - 0.5);
            let row = cols as f32 * card_w + (cols as f32 - 1.0) * ALBUM_GRID_GAP;
            assert!(row <= a + 0.5, "window {window_w}: row {row} overflows {a}");
        }
    }

    #[test]
    fn artist_grid_uses_its_own_gap() {
        // Artists keep the wider gap_6 gutter; six circles must still fit a
        // 2560px window.
        let a = avail(2560.0);
        let card_w = grid_tile_w(a, ARTIST_GRID_GAP);
        let six = GRID_COLS as f32 * card_w + (GRID_COLS as f32 - 1.0) * ARTIST_GRID_GAP;
        assert!((six - a).abs() < 0.5);
    }
}

#[cfg(test)]
mod artists_virtualization_tests {
    use super::*;
    use crate::app::state::AuthState;
    use crate::theme::{Depth, Page};
    use gpui::{
        context::{AppContextEntity, AppContextGlobal},
        size, TestAppContext, VisualTestContext,
    };

    fn artist(i: u32) -> impulse_core::Artist {
        impulse_core::Artist {
            id: impulse_core::ItemId::new(format!("artist-{i}")),
            source: impulse_core::SourceId::jellyfin("test"),
            name: format!("Artist {i}"),
            album_count: Some(1),
            biography: None,
            image_url: Some(format!("https://art.test/{i}.jpg")),
        }
    }

    /// Regression test for the Artists-page artwork flashing / CPU spike: the grid
    /// must be virtualized so a page with hundreds of artists only requests
    /// artwork for the rows scrolled into view.
    ///
    /// Before virtualization a plain `flex_wrap` rendered every tile at once. At
    /// 320px art, 300 circles decode to ~120 MB, far over the image cache's 24 MiB
    /// budget, so the cache evicted and re-decoded still-visible covers every frame
    /// (flashing artwork, high CPU).
    ///
    /// This renders the Artists page with 300 artists and counts image-load
    /// attempts. A virtualized grid decodes only the ~3 visible rows (~20 loads);
    /// a non-virtualized one attempts all 300 (measured: 600). The bound sits
    /// between the two, so either regression direction fails the test.
    #[test]
    fn artists_grid_only_requests_visible_rows_artwork() {
        let mut cx = TestAppContext::single();
        let (app_state, image_cache, hi_image_cache, controller) = cx.update(|cx| {
            let theme = cx.new(|_| Theme::dark(Depth::Hard));
            cx.insert_global_by_type(theme);
            let state = AppState {
                auth_state: AuthState::LoggedIn,
                page: Page::Artists,
                artists: (0..300).map(artist).collect(),
                artists_total: 300,
                ..Default::default()
            };
            let app_state = cx.new(|_| state);
            cx.insert_global_by_type(app_state.clone());
            let disk = impulse_server::ImageCache::open(
                std::env::temp_dir().join("impulse-artists-virt-test"),
            );
            let image_cache = BoundedImageCache::entity(cx, disk);
            let hi_disk = impulse_server::ImageCache::open(
                std::env::temp_dir().join("impulse-artists-virt-test-hi"),
            );
            let hi_image_cache = BoundedImageCache::hires_entity(cx, hi_disk);
            let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
            (
                app_state,
                image_cache,
                hi_image_cache,
                Controller::new(cmd_tx),
            )
        });
        let cache_probe = image_cache.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            Shell::new(controller, app_state, image_cache, hi_image_cache, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);

        // This cache instance's own counter: a process-wide stat would be
        // shared with the other tests running in parallel.
        let before = cx.update(|cx| cache_probe.read(cx).load_calls());
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let loads = cx.update(|cx| cache_probe.read(cx).load_calls()) - before;

        // Sanity: the visible rows must actually request artwork — an empty or
        // broken grid would also stay under the ceiling.
        assert!(loads > 0, "no artist artwork was requested at all");
        // Virtualized: only the visible rows (~20 loads). Non-virtualized: all 300
        // artists (~600 loads). The ceiling is comfortably below either.
        assert!(
            loads < 60,
            "artists grid is not virtualized: {loads} image loads for 300 artists"
        );
    }
}

#[cfg(test)]
mod album_detail_tests {
    use super::*;
    use crate::app::state::AuthState;
    use crate::theme::{Depth, Page};
    use gpui::{
        context::{AppContextEntity, AppContextGlobal},
        size, TestAppContext, VisualTestContext,
    };

    fn album(image_url: Option<&str>) -> impulse_core::Album {
        impulse_core::Album {
            id: impulse_core::ItemId::new("album-1"),
            source: impulse_core::SourceId::jellyfin("test"),
            title: "Test Album".into(),
            artist: "Test Artist".into(),
            artist_id: None,
            artist_ids: Vec::new(),
            year: None,
            genre: None,
            track_count: None,
            duration: None,
            image_url: image_url.map(|u| u.to_string()),
        }
    }

    fn track(i: u32) -> impulse_core::Track {
        impulse_core::Track {
            id: impulse_core::ItemId::new(format!("tr-{i}")),
            source: impulse_core::SourceId::jellyfin("test"),
            title: format!("Track {i}"),
            track_number: None,
            disc_number: None,
            duration: std::time::Duration::from_secs(60),
            album: "Test Album".into(),
            album_id: None,
            artist: "Test Artist".into(),
            artist_id: None,
            year: None,
            genre: None,
            format: None,
            image_url: Some(format!("https://art.test/row-{i}.jpg")),
            normalization_gain: None,
            album_normalization_gain: None,
        }
    }

    fn setup(
        cx: &mut gpui::App,
        tracks: Vec<impulse_core::Track>,
        image_url: Option<&str>,
        disk: &str,
    ) -> (
        gpui::Entity<AppState>,
        gpui::Entity<BoundedImageCache>,
        gpui::Entity<BoundedImageCache>,
        Controller,
    ) {
        let theme = cx.new(|_| Theme::dark(Depth::Hard));
        cx.insert_global_by_type(theme);
        let album = album(image_url);
        let mut tracks_cache = std::collections::HashMap::new();
        tracks_cache.insert(album.id.0.clone(), tracks);
        let state = AppState {
            auth_state: AuthState::LoggedIn,
            page: Page::AlbumDetail,
            selected_album: Some(album.clone()),
            tracks_cache,
            ..Default::default()
        };
        let app_state = cx.new(|_| state);
        cx.insert_global_by_type(app_state.clone());
        let disk_cache = impulse_server::ImageCache::open(std::env::temp_dir().join(disk));
        let image_cache = BoundedImageCache::entity(cx, disk_cache);
        let hi_disk =
            impulse_server::ImageCache::open(std::env::temp_dir().join(format!("{disk}-hi")));
        let hi_image_cache = BoundedImageCache::hires_entity(cx, hi_disk);
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        (
            app_state,
            image_cache,
            hi_image_cache,
            Controller::new(cmd_tx),
        )
    }

    /// The album detail list must stay virtualized like the Tracks page: with
    /// hundreds of tracks only the rows scrolled into view are laid out, so an
    /// off-screen row must not exist in the element tree at all.
    #[test]
    fn album_detail_list_is_virtualized() {
        let mut cx = TestAppContext::single();
        let (app_state, image_cache, hi_image_cache, controller) = cx.update(|cx| {
            setup(
                cx,
                (0..300).map(track).collect(),
                Some("https://art.test/album.jpg"),
                "impulse-album-detail-virt-test",
            )
        });
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            Shell::new(controller, app_state, image_cache, hi_image_cache, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        assert!(
            vc.debug_bounds("queue-add-top-0").is_some(),
            "first album row not painted"
        );
        assert!(
            vc.debug_bounds("queue-add-top-299").is_none(),
            "album track list is not virtualized: off-screen row laid out"
        );
    }

    /// The album detail page must request exactly one image: the hero sleeve
    /// from the shared bounded cache (same path and quality as the Albums
    /// grid). Per-row album art is redundant inside a single album, so the
    /// rows carry none — even though every track here has an `image_url`.
    #[test]
    fn album_detail_loads_only_the_hero_artwork() {
        let mut cx = TestAppContext::single();
        let (app_state, image_cache, hi_image_cache, controller) = cx.update(|cx| {
            setup(
                cx,
                (0..300).map(track).collect(),
                Some("https://art.test/album.jpg"),
                "impulse-album-detail-hero-test",
            )
        });
        let cache_probe = image_cache.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            Shell::new(controller, app_state, image_cache, hi_image_cache, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);

        // This cache instance's own counter: the process-wide IMG_LOAD_CALLS
        // stat is shared with the other tests running in parallel, so only
        // this instance's count is meaningful here.
        let loads_before = cx.update(|cx| cache_probe.read(cx).load_calls());
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let loads = cx.update(|cx| cache_probe.read(cx).load_calls()) - loads_before;

        // gpui's Img queries the cache once in request_layout and once in
        // paint, so the healthy page lands at 2. Per-row album art (removed
        // as redundant) would add ~2 loads per visible row, and a
        // de-virtualized list all 300 — both blow past this ceiling.
        assert!(
            (1..=4).contains(&loads),
            "album detail must load only the hero sleeve, got {loads} cache loads"
        );
    }
}

#[cfg(test)]
mod queue_buttons_tests {
    use super::*;
    use crate::app::state::AuthState;
    use crate::theme::{Depth, Page};
    use gpui::{
        context::{AppContextEntity, AppContextGlobal},
        size, Modifiers, TestAppContext, VisualTestContext,
    };

    fn track(i: u32) -> impulse_core::Track {
        impulse_core::Track {
            id: impulse_core::ItemId::new(format!("tr-{i}")),
            source: impulse_core::SourceId::jellyfin("test"),
            title: format!("Track {i}"),
            track_number: None,
            disc_number: None,
            duration: std::time::Duration::from_secs(60),
            album: "Test Album".into(),
            album_id: None,
            artist: "Test Artist".into(),
            artist_id: None,
            year: None,
            genre: None,
            format: None,
            image_url: None,
            normalization_gain: None,
            album_normalization_gain: None,
        }
    }

    fn center(b: &gpui::Bounds<gpui::Pixels>) -> gpui::Point<gpui::Pixels> {
        gpui::Point::new(
            b.origin.x + b.size.width / 2.0,
            b.origin.y + b.size.height / 2.0,
        )
    }

    /// The row queue buttons must stack copies in the mirror (repeat clicks
    /// add the same track over and over) and the queue view must follow: the
    /// dirty flag is consumed within the same notification flush (the shell's
    /// observer clears it after every gated observer has read it), so the
    /// QueuePanel snapshot — not the flag itself — is what proves the wiring.
    /// The engine is not installed in tests, so its insert is a no-op here;
    /// ordering is unit-tested in impulse-player.
    #[test]
    fn row_queue_buttons_stack_copies_in_the_mirror() {
        let mut cx = TestAppContext::single();
        let (app_state, image_cache, hi_image_cache, controller) = cx.update(|cx| {
            let theme = cx.new(|_| Theme::dark(Depth::Hard));
            cx.insert_global_by_type(theme);
            let state = AppState {
                auth_state: AuthState::LoggedIn,
                page: Page::Tracks,
                library_tracks: (0..3).map(track).collect(),
                ..Default::default()
            };
            let app_state = cx.new(|_| state);
            cx.insert_global_by_type(app_state.clone());
            let disk =
                impulse_server::ImageCache::open(std::env::temp_dir().join("impulse-qbtn-test"));
            let image_cache = BoundedImageCache::entity(cx, disk);
            let hi_disk =
                impulse_server::ImageCache::open(std::env::temp_dir().join("impulse-qbtn-test-hi"));
            let hi_image_cache = BoundedImageCache::hires_entity(cx, hi_disk);
            let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
            (
                app_state,
                image_cache,
                hi_image_cache,
                Controller::new(cmd_tx),
            )
        });
        // Keep a probe handle: the entity is moved into the window closure, but
        // the assertions below read the mirror through the clone.
        let state_probe = app_state.clone();
        let window = cx.open_window(size(px(1280.0), px(720.0)), move |_, cx| {
            Shell::new(controller, app_state, image_cache, hi_image_cache, cx)
        });
        let mut vc = VisualTestContext::from_window(window.into(), &cx);
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let top0 = vc
            .debug_bounds("queue-add-top-0")
            .expect("top-of-queue button painted on row 0");
        let bottom0 = vc
            .debug_bounds("queue-add-bottom-0")
            .expect("bottom-of-queue button painted on row 0");

        // Two clicks on "top" stack two copies at the head (idle queue).
        vc.simulate_click(center(&top0), Modifiers::default());
        vc.simulate_click(center(&top0), Modifiers::default());
        // One click on "bottom" appends.
        vc.simulate_click(center(&bottom0), Modifiers::default());
        vc.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let ids = cx.update(|cx| {
            state_probe
                .read(cx)
                .play_queue
                .iter()
                .map(|t| t.id.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(ids.len(), 3, "copies stack, no dedupe");
        for (i, expected) in ["tr-0", "tr-0", "tr-0"].into_iter().enumerate() {
            assert_eq!(ids[i].as_str(), expected, "copy {i} in the wrong slot");
        }

        // The queue view must have followed: its snapshot is rebuilt by the
        // gated observer, which must see `queue_changed` before the shell's
        // observer consumes and clears the flags (observers fire in
        // registration order — the shell's is registered last on purpose).
        let snap_len = vc.update(|window, _cx| {
            window
                .root::<Shell>()
                .and_then(|shell| shell)
                .map(|shell| shell.read(_cx).queue_panel.read(_cx).snapshot_queue_len())
                .expect("root shell")
        });
        assert_eq!(snap_len, 3, "queue panel snapshot did not follow the queue");
    }
}
