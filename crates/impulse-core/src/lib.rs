//! Impulse core domain types.
//!
//! Zero dependencies — a pure data model shared across every crate. No I/O,
//! no serialization, no iced. The server crate owns the wire format (serde)
//! and maps into these types; the player and UI consume them.

mod id;
mod library;
mod music;
mod search;

pub use id::{ItemId, Provider, SourceId};
pub use library::Library;
pub use music::{Album, Artist, AudioFormat, Playlist, Track};
pub use search::{HitKind, SearchHit};

use std::time::Duration;

/// Format a duration as `m:ss`, or `h:mm:ss` when an hour or more.
pub fn format_duration(d: Duration) -> String {
    let total = d.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}
