//! AppState — shared UI state observed by GPUI views.

use crate::app::events::PlaybackState;
use crate::theme::{Depth, Page};
use impulse_core::{Album, Artist, Library, SearchHit, Track};
use impulse_player::Repeat;
use impulse_server::JellyfinClient;
use std::collections::HashMap;
use std::sync::Arc;

/// Application state — lives on the GPUI main thread, observed by views.
/// Mutated only via `ResHandler` after draining the results channel.
#[derive(Clone)]
pub struct AppState {
    /// Dirty flags to track what changed and avoid unnecessary re-renders.
    pub dirty: DirtyFlags,

    /// Current navigation page.
    pub page: Page,

    /// Authentication state.
    pub auth_state: AuthState,

    /// Jellyfin client (None until authenticated).
    pub client: Option<Arc<JellyfinClient>>,

    /// Libraries available.
    pub libraries: Vec<Library>,

    /// Currently selected library.
    pub selected_library: Option<String>,

    /// Albums in the current library.
    pub albums: Vec<Album>,
    pub albums_total: u32,
    pub albums_offset: u32,

    /// Artists.
    pub artists: Vec<Artist>,
    pub artists_total: u32,
    pub artists_offset: u32,

    /// Library tracks (Tracks page).
    pub library_tracks: Vec<Track>,
    pub library_tracks_total: u32,
    pub library_tracks_offset: u32,

    /// Tracks cache (album_id → tracks).
    pub tracks_cache: HashMap<String, Vec<Track>>,

    /// Currently selected album (for AlbumDetail page).
    pub selected_album: Option<Album>,

    /// Currently selected artist (for ArtistDetail page).
    pub selected_artist: Option<Artist>,

    /// Search palette (keybind `s`): open state, current hits, and the
    /// generation of the latest query so stale worker results are dropped.
    pub search_open: bool,
    pub search_hits: Vec<SearchHit>,
    pub search_selected: usize,
    pub search_generation: u64,
    /// Album tracks to load once (set by `Result::OpenAlbum`, consumed by
    /// the shell observer).
    pub pending_album_tracks: Option<String>,
    /// Track to play once (set by `Result::PlaySearchTrack`, consumed by
    /// the shell observer).
    pub pending_play_track: Option<Track>,

    /// Current play queue (for next/previous navigation).
    pub play_queue: Vec<Track>,

    /// Stream buffer high-water mark in KB (Settings page).
    pub stream_buffer_kb: u32,

    /// True while audio for the next track is buffering.
    pub buffering: bool,

    /// Selected theme depth (Settings page).
    pub theme_depth: Depth,

    /// Currently playing track.
    pub current_track: Option<Track>,
    pub playback_state: PlaybackState,
    pub position: std::time::Duration,
    pub volume: f32,

    /// View mode: Library browsing or Player full view.
    pub view_mode: ViewMode,

    /// Whether the keybinds help dialog is open (header `?` button).
    pub help_open: bool,

    /// Shuffle toggle for the queue (Now Playing controls).
    pub shuffle: bool,

    /// Queue repeat mode (Now Playing controls).
    pub repeat: Repeat,

    /// Whether the queue panel is visible in player mode.
    pub queue_open: bool,

    /// Monotonic counter bumped when hi-res album art lands on disk (worker's
    /// `HiResArtReady`). The Now Playing view includes it in its snapshot, so
    /// a bump forces one re-render that re-checks the disk cache and swaps the
    /// big sleeve in — even while paused, when no position ticks repaint.
    pub hi_res_epoch: u64,

    /// Whether the sidebar is visible (header panel toggle).
    pub sidebar_open: bool,

    /// Loading flags for UI spinners.
    pub loading_libraries: bool,
    pub loading_albums: bool,
    pub loading_artists: bool,
    pub loading_tracks: bool,
    pub loading_library_tracks: bool,

    /// A background library scan is running (header indicator).
    pub scanning: bool,
    pub scan_done: u32,
    pub scan_total: u32,

    /// Error message to display (if any).
    pub error_message: Option<String>,

    /// Login form input (server URL / username / password + focus). Lives in
    /// AppState so boot (keyring pre-fill), the result handler, and the
    /// shell's keystroke router all share one source of truth; edits notify
    /// via `try_mut_global` exactly like `search_query` does.
    pub login: LoginFields,
}

/// Top-level view mode toggle (Library vs Player full view).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ViewMode {
    #[default]
    Library,
    Player,
}

