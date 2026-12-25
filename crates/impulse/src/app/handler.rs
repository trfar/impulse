//! ResHandler — receives results from tokio thread and updates AppState.

use crate::app::events::Result;
use crate::app::state::{AppState, AuthState};
use crossbeam_channel::Receiver;
use impulse_core::Track;
use impulse_player::AudioReader;

/// Output of [`ResHandler::apply`]: the stream-ready payloads the caller must
/// hand to the player engine, plus hi-res artwork URLs to pre-fetch.
pub(crate) type ApplyOutput = (Vec<(Track, Box<dyn AudioReader>)>, Vec<String>);

/// Result handler — drains the results channel and mutates AppState.
/// Called every 16ms from the GPUI event loop.
pub struct ResHandler {
    result_rx: Receiver<Result>,
}

impl ResHandler {
    /// Create a new result handler with the given receiver.
    pub fn new(result_rx: Receiver<Result>) -> Self {
        Self { result_rx }
    }

    /// Drain the results channel into a Vec WITHOUT touching AppState.
    ///
    /// Returns empty when nothing is pending, so the caller can skip the
    /// (auto-notifying) mutable-global borrow entirely on idle ticks.
    pub fn poll(&mut self) -> Vec<Result> {
        let mut out = Vec::new();
        while let Ok(result) = self.result_rx.try_recv() {
            out.push(result);
        }
        out
    }

    /// Apply a batch of polled results to state. Returns the stream-ready
    /// payloads the caller must hand to the player engine, plus any hi-res
    /// artwork URLs the caller should pre-fetch (empty on idle ticks).
    pub fn apply(&mut self, results: Vec<Result>, state: &mut AppState) -> ApplyOutput {
        let mut ready = Vec::new();
        let mut prefetch = Vec::new();
        for result in results {
            self.handle_result(result, state, &mut ready, &mut prefetch);
        }
        (ready, prefetch)
    }

