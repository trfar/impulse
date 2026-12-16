# Impulse — Development Plan

> **Status:** Draft for review. Decision points marked with ⚠️ need your input before we build.

## 1. Vision

A native, **music-only** Jellyfin client. Spotify/Apple Music aesthetics, vim-grade keyboard control, responsive to any window size. Built in Rust on iced.

**Target user:** A student doing work or gaming who wants a sleek, low-friction music companion. They have a Jellyfin server with a music library (mostly FLAC/lossless) and want something better than a browser tab. Not a media center — a focused music player.

**What makes it different:**
- **Music only** — no movies, no TV, no video. Every pixel is for albums, artists, tracks, playlists
- Keyboard-driven navigation with fuzzy search as the primary discovery tool
- Responsive layout that adapts from tiling-WM slivers to full-screen
- Low resource usage (native renderer, no Electron/WebView) — runs alongside work/gaming without stealing focus or RAM

## 2. What We Learned From the Source Projects

### From Chilpa (engine patterns)
| Pattern | What it does | Why we want it |
|---------|-------------|----------------|
| **Command/Event facade** (`chilpa-api`) | GUI sends Commands, gets Events. Never touches core types. | Clean boundary between iced UI and playback engine |
| **Launch/Generation system** | Each play gets a monotonic ID; stale events dropped | Prevents race when user clicks track B while A loads |
| **RemoteOpener indirection** | Player thread calls `locate(entry)`, never sees credentials | Saved queues carry no secrets; server changes don't break queues |
| **Net trait injection** | Protocol crates build `Request` structs; caller injects `Net` impl | Every test replays canned server responses, zero network in CI |
| **Typed Outcome** | `Finished`/`Stopped`/`Failed`/`Unreadable` are distinct | Unplugged DAC ≠ "track finished" (chilpa's #1 bug) |
| **SourceId (provider, instance)** | Two accounts on same server = two sources | Multi-instance from day one |

### From JellyPilot (UI patterns)
| Pattern | What it does | Why we want it |
|---------|-------------|----------------|
| **Elm architecture** | `State`/`Message`/`update`/`view`/`subscription` | Native to iced, predictable state flow |
| **Layered crates** | `iced` (views) → `sdk` (business rules) → display-free core | Testable, media-agnostic |
| **Design tokens** | Centralized colors/spacing; raw values banned outside UI crate | Consistent theme, easy dark/light |
| **Quiet UI** | Whitespace + hairlines, no blanket borders, hover = fill change | Sleek, modern, content-first |
| **Virtualized artwork grid** | Viewport-aware grid widget | Smooth scrolling through 1000s of albums |
| **Theme cross-fade** | 256 precomputed palettes, zero per-frame alloc | Smooth theme transitions at 60fps |
| **Artwork pipeline** | Signed image refs + disk cache + RGBA decode | Fast album art loading |
| **mpv JSON IPC** | External player handles decoding + system media controls | Proven, handles any format |

## 3. Architecture

```
┌─────────────────────────────────────────────────┐
│                  iced (views)                   │
│  sidebar / album_view / artist_view / player    │
│  search_overlay / queue / settings              │
├─────────────────────────────────────────────────┤
│              impulse-app (state)                │
│  State / Message / update / view / subscription │
├─────────────────────────────────────────────────┤
│             impulse-sdk (logic)                 │
│  BrowseSession / QueueManager / SearchIndex     │
│  OperationToken (cancellation)                  │
├──────────────────┬──────────────────────────────┤
│  impulse-server  │      impulse-player          │
│  Jellyfin client │  playback engine             │
│  auth/library/   │  queue/decoder/output        │
│  stream/images   │  (Launch/Generation)         │
├──────────────────┴──────────────────────────────┤
│           impulse-core (types)                  │
│  Track / Album / Artist / Playlist / SourceId   │
│  No dependencies, no I/O                        │
└─────────────────────────────────────────────────┘
```

**Layer rules (enforced by clippy/xtask guardrails, copied from jellypilot):**
1. `impulse-server` and `impulse-player` never import iced
2. `impulse-core` has zero dependencies
3. All network I/O goes through an injectable `Net` trait (chilpa pattern)
4. All colors/spacing live in `impulse-ui/tokens.rs`; raw `Color::from_rgb` banned elsewhere
5. Credentials never reach the player thread (RemoteOpener pattern)

## 4. ⚠️ Decision: Engine Strategy

Three options, in order of my recommendation:

### Option A: Build music-focused engine, rodio for audio (RECOMMENDED for v1)
- **What:** Own `impulse-player` crate using rodio + symphonia for decoding/playback. Replicate chilpa's patterns (Launch/Generation, typed Outcome, RemoteOpener) but right-sized for music.
- **Pros:** Pure Rust, no external deps, gapless via rodio's queue, full control, fast to build
- **Cons:** We write the Jellyfin streaming/decode glue ourselves
- **Effort:** Medium

### Option B: Embed chilpa's engine crates
- **What:** Vendor or depend on `chilpa-core`, `chilpa-audio`, `chilpa-servers`, `chilpa-models`. Build iced frontend against `chilpa-api`.
- **Pros:** Battle-tested Jellyfin integration + audiophile audio (DSD, bit-perfect, 11 backends)
- **Cons:** ~65 crates, heavy dep tree, audiophile features (ASIO/DSD) are overkill for Spotify-like use, licensing unclear, author may not support non-Qt frontend
- **Effort:** High (integration), but less new code

### Option C: mpv JSON IPC (jellypilot approach)
- **What:** Shell out to mpv, control via JSON IPC. mpv handles decoding, streaming, system media controls.
- **Pros:** Proven, handles any format, least code, system media keys work
- **Cons:** External dependency (user needs mpv), gapless is tricky, less control over audio pipeline
- **Effort:** Low

### My recommendation (UPDATED with FLAC/audiophile context)
**Option A: rodio + symphonia.** FLAC is the primary format on the home server, and symphonia is the *same decoder chilpa uses* — format support is identical (FLAC, ALAC, WAV, MP3, OGG, Opus, DSD). rodio gives us gapless playback and pure-Rust output with no external deps.

**Audiophile path:** The "bit-perfect" concern is about the *output backend*, not the decoder. We design `impulse-player`'s output layer with chilpa's `OutputBackend` trait pattern (device probing, format negotiation, fidelity levels, typed Outcome). This means:
- v1: rodio/cpal for playback (works on PipeWire/PulseAudio/ALSA)
- Post-v0.1: add exclusive ALSA/PipeWire backend for bit-perfect output without rewriting the player

**Note:** Chilpa is MIT licensed, so vendoring its engine crates (Option B) is legally viable if we ever need DSD/ASIO. But its crates aren't published on crates.io separately — we'd vendor from the monorepo. Not worth it for v1.

**For Jellyfin API:** Hand-roll a music-focused client using chilpa's `Net` trait pattern. We only need ~8 endpoints (auth, libraries, items, stream URLs, images, search, playlists). Lighter than jellypilot's full generated OpenAPI client, more testable than raw reqwest.

## 5. Jellyfin 12.x API — Critical Details (target: 12.0+, spec: 12.4)

> Jellyfin 12.0 (2026-09-08) dropped the leading `10.` from version numbers.
> Latest stable: **12.4** (2026-10-26). Spec: `https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json`

### 5.1 Authentication (BREAKING in 12.0)
Only two methods work:
```
Authorization: MediaBrowser Token="<token>", Client="Impulse", Device="...", DeviceId="...", Version="..."
?ApiKey=<token>   (capital A — for URLs that can't set headers: images, media streams)
```
**Removed/disabled by default:** `X-Emby-Authorization`, `X-Emby-Token`, `X-MediaBrowser-Token`, `?api_key=` (lowercase), `Emby`/`Bearer` schemes. Using them → 401 `Invalid token` or 400 `ArgumentNullException`.
**Auth parameter values must be URL-encoded.**

### 5.2 Route Changes
- Legacy prefixes `/emby/*` and `/mediabrowser/*` **removed** — base path is `/` only
- `POST /QuickConnect/Initiate` (GET was removed)
- Removed: `POST /Users/{userId}/EasyPassword`, `GET /Items/{itemId}/CriticReviews`, `GET /Environment/NetworkShares`
- Server may return **503 with `Retry-After`** during startup/shutdown — handle gracefully

### 5.3 Items / Library API (music-relevant)
- **`GET /Items` is now async** and applies `recursive` when filters are requested. **Always pass `Recursive=true` explicitly.**
- **`/Artists` deprecation was REVERTED in 12.5** (issue #18653) — `GET /Persons` has no `sortBy`/`sortOrder` and is unsuitable for music UIs. **Keep using `/Artists`, `/Artists/AlbumArtists`, `/Artists/{name}`.**
- **Music artists moved into People table:** `PremiereDate`→DOB, `ProductionLocations`→PlaceOfBirth, `Overview`→Biography
- **ReplayGain:** `BaseItemDto.AlbumNormalizationGain` field now parsed (PR #14745)
- **Audiobook chapters:** `Chapters` on audio items (API-only at 12.0, client support expected)
- **Playlists/collections are relational** (`LinkedChildren`) — paging/counting differ from 10.x
- **Item deduplication:** `ItemByName` responses are restricted, people are deduped
- Support policy: endpoints NOT in OpenAPI spec can be removed without warning

### 5.4 Audio/Transcoding
- FFmpeg 8.1; new `HlsAudioSeekStrategy` server config
- PCM→wav transcode 500 fix; 48kHz sample-rate force for non-Opus codecs fixed
- Stereo downmix applied consistently to progressive audio transcodes (12.2)
- `.ogg` is now audio-only (no longer video); `.aiff` no longer an image
- Duplicate tracks now allowed in playlists

### 5.5 What This Means for Impulse
- **Hand-rolled client is the right call** — we control every header, every param, every response parse. A generated client from a 10.11-era spec would break on 12.x.
- **Auth module must use `MediaBrowser` scheme only** — no legacy headers
- **Stream URLs use `?ApiKey=`** (capital A) since `<audio>` elements can't set headers
- **Target 12.0+ only** — don't emit legacy auth, don't use `/emby`, don't use non-spec endpoints
- **Handle 503 + Retry-After** for server restart resilience
- **Use `/Artists` not `/Persons`** for artist browsing (deprecation reverted in 12.5)

## 6. ⚠️ Decision: Jellyfin Client Approach

| Approach | How | Testability | Coverage |
|----------|-----|-------------|----------|
| **Hand-rolled** (chilpa style) | Build `Request` structs, inject `Net` trait, parse responses with serde | Excellent (canned responses) | Only what we build |
| **Generated OpenAPI** (jellypilot style) | Check in generated client, wrap in facades | Good (mock at facade) | Everything Jellyfin exposes |

**Recommendation:** Hand-rolled. We need ~8 endpoints for music. The `Net` trait means every test replays saved server responses. If we later need an endpoint we didn't build, we add it — no need for the full 500-endpoint generated client.

## 7. UI/UX Design

### 6.1 Navigation Model (vim-inspired)

**Modal states:**
- **Normal:** `hjkl` navigate, `gg`/`G` top/bottom, `Enter` open, `Space` play/pause
- **Search:** Press `/` or `f` → fuzzy filter appears, type to search artists/albums/tracks
- **Queue:** Press `q` → queue panel slides in, `hjkl` to reorder, `dd` to remove
- **Command:** Press `:` → command palette (like vim's `:`), type `play <album>`, `queue <artist>`, etc.

**Key bindings (defaults, customizable):**
```
hjkl / arrows    navigate
Enter / l        open / play
Space            play/pause
n / p            next / previous track
] / [            seek forward / backward
gg / G           top / bottom of list
/ or f           fuzzy search
q                toggle queue
:                command palette
?                help / keybinding reference
Tab              cycle focus (sidebar → content → player)
```

### 6.2 Fuzzy Search

- Triggered by `/` or `f` from any view
- Searches across: artists, albums, tracks, playlists (weighted by recency/play count)
- Results grouped by type, `hjkl` to navigate, `Enter` to open
- Uses `nucleo` or `fuzzy-matcher` crate for matching
- Debounced (100ms) to avoid re-filtering on every keystroke
- **Vim feel:** typing filters in real-time, no "search button" — the list IS the search result

### 6.3 Responsive Layout

| Width | Mode | Layout |
|-------|------|--------|
| < 500px | **Compact** | Single column, bottom player bar, sidebar collapses to icon rail |
| 500–1000px | **Medium** | Sidebar + content, player bar at bottom |
| 1000–1400px | **Expanded** | Sidebar + content + now-playing panel on right |
| > 1400px | **Full** | Full layout with larger artwork, lyrics panel optional |

**Implementation:** iced's `Layout` with conditional children based on window width. No CSS media queries needed — we compute mode in `update()` and branch in `view()`.

### 7.4 Visual Design

**Cendre-inspired palette** (https://github.com/Aejkatappaja/cendre, MIT):
- Fire-derived, OKLCH-computed, measured contrast ratios
- Ground: ash bed (hue 43°), three depths (hard `#171311`, medium `#1d1917`, soft `#231f1d`)
- Ink: `fg` `#e6d5c2`, `fg_dim` `#a09384`, `comment` `#73665b`
- Pigments: brass (61.4°), ember (43.8°), sap (123.4°), cinder (25.9°), frost (227.4°)
- **Accent: `ember`** — blackbody 1300K, warm, UI-focused

**Dark mode (default):** Three ground depths, pigments never change. Hard is deepest (L 0.191), soft is lifted (L 0.243).
**Light mode:** Invert ground, keep pigment identity. Exact values TBD during implementation.

**Design principles:**
- Album art prominent, high-res, subtle blur for backgrounds
- Typography: Inter or system font, clear hierarchy (title/artist/album)
- Animations: smooth transitions, slide-in panels, fade overlays
- No chrome: whitespace and hairlines separate sections, no heavy borders
- Comment-equivalent elements (metadata, timestamps) deliberately under AA contrast — softness is partly low contrast

### 6.5 Core Views

1. **Library Browser:** Grid of albums/artists, virtualized, filterable
2. **Album Detail:** Hero banner (blurred art), track list, play/shuffle buttons
3. **Artist Detail:** Hero banner, discography grid, "similar artists"
4. **Playlist View:** Track list with drag-to-reorder
5. **Now Playing:** Full-screen or panel, artwork, controls, queue, lyrics (if available)
6. **Search Overlay:** Fuzzy results grouped by type
7. **Settings:** Server config, keybindings, theme, audio output device

## 8. Crate Structure

```
impulse/
├── Cargo.toml              # workspace
├── crates/
│   ├── impulse-core/       # Types: Track, Album, Artist, Playlist, SourceId
│   │   └── src/lib.rs      # Zero dependencies
│   ├── impulse-server/     # Jellyfin client (hand-rolled, Net trait)
│   │   └── src/
│   │       ├── net.rs      # Net trait + ReqwestNet impl
│   │       ├── auth.rs     # AuthenticateByName, QuickConnect
│   │       ├── library.rs  # UserViews, Items (music-filtered)
│   │       ├── stream.rs   # Stream URL resolution
│   │       └── images.rs   # Image proxy + disk cache
│   ├── impulse-player/     # Playback engine
│   │   └── src/
│   │       ├── mod.rs      # Player thread, Command/Event
│   │       ├── launch.rs   # LaunchId, Generation
│   │       ├── queue.rs    # QueueManager
│   │       ├── decoder.rs  # symphonia-based decode
│   │       └── output.rs   # rodio sink, device selection
│   ├── impulse-sdk/        # Business logic
│   │   └── src/
│   │       ├── browse.rs   # BrowseSession, pagination, cancellation
│   │       ├── search.rs   # Fuzzy search index
│   │       └── state.rs    # App state, subscriptions
│   ├── impulse-ui/         # Design tokens, shared widgets
│   │   └── src/
│   │       ├── tokens.rs   # Colors, spacing, typography
│   │       ├── theme.rs    # Theme definition + cross-fade
│   │       └── widgets/    # artwork_grid, player_bar, search_overlay
│   └── impulse-app/        # iced application (binary)
│       └── src/
│           ├── main.rs
│           ├── app.rs      # State/Message/update/view/subscription
│           ├── shell.rs    # Navigation, Destination enum
│           └── views/      # library, album, artist, playlist, now_playing, settings
├── assets/                 # Fonts, icons, default theme
├── docs/                   # Design docs, architecture notes (empty for now)
├── .gitignore
├── AGENTS.md
├── README.md
└── PLAN.md
```

### 8.1 v1 Size Estimate (rough)

| Crate | Responsibility | Est. LOC |
|-------|----------------|----------|
| `impulse-core` | Types (Track, Album, Artist, Playlist, SourceId), zero deps | ~500 |
| `impulse-server` | Jellyfin 12.x client: net, auth, library, stream, images | ~2,000 |
| `impulse-player` | Playback: thread, launch, queue, decoder, output, remote | ~2,000 |
| `impulse-sdk` | Business logic: browse, search, state | ~1,500 |
| `impulse-ui` | Tokens, theme, widgets (grid, player bar, search) | ~1,800 |
| `impulse-app` | iced app: state/update + 7–8 views | ~4,000 |
| **Production total** | | **~11,800** |
| Tests — focused on permanent invariants only | see below | ~1,500 |
| **Total with tests** | | **~13,300** |

**Rough guess: ~10k–14k lines of production code, ~13k with focused tests.** The views (`impulse-app`) are the biggest chunk because iced widget trees are verbose. For context, this is a focused MVP — chilpa and jellypilot are far larger because they're full-featured multi-source/multi-format products.

### 8.2 v1 Test Strategy — Only Permanent Invariants

We do **not** write exhaustive tests for v1. We test only the logic that is a *permanent invariant* — something that, if it silently breaks, causes hard-to-debug corruption and will never change across versions. Everything else (iced views, themes, every endpoint, UI interactions) is verified manually.

**The five things we test:**

| # | Invariant | Why it's permanent | Where |
|---|-----------|--------------------|-------|
| 1 | **Launch/Generation staleness** — a superseded play's events never mutate current state | Race guard; the "clicked track B while A loaded" bug is version-independent | `impulse-player/launch.rs` |
| 2 | **Typed Outcome** — `Failed` ≠ `Finished` ≠ `Stopped` | The chilpa QBZ bug: unplugged DAC must never look like "track finished" | `impulse-player/output.rs` |
| 3 | **Queue semantics** — ordering, next/prev, wrap, remove | Core playback behavior, stable forever | `impulse-player/queue.rs` |
| 4 | **Auth request shape** — `MediaBrowser` header format | The Jellyfin 12.x contract; wrong format = 401 | `impulse-server/auth.rs` |
| 5 | **Request building via `Net` trait** — deterministic requests, replayed with canned replies | Protects the API contract without network | `impulse-server/` |

**Explicitly NOT tested in v1:** view rendering, color/theme values, individual endpoint parsing beyond #5, keyboard interaction, responsive breakpoints. These are manual-check items.

## 9. Milestones

### M1: Foundation (Week 1–2)
- [x] Repo scaffolding: `.gitignore`, `README.md`, `docs/` (done)
- [ ] Workspace setup, crate skeleton (`cargo new` per crate + workspace `Cargo.toml`)
- [ ] `impulse-core` types (Track, Album, Artist, Playlist, SourceId)
- [ ] `impulse-server`: `Net` trait + reqwest impl, `MediaBrowser` auth (12.x scheme only)
- [ ] `impulse-server`: library browsing (`/UserViews`, `/Items?Recursive=true&IncludeItemTypes=MusicAlbum`, `/Artists`)
- [ ] `impulse-server`: 503 + Retry-After handling for server restarts
- [ ] `impulse-app`: iced window, basic Elm architecture, sidebar + content layout
- [ ] **Checkpoint:** Connect to Jellyfin 12.x, browse albums in a window

### M2: Playback (Week 3–4)
- [ ] `impulse-player`: rodio sink, decode via symphonia (FLAC/ALAC/WAV/MP3/OGG), queue manager
- [ ] Launch/Generation system (stale event filtering)
- [ ] RemoteOpener: resolve Jellyfin stream URL → audio bytes
- [ ] Play/pause/next/prev, progress tracking, seek
- [ ] Now Playing view with artwork and controls
- [ ] **Checkpoint:** Play a FLAC track from Jellyfin, control playback, gapless within album

### M3: Navigation & Search (Week 5–6)
- [ ] Fuzzy search overlay (`/` key, grouped results)
- [ ] Vim motions (hjkl, gg/G, Enter, Space)
- [ ] Album detail view (hero banner, track list)
- [ ] Artist detail view (discography)
- [ ] Queue panel (`q` key, reorder, remove)
- [ ] **Checkpoint:** Navigate library via keyboard, search, play from results

### M4: Polish (Week 7–8)
- [ ] Responsive layout (compact/medium/expanded/full)
- [ ] Cendre-inspired theme (dark: hard/medium/soft depths + light mode)
- [ ] Artwork disk cache
- [ ] Playlist management
- [ ] Keybinding customization
- [ ] System media controls (MPRIS via `zbus`)
- [ ] Wayland-first rendering (test on Hyprland)
- [ ] **Checkpoint:** Ship-ready v0.1

### M5: Distribution & Future (post-v0.1)
- [ ] AUR package (CachyOS/Arch)
- [ ] Homebrew tap (macOS Apple Silicon)
- [ ] Nix flake (when migrating to NixOS)
- [ ] QuickConnect auth (~100 lines, post-MVP)
- [ ] Lyrics support (Jellyfin lyric API)
- [ ] Offline caching / downloads
- [ ] Library hot-swap UI (single server, multiple music libraries)
- [ ] Gapless album playback (crossfade between tracks)
- [ ] Optional chilpa-grade audio backend (bit-perfect, DSD, exclusive ALSA/PipeWire)

## 10. Decisions (FINAL)

1. **Jellyfin client:** Hand-rolled with `Net` trait pattern. ~8 endpoints for music. Target Jellyfin 12.x only.
2. **Engine strategy:** rodio + symphonia. FLAC is primary format. Output layer designed with chilpa's `OutputBackend` trait for future bit-perfect support.
3. **Scope:** **Music only.** No video, no movies, no TV. Every pixel is for albums, artists, tracks, playlists.
4. **Target user:** Student doing work or gaming. Wants a sleek, low-friction music companion. Not a media center.
5. **Theme:** **Cendre-inspired** (https://github.com/Aejkatappaja/cendre). Fire-derived palette, OKLCH-computed. Dark mode (three depths: hard/medium/soft) + light mode. Accent: `ember` (43.8° hue, blackbody 1300K).
6. **Lyrics:** Not in scope for MVP. Focus on high-quality FLAC streaming.
7. **Multi-server:** Single server, single library from start. Option to hot-swap libraries. No cross-server conflict resolution (out of scope).
8. **Auth:** Password-only for MVP. QuickConnect is post-v0.1 (easy add, ~100 lines).
9. **Platform:** Wayland-first (Hyprland, NixOS). X11 is fallback, not priority.
10. **Distribution:**
    - v0.1: `cargo install` + AUR (CachyOS/Arch)
    - v0.2: Homebrew tap (macOS Apple Silicon)
    - v0.3: Nix flake (when migrating to NixOS)
    - Skip Flatpak (audio sandboxing issues)

## 11. Risks & Mitigations

| Risk | Mitigation |
|------|------------|
| iced widget limitations for complex UIs | Jellypilot proves custom `Widget` trait impls work; we can draw anything |
| rodio gapless playback quirks | Test early in M2; fallback to pre-buffering next track |
| Jellyfin 12.x API drift | Target 12.0+ only, use spec-enforced endpoints, handle 503+Retry-After |
| `/Artists` deprecation reversal | Tracked: reverted in 12.5, `/Persons` sorting targets 13.0. Re-evaluate at 13.0 |
| Scope creep (audiophile features) | v1 = FLAC-perfect playback. Bit-perfect/exclusive mode = post-v0.1 via OutputBackend trait |
| Single-developer bandwidth | Milestones are independently shippable; each checkpoint is a usable state |