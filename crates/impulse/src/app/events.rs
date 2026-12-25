//! Event types for UI ↔ tokio thread communication.

use impulse_core::{Album, Artist, Library, Track};
use impulse_player::AudioReader;

/// Commands sent from UI to tokio thread.
#[derive(Debug, Clone)]
pub enum Command {
    /// Authenticate with username/password.
    Authenticate {
        server_url: String,
        username: String,
        password: String,
    },
    /// Resume a stored session with a previously issued token (no password).
    /// The worker rebuilds the client around the token — no network I/O — and
    /// replies [`Result::AuthOk`]; the first real API call validates the token
    /// lazily, and a rejection comes back as [`Result::AuthLost`].
    ResumeAuth {
        server_url: String,
        token: String,
        user_id: Option<String>,
    },
    /// Load libraries after auth.
    LoadLibraries,
    /// Load albums for a library.
    LoadAlbums {
        library_id: String,
        offset: u32,
        limit: u32,
    },
    /// Load the next page of albums for a library (infinite scroll).
    LoadMoreAlbums {
        library_id: String,
        offset: u32,
        limit: u32,
    },
    /// Load artists.
    LoadArtists { offset: u32, limit: u32 },
    /// Load the next page of artists (infinite scroll).
    LoadMoreArtists { offset: u32, limit: u32 },
    /// Load tracks for an album.
    LoadAlbumTracks { album_id: String },
    /// Load an artist's albums (by `albumArtistIds`, server-side).
    LoadArtistAlbums { artist_id: String },
    /// Load all tracks in a library (Tracks page).
    LoadLibraryTracks {
        library_id: String,
        offset: u32,
        limit: u32,
    },
    /// Load the next page of library tracks (infinite scroll).
    LoadMoreTracks {
        library_id: String,
        offset: u32,
        limit: u32,
    },
    /// Buffer and start streaming a track. The worker opens the Jellyfin
    /// stream, warms the buffer, then spawns a feeder task with backpressure;
    /// readiness arrives as [`Result::StreamReady`]. The track is boxed so the
    /// command enum stays small on the channel.
    StreamTrack { track: Box<Track>, buffer_kb: u32 },
    /// Search for tracks, albums, or artists. `generation` identifies the
    /// keystroke batch; stale results are dropped by the handler.
    Search { query: String, generation: u64 },
    /// Open a search hit by id, resolved from the local index.
    OpenSearchHit {
        kind: impulse_core::HitKind,
        id: String,
    },
    /// Scan the library in the background and refresh the local index. `full`
    /// clears the source's rows first (reconciling server-side deletions).
    Scan { full: bool },
    /// Pre-fetch hi-res album art for the given URLs into the separate
    /// hi-res disk cache (`images-hi`). Sent when the current track or the
    /// queue changes: the player draws album art at 440px (880px on 2x
    /// displays), far beyond the 128px queue thumbnails. The worker skips
    /// URLs already on disk, dedupes in-flight ones, and downloads the rest
    /// chunked — incremental by construction, never blocking the UI.
    PrefetchHiRes { urls: Vec<String> },
}

/// Results sent from tokio thread to UI.
pub enum Result {
    /// Authentication succeeded.
    AuthOk {
        /// The authenticated client, ready for use by the opener.
        client: std::sync::Arc<impulse_server::JellyfinClient>,
    },
    /// Authentication failed.
    AuthErr { error: String },
    /// The session's token was rejected by the server (401/403) on an
    /// authenticated call: the stored session is dead. The UI must drop the
    /// client, clear the credential store (the worker already did), and fall
    /// back to the login form.
    AuthLost { error: String },
    /// Libraries loaded.
    LibrariesLoaded { libraries: Vec<Library> },
    /// Albums loaded.
    AlbumsLoaded { albums: Vec<Album>, total: u32 },
    /// More albums appended after a paginated fetch (infinite scroll).
    AlbumsAppended { albums: Vec<Album> },
    /// Artists loaded.
    ArtistsLoaded { artists: Vec<Artist>, total: u32 },
    /// More artists appended after a paginated fetch (infinite scroll).
    ArtistsAppended { artists: Vec<Artist> },
    /// Album tracks loaded.
    AlbumTracksLoaded {
        album_id: String,
        tracks: Vec<Track>,
    },
    /// An artist's albums loaded (see [`Command::LoadArtistAlbums`]).
    ArtistAlbumsLoaded {
        artist_id: String,
        albums: Vec<Album>,
    },
    /// Library tracks loaded (Tracks page initial load).
    TracksLoaded { tracks: Vec<Track>, total: u32 },
    /// More library tracks appended after a paginated fetch (infinite scroll).
    TracksAppended { tracks: Vec<Track> },
    /// Search hits for a generation (see [`Command::Search`]).
    SearchHits {
        hits: Vec<impulse_core::SearchHit>,
        generation: u64,
    },
    /// A search hit resolved to an album; open its detail page.
    OpenAlbum { album: Album },
    /// A search hit resolved to an artist; open its detail page.
    OpenArtist { artist: Artist },
    /// A search hit resolved to a track; play it.
    PlaySearchTrack { track: Track },
    /// Background scan progress: `done` items ingested out of `total` estimated
    /// (`total` is 0 while the walk has not reached a counted page).
    ScanProgress { done: u32, total: u32 },
    /// A background scan completed; its source is now index-authoritative.
    ScanDone,
    /// Audio for a track is buffered and ready: hand the reader to the
    /// engine via `PlayerEngine::play_source`. The track is boxed so the
    /// result enum stays small on the channel.
    StreamReady {
        track: Box<Track>,
        reader: Box<dyn AudioReader>,
    },
    /// Generic error.
    Err { error: String },
    /// Hi-res artwork pre-fetch finished; `fetched` is the number of images
    /// newly stored. Bumping the UI's `hi_res_epoch` on this lets the player
    /// re-check its disk cache so the big sleeve swaps in as soon as the
    /// bytes land — even while playback is paused (no position ticks to
    /// repaint at 4 Hz).
    HiResArtReady { fetched: u32 },
}

/// Playback state (mirrors impulse-player::PlaybackState).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

impl From<impulse_player::PlaybackState> for PlaybackState {
    fn from(state: impulse_player::PlaybackState) -> Self {
        match state {
            impulse_player::PlaybackState::Stopped => Self::Stopped,
            impulse_player::PlaybackState::Playing => Self::Playing,
            impulse_player::PlaybackState::Paused => Self::Paused,
        }
    }
}
