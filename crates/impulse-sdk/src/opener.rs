//! Jellyfin-backed [`RemoteOpener`].
//!
//! The opener is the *only* place credentials meet playback: it holds the
//! authenticated client, resolves a track to its stream URL, downloads the
//! bytes, and hands them to the engine as an [`AudioSource`]. The engine
//! never sees a token (chilpa's RemoteOpener invariant).
//!
//! `locate` is synchronous by trait design. It blocks the calling thread on
//! the captured [`tokio::runtime::Handle`], so it must be called from a
//! thread that is *not* a tokio worker (the GPUI main thread qualifies).
//! Prefer the app-level flow: fetch asynchronously via [`JellyfinOpener::fetch`]
//! and hand the bytes to `PlayerEngine::play_source`.

use std::sync::Arc;

use impulse_core::Track;
use impulse_player::{AudioSource, OpenerError, RemoteOpener};
use impulse_server::JellyfinClient;
use tokio::runtime::Handle;

pub struct JellyfinOpener {
    client: Arc<JellyfinClient>,
    handle: Handle,
}

impl JellyfinOpener {
    /// Build an opener from an authenticated client and the ambient tokio
    /// runtime handle (call from async context at startup, or pass the app's
    /// runtime handle explicitly).
    pub fn new(client: Arc<JellyfinClient>, handle: Handle) -> Self {
        Self { client, handle }
    }

    /// Stream URL for a track (includes the `ApiKey` query param).
    pub fn stream_url(&self, track: &Track) -> String {
        self.client.stream_url(track.id.as_str())
    }

    /// Asynchronously download a track's audio. The app layer calls this from
    /// a command/task, then feeds the result to `PlayerEngine::play_source`.
    pub async fn fetch(&self, track: &Track) -> Result<AudioSource, OpenerError> {
        let url = self.client.stream_url(track.id.as_str());
        let bytes = self
            .client
            .fetch_url(&url)
            .await
            .map_err(|e| OpenerError::Locate(format!("{url}: {e}")))?;
        if bytes.is_empty() {
            return Err(OpenerError::NotFound(format!(
                "empty stream for track {}",
                track.id
            )));
        }
        Ok(AudioSource::Bytes(bytes))
    }
}

impl RemoteOpener for JellyfinOpener {
    fn locate(&self, track: &Track) -> Result<AudioSource, OpenerError> {
        self.handle.block_on(self.fetch(track))
    }
}
