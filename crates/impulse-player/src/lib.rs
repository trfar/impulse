//! Impulse playback engine.
//!
//! rodio + symphonia playback with chilpa's safety patterns: a
//! Launch/Generation race guard, typed [`Outcome`], and [`RemoteOpener`]
//! indirection so credentials never reach the player.

pub mod backend;
pub mod engine;
pub mod launch;
pub mod native;
pub mod opener;
pub mod outcome;
pub mod queue;
pub mod stream;

pub use backend::{AudioBackend, RodioBackend};
pub use engine::{PlaybackState, PlayerEngine, TickEvent};
pub use launch::{LaunchId, LaunchTracker};
pub use native::NativeBackend;
pub use opener::{AudioSource, OpenerError, RemoteOpener};
pub use outcome::Outcome;
pub use queue::{QueueManager, Repeat};
pub use stream::{AudioReader, ChunkReader, StreamBuffer};