    /// Handle a single result.
    fn handle_result(
        &mut self,
        result: Result,
        state: &mut AppState,
        ready: &mut Vec<(Track, Box<dyn AudioReader>)>,
        prefetch: &mut Vec<String>,
    ) {
        match result {
            Result::AuthOk { client } => {
                state.auth_state = AuthState::LoggedIn;
                state.error_message = None;
                state.dirty.auth_changed = true;
                // Store the client for use by the opener.
                state.client = Some(client);
            }

            Result::AuthErr { error } => {
                state.auth_state = AuthState::LoginFailed {
                    message: error.clone(),
                };
                state.error_message = Some(error);
                state.dirty.auth_changed = true;
            }

            Result::AuthLost { error } => {
                // The saved token was rejected by the server (401/403): the
                // session is dead. The worker already cleared the credential
                // store and dropped its client; drop the UI's client and
                // session-scoped data here, then fall back to the login form.
                // Clearing the browse data guarantees a fresh load after a
                // re-auth (which may be a different account or server).
                state.auth_state = AuthState::LoginFailed {
                    message: error.clone(),
                };
                state.error_message = Some(error);
                state.client = None;
                state.libraries.clear();
                state.albums.clear();
                state.artists.clear();
                state.library_tracks.clear();
                state.tracks_cache.clear();
                state.selected_library = None;
                state.selected_album = None;
                state.selected_artist = None;
                state.artist_albums.clear();
                state.artist_albums_for = None;
                state.back_stack.clear();
                state.dirty.auth_changed = true;
                state.dirty.libraries_changed = true;
                state.dirty.albums_changed = true;
                state.dirty.artists_changed = true;
                state.dirty.tracks_changed = true;
                state.dirty.loading_changed = true;
            }

            Result::LibrariesLoaded { libraries } => {
                state.libraries = libraries;
                state.loading_libraries = false;
                state.dirty.libraries_changed = true;
                // Auto-select first library if none selected.
                if state.selected_library.is_none() && !state.libraries.is_empty() {
                    state.selected_library = Some(state.libraries[0].id.as_str().to_string());
                }
            }

            Result::AlbumsLoaded { albums, total } => {
                state.albums = albums;
                state.albums_total = total;
                state.albums_offset = state.albums.len() as u32;
                state.loading_albums = false;
                state.error_message = None;
                state.dirty.albums_changed = true;
            }

            Result::AlbumsAppended { albums } => {
                if albums.is_empty() {
                    // Past-the-end fetch: mark exhausted so has_more
                    // (and the auto-load trigger) stops firing.
                    state.albums_total = state.albums.len() as u32;
                }
                state.albums.extend(albums);
                state.albums_offset = state.albums.len() as u32;
                state.loading_albums = false;
                state.dirty.albums_changed = true;
            }

            Result::ArtistsLoaded { artists, total } => {
                state.artists = artists;
                state.artists_total = total;
                state.artists_offset = state.artists.len() as u32;
                state.loading_artists = false;
                state.error_message = None;
                state.dirty.artists_changed = true;
            }

            Result::ArtistsAppended { artists } => {
                if artists.is_empty() {
                    state.artists_total = state.artists.len() as u32;
                }
                state.artists.extend(artists);
                state.artists_offset = state.artists.len() as u32;
                state.loading_artists = false;
                state.dirty.artists_changed = true;
            }

            Result::AlbumTracksLoaded { album_id, tracks } => {
                state.tracks_cache.insert(album_id, tracks.clone());
                state.play_queue = tracks;
                state.loading_tracks = false;
                state.error_message = None;
                state.dirty.tracks_changed = true;
                state.dirty.queue_changed = true;
                // Queue refilled: pre-fetch the head's sleeves so the first
                // play starts with hi-res art already on disk.
                prefetch.extend(hi_res_prefetch_urls(state));
            }

            Result::ArtistAlbumsLoaded { artist_id, albums } => {
                // Drop stale responses for an artist we have since left.
                if state.selected_artist.as_ref().map(|a| a.id.as_str()) == Some(artist_id.as_str())
                {
                    state.artist_albums = albums;
                    state.artist_albums_for = Some(artist_id);
                    state.loading_artist_albums = false;
                    state.error_message = None;
                    state.dirty.albums_changed = true;
                    state.dirty.loading_changed = true;
                }
            }

            Result::TracksLoaded { tracks, total } => {
                state.library_tracks = tracks;
                state.library_tracks_total = total;
                state.library_tracks_offset = state.library_tracks.len() as u32;
                state.loading_library_tracks = false;
                state.error_message = None;
                state.dirty.tracks_changed = true;
            }

            Result::TracksAppended { tracks } => {
                if tracks.is_empty() {
                    state.library_tracks_total = state.library_tracks.len() as u32;
                }
                state.library_tracks.extend(tracks);
                state.library_tracks_offset = state.library_tracks.len() as u32;
                state.loading_library_tracks = false;
                state.dirty.tracks_changed = true;
            }

            Result::SearchHits { hits, generation } => {
                // Drop stale generations: the palette has moved on.
                if generation < state.search_generation {
                    return;
                }
                state.search_generation = generation;
                state.search_hits = hits;
                state.search_selected = 0;
                state.dirty.search_changed = true;
            }

            Result::OpenAlbum { album } => {
                state.search_open = false;
                state.open_album(album.clone());
                state.loading_tracks = true;
                state.pending_album_tracks = Some(album.id.as_str().to_string());
                state.dirty.search_changed = true;
                state.dirty.loading_changed = true;
            }

            Result::OpenArtist { artist } => {
                state.search_open = false;
                let artist_id = artist.id.as_str().to_string();
                state.open_artist(artist);
                state.pending_artist_albums = Some(artist_id);
                state.dirty.search_changed = true;
            }

            Result::PlaySearchTrack { track } => {
                state.search_open = false;
                state.play_queue = vec![track.clone()];
                state.pending_play_track = Some(track);
                state.dirty.search_changed = true;
                state.dirty.queue_changed = true;
            }

            Result::ScanProgress { done, total } => {
                state.scanning = true;
                state.scan_done = done;
                state.scan_total = total;
                state.dirty.loading_changed = true;
            }

            Result::ScanDone => {
                state.scanning = false;
                state.scan_done = 0;
                state.scan_total = 0;
                state.error_message = None;
                // Drop the browse data so the shell observer reloads
                // everything from the now-authoritative index.
                state.libraries.clear();
                state.albums.clear();
                state.artists.clear();
                state.library_tracks.clear();
                state.tracks_cache.clear();
                state.selected_library = None;
                state.artist_albums.clear();
                state.artist_albums_for = None;
                state.dirty.libraries_changed = true;
                state.dirty.albums_changed = true;
                state.dirty.artists_changed = true;
                state.dirty.tracks_changed = true;
                state.dirty.loading_changed = true;
            }

            Result::StreamReady { track, reader } => {
                state.buffering = false;
                state.error_message = None;
                ready.push((*track, reader));
            }

            Result::HiResArtReady { fetched } => {
                // Bump the epoch so the Now Playing view re-checks its disk
                // cache and swaps the big sleeve in — even while paused, when
                // no position ticks would repaint it.
                if fetched > 0 {
                    state.hi_res_epoch += 1;
                }
            }

            Result::Err { error } => {
                state.error_message = Some(error);
                state.buffering = false;
                // A failed browse fetch must not wedge the loading
                // guards: the click handler and the auto-load
                // trigger both refuse to fire while these are set.
                state.loading_albums = false;
                state.loading_artists = false;
                state.loading_library_tracks = false;
            }
        }
    }
}

