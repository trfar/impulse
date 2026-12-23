//! Impulse SDK: the layer between the Jellyfin client / playback engine and
//! the GPUI app. Owns browse state (libraries, albums, artists, tracks),
//! the fuzzy search index, and the [`RemoteOpener`] implementation that
//! keeps credentials away from the player.

pub mod error;
pub mod opener;
pub mod search;
pub mod session;

pub use error::{Result, SdkError};
pub use opener::JellyfinOpener;
pub use search::{HitKind, SearchHit, SearchIndex};
pub use session::{BrowsePhase, BrowseSession};
