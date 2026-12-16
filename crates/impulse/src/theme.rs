//! Cendre palette + GPUI theme for the impulse GPUI shell.
//!
//! Ported from `crates/impulse-ui/src/tokens.rs` (iced) to `gpui::Rgba`. The engine
//! stays frozen; this module is purely presentational. Color values are the cendre
//! palette: a warm, dark-first scheme with an ember accent.

use gpui::{rgb, Rgba};

/// Navigation pages shown in the shell sidebar.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Page {
    #[default]
    Home,
    Tracks,
    Albums,
    Artists,
    Search,
    Settings,
    /// Album detail view — shows tracks for the selected album.
    AlbumDetail,
    /// Artist detail view — shows albums for the selected artist.
    ArtistDetail,
}

/// Background depth variant for the dark theme.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Depth {
    #[default]
    Hard,
    Medium,
    Soft,
}

/// A resolved color palette for the current theme — cendre-inspired. The
/// palette is intentionally complete: a few tokens (deeper surfaces, brass,
/// sap/frost, status colors) are reserved for surfaces not built yet, so new
/// components can be styled without re-deriving the scale.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct Theme {
    // Surfaces, darkest to lightest.
    pub bg_deep: Rgba,
    pub bg0: Rgba,
    pub bg1: Rgba,
    pub bg2: Rgba,
    pub bg3: Rgba,
    pub bg4: Rgba,
    pub bg5: Rgba,
    // Text.
    pub fg: Rgba,
    pub fg_dim: Rgba,
    pub comment: Rgba,
    pub gutter: Rgba,
    // Pigments (accents).
    pub brass: Rgba,
    pub ember: Rgba,
    pub sap: Rgba,
    pub cinder: Rgba,
    pub frost: Rgba,
    // Semantic.
    pub error: Rgba,
    pub warn: Rgba,
    pub ok: Rgba,
    pub hint: Rgba,
    pub info: Rgba,
}

impl Theme {
    /// Dark theme with a background depth. Ink and pigments are shared across depths.
    #[must_use]
    pub fn dark(depth: Depth) -> Self {
        let (bg_deep, bg0, bg1, bg2, bg3, bg4, bg5) = match depth {
            Depth::Hard => (
                0x000000, 0x000000, 0x121212, 0x1a1a1a, 0x242424, 0x2e2e2e, 0x3a3a3a,
            ),
            Depth::Medium => (
                0x0a0a0a, 0x0a0a0a, 0x151515, 0x1d1d1d, 0x272727, 0x313131, 0x3d3d3d,
            ),
            Depth::Soft => (
                0x111111, 0x111111, 0x1c1c1c, 0x242424, 0x2e2e2e, 0x383838, 0x444444,
            ),
        };
        Self {
            bg_deep: rgb(bg_deep),
            bg0: rgb(bg0),
            bg1: rgb(bg1),
            bg2: rgb(bg2),
            bg3: rgb(bg3),
            bg4: rgb(bg4),
            bg5: rgb(bg5),
            fg: rgb(0xffffff),
            fg_dim: rgb(0xb3b3b3),
            comment: rgb(0x6e6e6e),
            gutter: rgb(0x3d3d3d),
            brass: rgb(0xe0e0e0),
            ember: rgb(0xffffff),
            sap: rgb(0x99af6b),
            cinder: rgb(0xd1766e),
            frost: rgb(0x4e89a2),
            error: rgb(0xd25780),
            warn: rgb(0xf4a21c),
            ok: rgb(0x43b16a),
            hint: rgb(0x20c9cb),
            info: rgb(0x58bdff),
        }
    }
}