/// How many upcoming queue tracks' sleeves to pre-fetch alongside the current one.
const HI_RES_LOOKAHEAD: usize = 5;

/// Hi-res album-art URLs for the current track and the next few in the queue,
/// deduplicated.
///
/// The player draws the sleeve at 440px (880px on 2x displays); the queue
/// carries 128px thumbnails, which upscale visibly soft. This rewrites those
/// URLs to their hi-res variant ([`impulse_server::hi_res_variant`]) so the
/// worker can pre-fetch them into the separate hi-res disk cache. Tracks from
/// the same album share a URL, so a typical queue yields one or two entries —
/// the pre-fetch stays incremental and cheap by construction. With no track
/// current yet (queue just loaded), it covers the head of the queue.
fn hi_res_prefetch_urls(state: &AppState) -> Vec<String> {
    let start = state
        .current_track
        .as_ref()
        .and_then(|cur| state.play_queue.iter().position(|t| t.id == cur.id))
        .unwrap_or(0);
    let mut seen = std::collections::HashSet::new();
    state
        .play_queue
        .iter()
        .skip(start)
        .take(HI_RES_LOOKAHEAD + 1)
        .filter_map(|t| t.image_url.as_deref())
        .filter_map(|url| impulse_server::hi_res_variant(url, impulse_server::HI_RES_MAX_SIDE))
        .filter(|u| seen.insert(u.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler() -> ResHandler {
        let (_tx, rx) = crossbeam_channel::unbounded();
        ResHandler::new(rx)
    }

    fn album(id: &str) -> impulse_core::Album {
        impulse_core::Album {
            id: impulse_core::ItemId::new(id),
            source: impulse_core::SourceId::jellyfin("test"),
            title: id.into(),
            artist: "Artist".into(),
            artist_id: None,
            artist_ids: Vec::new(),
            year: None,
            genre: None,
            track_count: None,
            duration: None,
            image_url: None,
        }
    }

    #[test]
    fn err_clears_browse_loading_flags() {
        let mut state = AppState {
            loading_albums: true,
            loading_artists: true,
            loading_library_tracks: true,
            ..Default::default()
        };
        handler().apply(
            vec![Result::Err {
                error: "server unavailable".into(),
            }],
            &mut state,
        );
        assert!(!state.loading_albums);
        assert!(!state.loading_artists);
        assert!(!state.loading_library_tracks);
    }

    #[test]
    fn empty_append_marks_exhausted() {
        let mut state = AppState {
            albums: vec![album("a1"), album("a2")],
            albums_total: 10,
            ..Default::default()
        };
        handler().apply(vec![Result::AlbumsAppended { albums: vec![] }], &mut state);
        assert_eq!(state.albums_total, 2, "empty page must end has_more");
        assert_eq!(state.albums.len(), 2);
    }

    #[test]
    fn non_empty_append_keeps_total() {
        let mut state = AppState {
            albums: vec![album("a1")],
            albums_total: 10,
            ..Default::default()
        };
        handler().apply(
            vec![Result::AlbumsAppended {
                albums: vec![album("a2")],
            }],
            &mut state,
        );
        assert_eq!(state.albums_total, 10);
        assert_eq!(state.albums.len(), 2);
        assert_eq!(state.albums_offset, 2);
    }
}
