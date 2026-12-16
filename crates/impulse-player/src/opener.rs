//! Remote source resolution.
//!
//! The player resolves a track to playable audio via this trait and never sees
//! a credential (chilpa's RemoteOpener pattern). Implementations live in the
//! SDK/server layer and hold the tokens; the engine only ever sees an
//! [`AudioSource`]. Saved queues therefore carry no secrets.

use impulse_core::Track;
use thiserror::Error;

use crate::stream::AudioReader;

/// Audio handed to the playback engine.
///
/// [`AudioSource::Stream`] is the normal path for remote tracks: a
/// forward-only reader over a bounded network buffer, so only a small fixed
/// amount is resident no matter how long the track is. [`AudioSource::Bytes`]
/// remains for fully-buffered sources (the SDK opener, local files, tests).
pub enum AudioSource {
    Bytes(Vec<u8>),
    Stream(Box<dyn AudioReader>),
}

impl std::fmt::Debug for AudioSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioSource::Bytes(b) => f.debug_tuple("Bytes").field(&b.len()).finish(),
            AudioSource::Stream(_) => f.write_str("Stream"),
        }
    }
}

impl AudioSource {
    /// Borrow the buffered bytes, if this is a fully-buffered source.
    pub fn as_slice(&self) -> Option<&[u8]> {
        match self {
            AudioSource::Bytes(b) => Some(b),
            AudioSource::Stream(_) => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum OpenerError {
    #[error("locate failed: {0}")]
    Locate(String),
    #[error("not found: {0}")]
    NotFound(String),
}

/// Resolves a track to playable audio. The implementation holds credentials;
/// the engine never does.
pub trait RemoteOpener: Send + Sync {
    fn locate(&self, track: &Track) -> Result<AudioSource, OpenerError>;
}
