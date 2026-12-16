//! Search result types (pure data; the fuzzy matcher lives in impulse-sdk).

use crate::id::ItemId;

/// What kind of library item a search hit refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    Album,
    Artist,
    Track,
}

impl HitKind {
    pub fn label(&self) -> &'static str {
        match self {
            HitKind::Album => "Album",
            HitKind::Artist => "Artist",
            HitKind::Track => "Track",
        }
    }
}

/// One search result.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub kind: HitKind,
    pub id: ItemId,
    pub title: String,
    /// Secondary line: artist name for albums/tracks, album count for artists.
    pub subtitle: String,
    /// Nucleo score; higher is better.
    pub score: u16,
}
