//! Controller — sends commands from UI to tokio thread.

use crate::app::events::Command;
use impulse_core::Track;
use tokio::sync::mpsc::UnboundedSender;

/// Controller — UI-side handle for sending commands to the tokio thread.
/// Cloned into GPUI views; each clone can send commands.
#[derive(Debug, Clone)]
pub struct Controller {
    cmd_tx: UnboundedSender<Command>,
}

impl Controller {
    /// Create a new controller with the given command sender.
    pub fn new(cmd_tx: UnboundedSender<Command>) -> Self {
        Self { cmd_tx }
    }

    /// Send a command to the tokio thread.
    fn send(&self, cmd: Command) {
        // The channel is unbounded, so `send` is synchronous and never blocks —
        // safe to call from the synchronous UI thread and from gpui's async
        // drainer alike. It only errors once the worker's receiver is dropped,
        // i.e. we're shutting down, so the error is deliberately ignored.
        let _ = self.cmd_tx.send(cmd);
    }

    /// Authenticate with username/password.
    pub fn authenticate(&self, server_url: String, username: String, password: String) {
        self.send(Command::Authenticate {
            server_url,
            username,
            password,
        });
    }

    /// Resume a stored session with a previously issued token (no password).
    /// The worker validates lazily: the first real API call surfaces a dead
    /// token as `Result::AuthLost`.
    pub fn resume_auth(&self, server_url: String, token: String, user_id: Option<String>) {
        self.send(Command::ResumeAuth {
            server_url,
            token,
            user_id,
        });
    }

    /// Load libraries after auth.
    pub fn load_libraries(&self) {
        self.send(Command::LoadLibraries);
    }

    /// Load albums for a library.
    pub fn load_albums(&self, library_id: String, offset: u32, limit: u32) {
        self.send(Command::LoadAlbums {
            library_id,
            offset,
            limit,
        });
    }

    /// Load artists.
    pub fn load_artists(&self, offset: u32, limit: u32) {
        self.send(Command::LoadArtists { offset, limit });
    }

    /// Load the next page of albums (infinite scroll).
    pub fn load_more_albums(&self, library_id: String, offset: u32, limit: u32) {
        self.send(Command::LoadMoreAlbums {
            library_id,
            offset,
            limit,
        });
    }

    /// Load the next page of artists (infinite scroll).
    pub fn load_more_artists(&self, offset: u32, limit: u32) {
        self.send(Command::LoadMoreArtists { offset, limit });
    }

    /// Load tracks for an album.
    pub fn load_album_tracks(&self, album_id: String) {
        self.send(Command::LoadAlbumTracks { album_id });
    }

    /// Load an artist's albums (artist detail page).
    pub fn load_artist_albums(&self, artist_id: String) {
        self.send(Command::LoadArtistAlbums { artist_id });
    }

    /// Load all tracks in a library (Tracks page initial load).
    pub fn load_library_tracks(&self, library_id: String, offset: u32, limit: u32) {
        self.send(Command::LoadLibraryTracks {
            library_id,
            offset,
            limit,
        });
    }

    /// Load the next page of library tracks (infinite scroll).
    pub fn load_more_tracks(&self, library_id: String, offset: u32, limit: u32) {
        self.send(Command::LoadMoreTracks {
            library_id,
            offset,
            limit,
        });
    }

    /// Buffer and stream a track (worker handles warmup + feeder).
    pub fn stream_track(&self, track: Track, buffer_kb: u32) {
        self.send(Command::StreamTrack {
            track: Box::new(track),
            buffer_kb,
        });
    }

    /// Pre-fetch hi-res album art URLs into the separate hi-res disk cache.
    /// Fire-and-forget: the worker skips what is already on disk and reports
    /// back via `Result::HiResArtReady` when new bytes landed.
    pub fn prefetch_hi_res(&self, urls: Vec<String>) {
        self.send(Command::PrefetchHiRes { urls });
    }

    /// Search for tracks, albums, or artists (palette query + generation).
    pub fn search(&self, query: String, generation: u64) {
        self.send(Command::Search { query, generation });
    }

    /// Open a search hit by kind and id.
    pub fn open_search_hit(&self, kind: impulse_core::HitKind, id: String) {
        self.send(Command::OpenSearchHit { kind, id });
    }

    /// Scan the library in the background, refreshing the local index.
    /// `full` first clears the source's rows (reconciling deletions).
    pub fn scan(&self, full: bool) {
        self.send(Command::Scan { full });
    }
}
