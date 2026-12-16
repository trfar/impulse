# Impulse - Jellyfin Music Player

## Project Overview

**Impulse** is a native, **music-only** media player for Jellyfin servers. Spotify/Apple Music aesthetics meets vim efficiency, built on iced.

**Target user:** A student doing work or gaming who wants a sleek, low-friction music companion. They have a Jellyfin server with a music library (mostly FLAC/lossless) and want something better than a browser tab. Not a media center — a focused music player.

### Core Goals
- **Music only**: No video, no movies, no TV. Every pixel is for albums, artists, tracks, playlists
- **Jellyfin-native**: Full integration with Jellyfin 12.x server API for library browsing, streaming, and playback
- **High-quality audio**: FLAC/ALAC/WAV/MP3/OGG/Opus support via symphonia (same decoder chilpa uses)
- **Sleek UI**: Cendre-inspired design (fire-derived palette, OKLCH-computed), dark + light modes
- **Vim-inspired navigation**: Modal interactions and fuzzy search for power users
- **Responsive layout**: Adapts to window sizes (tiling WM friendly)
- **Low resource usage**: Native renderer, runs alongside work/gaming without stealing focus or RAM

### Target Users
- Jellyfin users who want a dedicated music client
- Students/professionals who game or work and want background music
- Developers/designers who use tiling WMs (Hyprland, Sway, NixOS)
- Vim users who want efficient keyboard-driven navigation

## Architecture Decisions

### Renderer Choice
- **iced** (Rust, immediate mode, proven by jellypilot for Jellyfin clients)
- Custom widgets via `Widget` trait for complex layouts
- Virtualized artwork grids for large libraries

### Audio Backend
- **rodio + symphonia** for v1
- Symphonia handles FLAC, ALAC, WAV, MP3, OGG, Opus, DSD
- Output layer designed with chilpa's `OutputBackend` trait pattern for future bit-perfect/exclusive mode
- Gapless playback within albums

### State Management
- **Pattern**: Elm architecture (Message/Update/View) - native to iced
- **Data flow**: Unidirectional, predictable state updates
- **Layering**: `impulse` (gpui app) → `impulse-sdk`/`impulse-index` (logic) → `impulse-server`/`impulse-player` (I/O) → `impulse-core` (types)

### Jellyfin Integration
- **API**: Jellyfin 12.x REST API (hand-rolled client, `Net` trait pattern)
- **Auth**: Password-only for MVP (`MediaBrowser` scheme, no legacy headers)
- **Library**: Albums, artists, tracks, playlists (music only)
- **Streaming**: Direct stream or transcode fallback, `?ApiKey=` for URLs that can't set headers
- **Target**: Jellyfin 12.0+ only, no legacy routes or endpoints

## UI/UX Principles

### Visual Design
- **Cendre-inspired palette**: Fire-derived, OKLCH-computed, measured contrast ratios
- **Dark mode (default)**: Three ground depths (hard `#171311`, medium `#1d1917`, soft `#231f1d`)
- **Light mode**: Invert ground, keep pigment identity
- **Accent**: `ember` (43.8° hue, blackbody 1300K, warm)
- **Album art prominence**: Large, high-quality artwork display with subtle blur
- **Minimal chrome**: Whitespace and hairlines separate sections, no heavy borders
- **Smooth animations**: 60fps transitions, micro-interactions

### Interaction Model
- **Vim motions**: `hjkl` navigation, `gg/G` for top/bottom
- **Fuzzy search**: Trigger with `/` or `f`, search across artists/albums/tracks
- **Context actions**: `a` for album, `r` for artist, `p` for playlist
- **Keyboard shortcuts**: Customizable keybindings
- **Command palette**: `:` for commands like `play <album>`, `queue <artist>`

### Responsive Layout
- **Compact mode** (<500px): Single column, bottom player bar, sidebar collapses to icon rail
- **Medium mode** (500–1000px): Sidebar + content, player bar at bottom
- **Expanded mode** (1000–1400px): Sidebar + content + now-playing panel on right
- **Full mode** (>1400px): Full layout with larger artwork, lyrics panel optional

## Project Structure

```
impulse/
├── crates/
│   ├── impulse-core/       # Types: Track, Album, Artist, Playlist, SourceId
│   ├── impulse-server/     # Jellyfin 12.x client (hand-rolled, Net trait)
│   ├── impulse-player/     # Playback engine (rodio + symphonia)
│   ├── impulse-sdk/        # Business logic (BrowseSession, SearchIndex)
│   ├── impulse-index/      # Local SQLite library index + offline routing
│   └── impulse/            # gpui application (binary)
├── assets/                 # Fonts, icons, default theme
├── Cargo.toml              # workspace
├── AGENTS.md
└── PLAN.md
```