/// Dirty flags to track what changed in AppState.
/// Used to avoid unnecessary re-renders when only invisible data changes.
#[derive(Clone, Copy, Default)]
pub struct DirtyFlags {
    /// Authentication state changed.
    pub auth_changed: bool,
    /// Libraries list changed.
    pub libraries_changed: bool,
    /// Albums list changed.
    pub albums_changed: bool,
    /// Artists list changed.
    pub artists_changed: bool,
    /// Library tracks changed.
    pub tracks_changed: bool,
    /// Search palette state changed (open/close, hits, selection).
    pub search_changed: bool,
    /// Playback state changed (play/pause/stop).
    pub playback_changed: bool,
    /// Current track changed.
    pub track_changed: bool,
    /// Position changed (for progress bar).
    pub position_changed: bool,
    /// Volume changed.
    pub volume_changed: bool,
    /// View mode changed (Library/Player).
    pub view_mode_changed: bool,
    /// Play queue contents or order changed (queue panel list).
    pub queue_changed: bool,
    /// Playback control toggles (shuffle/repeat) changed.
    pub controls_changed: bool,
    /// Page changed (navigation).
    pub page_changed: bool,
    /// Sidebar visibility changed.
    pub sidebar_changed: bool,
    /// Loading flags changed.
    pub loading_changed: bool,
    /// Error message changed.
    pub error_changed: bool,
}

/// Authentication state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthState {
    /// Not authenticated — show login form.
    LoggedOut,
    /// Attempting to authenticate.
    LoggingIn,
    /// Authenticated — show library.
    LoggedIn,
    /// Authentication failed — show error + login form.
    LoginFailed { message: String },
}

/// Which login-form field currently has focus (click / Tab routing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoginFocus {
    #[default]
    ServerUrl,
    Username,
    Password,
}

impl LoginFocus {
    /// Next field in Tab order (wraps).
    pub fn next(self) -> Self {
        match self {
            Self::ServerUrl => Self::Username,
            Self::Username => Self::Password,
            Self::Password => Self::ServerUrl,
        }
    }

    /// Previous field in Tab order (wraps).
    pub fn prev(self) -> Self {
        match self {
            Self::ServerUrl => Self::Password,
            Self::Username => Self::ServerUrl,
            Self::Password => Self::Username,
        }
    }
}

/// Login form input: the three credential fields plus focus. The password is
/// never stored or logged — it is only ever handed to `Command::Authenticate`
/// and dropped.
#[derive(Debug, Clone, Default)]
pub struct LoginFields {
    pub server_url: String,
    pub username: String,
    pub password: String,
    pub focus: LoginFocus,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            dirty: DirtyFlags::default(),
            page: Page::Home,
            auth_state: AuthState::LoggedOut,
            client: None,
            libraries: Vec::new(),
            selected_library: None,
            albums: Vec::new(),
            albums_total: 0,
            albums_offset: 0,
            artists: Vec::new(),
            artists_total: 0,
            artists_offset: 0,
            library_tracks: Vec::new(),
            library_tracks_total: 0,
            library_tracks_offset: 0,
            tracks_cache: HashMap::new(),
            selected_album: None,
            selected_artist: None,
            search_open: false,
            search_hits: Vec::new(),
            search_selected: 0,
            search_generation: 0,
            pending_album_tracks: None,
            pending_play_track: None,
            play_queue: Vec::new(),
            stream_buffer_kb: 1048,
            buffering: false,
            theme_depth: Depth::Hard,
            current_track: None,
            playback_state: PlaybackState::Stopped,
            position: std::time::Duration::ZERO,
            volume: 0.8,
            view_mode: ViewMode::Library,
            help_open: false,
            shuffle: false,
            repeat: Repeat::default(),
            queue_open: true,
            hi_res_epoch: 0,
            sidebar_open: true,
            loading_libraries: false,
            loading_albums: false,
            loading_artists: false,
            loading_tracks: false,
            loading_library_tracks: false,
            scanning: false,
            scan_done: 0,
            scan_total: 0,
            error_message: None,
            login: LoginFields::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tab order must cycle forward through the three login fields and wrap,
    /// and Shift+Tab must cycle backward — the keystroke router depends on
    /// this exact ordering.
    #[test]
    fn login_focus_cycles_forward_and_back() {
        assert_eq!(LoginFocus::ServerUrl.next(), LoginFocus::Username);
        assert_eq!(LoginFocus::Username.next(), LoginFocus::Password);
        assert_eq!(LoginFocus::Password.next(), LoginFocus::ServerUrl);

        assert_eq!(LoginFocus::ServerUrl.prev(), LoginFocus::Password);
        assert_eq!(LoginFocus::Username.prev(), LoginFocus::ServerUrl);
        assert_eq!(LoginFocus::Password.prev(), LoginFocus::Username);

        // Three steps in either direction return to the start.
        let mut f = LoginFocus::default();
        for _ in 0..3 {
            f = f.next();
        }
        assert_eq!(f, LoginFocus::default());
    }

    /// A fresh `AppState` starts on the login form with focus on the server
    /// field and no credentials pre-filled.
    #[test]
    fn app_state_starts_logged_out() {
        let state = AppState::default();
        assert!(matches!(
            state.auth_state,
            AuthState::LoggedOut | AuthState::LoginFailed { .. }
        ));
        assert_eq!(state.login.focus, LoginFocus::ServerUrl);
        assert!(state.login.server_url.is_empty());
        assert!(state.login.username.is_empty());
        assert!(state.login.password.is_empty());
    }
}