## Development Guidelines

### Code Style
- **Rust edition**: 2021+
- **Formatting**: `cargo fmt` with default settings
- **Linting**: `cargo clippy` with warnings as errors
- **Documentation**: Doc comments on public APIs

### Testing Strategy
- **v1 tests only permanent invariants** — logic that silently breaking causes hard-to-debug corruption and never changes across versions:
  1. Launch/Generation staleness (superseded play events never mutate state)
  2. Typed Outcome (`Failed` ≠ `Finished` ≠ `Stopped`)
  3. Queue semantics (ordering, next/prev, wrap, remove)
  4. Auth request shape (`MediaBrowser` header format, Jellyfin 12.x contract)
  5. Request building via `Net` trait (deterministic, canned replies, no network)
- **NOT tested in v1:** view rendering, themes, individual endpoints, keyboard interaction, responsive breakpoints — manual-check items
- **Integration tests:** Jellyfin API mocking via `Net` trait (canned responses)
- **Manual testing:** UI interactions and visual polish on Hyprland/Wayland

### Git Workflow
- **Main branch**: `main` (stable)
- **Feature branches**: `feature/<name>`
- **Commits**: Conventional commits (`feat:`, `fix:`, `refactor:`, etc.)

## Inspiration Sources

### chilpa (https://github.com/vicrodh/chilpa)
- Engine patterns: Command/Event facade, Launch/Generation, RemoteOpener, Net trait, typed Outcome
- Audio: OutputBackend trait, format negotiation, fidelity levels
- **License**: MIT

### jellypilot (https://github.com/jellypilot/jellypilot)
- UI patterns: Elm architecture, layered crates, design tokens, quiet whitespace UI
- Virtualized artwork grids, theme cross-fades, artwork pipeline
- **Renderer**: iced (proven for Jellyfin clients)

### cendre (https://github.com/Aejkatappaja/cendre)
- **Design**: Fire-derived palette, OKLCH-computed, three ground depths
- **Philosophy**: Hue from source, separation via lightness, measured contrast
- **License**: MIT

## Milestones

### M1: Foundation (Week 1-2)
- [ ] Workspace setup, crate skeleton
- [ ] `impulse-core` types
- [ ] `impulse-server`: Jellyfin 12.x auth + library browsing
- [ ] `impulse`: gpui window, basic Elm architecture
- [ ] **Checkpoint:** Connect to Jellyfin 12.x, browse albums

### M2: Playback (Week 3-4)
- [ ] `impulse-player`: rodio + symphonia, FLAC playback
- [ ] Launch/Generation system, RemoteOpener
- [ ] Play/pause/next/prev, queue manager
- [ ] Now Playing view
- [ ] **Checkpoint:** Play FLAC track from Jellyfin, gapless within album

### M3: Navigation & Search (Week 5-6)
- [ ] Fuzzy search overlay
- [ ] Vim motions (hjkl, gg/G, Enter, Space)
- [ ] Album/artist detail views
- [ ] Queue panel
- [ ] **Checkpoint:** Navigate library via keyboard, search, play from results

### M4: Polish (Week 7-8)
- [ ] Responsive layout (compact/medium/expanded/full)
- [ ] Cendre-inspired theme (dark + light modes)
- [ ] Artwork disk cache
- [ ] Playlist management
- [ ] System media controls (MPRIS)
- [ ] **Checkpoint:** Ship-ready v0.1

### M5: Distribution & Future (post-v0.1)
- [ ] AUR package (CachyOS/Arch)
- [ ] Homebrew tap (macOS Apple Silicon)
- [ ] Nix flake (when migrating to NixOS)
- [ ] QuickConnect auth
- [ ] Lyrics support
- [ ] Offline caching
- [ ] Library hot-swap UI
- [ ] Bit-perfect/exclusive audio backend

## Notes

- **Music only**: No video, no movies, no TV. This is a focused music player.
- **Audiophile context**: High-quality audio is the reason for the home server (vs Spotify). FLAC must work flawlessly.
- **Wayland-first**: Target Hyprland/NixOS. X11 is fallback, not priority.
- **Performance matters**: Target <100MB RAM, <5% CPU during playback
- **Music is emotional**: The UI should feel responsive and alive
- **Jellyfin is community-driven**: Keep the integration clean and maintainable