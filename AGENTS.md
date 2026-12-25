# Impulse — Jellyfin Music Player

> **Status: v1.0, stable.** Tagged `v1.0` (2026-12-15). `main` is the stable
> branch; this document describes the shipped release as the starting point
> for future work. Pre-release plans (iced/Elm design, milestones M1–M5) were
> superseded during development and are not kept here — see `PLAN.md` for the
> post-v1.0 roadmap and `git log` for history.

## Overview

**Impulse** is a native, **music-only** Jellyfin client built on
[GPUI-CE](https://github.com/gpui-ce/gpui-ce) (the community edition of Zed's
GPUI framework). It exists for one user: a student doing work or gaming who
wants a sleek, low-friction music companion over a home Jellyfin server with a
mostly-FLAC library — something better than a browser tab, not a media center.

### Priorities (in order)

1. **Low RAM** — measured ~120 MB idle, ~2% CPU during playback on a 90 GB
   library. The floor is set by GPUI/wgpu; the app's job is to not add to it
   (byte-budgeted image cache, virtualized lists, bounded audio buffer,
   local index instead of repeated server round-trips).
2. **Fast, sleek UI** — GPUI retained-mode entities, dirty-flag-gated
   re-renders, no frame scheduled on the playback hot path. Dark theme only,
   no animations yet (see Roadmap).
3. **Lossless transport + consistent loudness** — streams are direct-played
   (`static=true`, never transcoded), and per-album loudness normalization
   keeps volume consistent across albums so users don't ride the volume
   control. Playback is **not bit-perfect** — see "Audio fidelity" below.

## Architecture

### Layering

```
impulse (GPUI binary: views, shell, drainer)
  → impulse-sdk (JellyfinOpener; browse/search scaffolding, mostly unused)
  → impulse-server (Jellyfin 12.x client, Net trait) / impulse-player (engine)
  → impulse-index (local SQLite library index)
  → impulse-core (domain types only, zero dependencies)
```

The UI adapts to the engine crates, never the reverse. `impulse-core` has no
dependencies; all network I/O goes through the injectable `Net` trait.

### UI ↔ worker

The GPUI app is the main thread; all I/O lives on a dedicated worker thread
running a current-thread tokio runtime:

- UI → worker: unbounded `tokio::sync::mpsc` (`Command`).
- Worker → UI: crossbeam channel (`Result`), drained non-blockingly by a
  16 ms (hot) / 1000 ms (cold) drainer in `main.rs`.
- The drainer ticks `PlayerEngine` (held in a plain `Arc<Mutex<...>>`
  outside GPUI's notify machinery, so ticks never schedule a frame), writes
  to `AppState` only when values actually change (position bucketed to
  250 ms), and hands buffered audio to the engine.
- Views are GPUI entities (`Shell`, `Header`, `Sidebar`, `PlayerBar`,
  `NowPlaying`, `QueuePanel`) observing a global `AppState` entity. The
  shell's observer consumes `DirtyFlags` last (registration order matters);
  child views gate their snapshots on the same flags.

### Library index

After a background scan (cooldown-gated, default 6 h, see `config.toml`),
browsing is served from the local SQLite index (`~/.local/share/impulse/
library.db`) with `LIMIT/OFFSET` paging (100/page); every command falls back
to the server when the index isn't authoritative for the current source.
Scans also pre-warm artwork into the on-disk image cache, so scroll-time
image loads are disk-only. See `crates/impulse/src/app/index_route.rs` and
`scan.rs`.

### Images

`BoundedImageCache` (`crates/impulse/src/app/image_cache.rs`) is a
byte-budgeted LRU over GPUI's `ImageCache` trait — 24 MiB for grid
thumbnails, 16 MiB for hi-res player art, both configurable. Eviction drops
CPU pixel buffers and GPU atlas tiles. All grids use `uniform_list` so only
visible rows decode artwork.

## Audio fidelity

### What "lossless" means here

- **Transport is lossless.** `stream_url` requests `static=true` and no
  bitrate/container parameters, so Jellyfin serves the original file.
  (`crates/impulse-server/src/client.rs`)
- **Decoding is lossless.** Symphonia (via rodio 0.23) decodes FLAC/ALAC/
  WAV/AAC/MP3/Vorbis without transcoding.
- **Playback is rate-preserving, not bit-perfect.** The default backend
  (`crates/impulse-player/src/native.rs`) decodes with Symphonia into
  native integer PCM and opens a cpal stream at the source's exact
  sample rate, channel count, and sample format — no resampling, no
  float mixing. Normalization gain is applied in the integer domain
  (fixed-point, saturating), so sample rate and bit depth are preserved;
  the gain itself is the only intentional alteration. `IMPULSE_AUDIO_BACKEND=rodio`
  forces the legacy rodio backend (f32 pipeline, device-default format)
  as a fallback. On Linux the stream is negotiated through PipeWire
  (cpal `pipewire` feature); the vendored cpal 0.18.2 patch sets `node.rate`
  to the requested stream rate so PipeWire can select the requested graph rate.
  Verify with `pw-top`. On macOS a CoreAudio shim sets/restores the device nominal sample rate around
  stream builds. True bit-perfect (gain/volume bypassed, exclusive
  output) is still out of scope.

### Loudness normalization (keep this)

Normalization is **not** the fidelity problem — it's the feature that makes
the player usable for studying/gaming. The server reports per-track and
per-album gains (ReplayGain / LUFS); `Track::normalization_gain_db()`
prefers the album gain, clamps to ±12 dB, and the backend applies it per
source with `amplify_decibel`, composed with (not folded into) the global
volume so gapless handoffs stay correct. Removing it would force constant
volume adjustments between albums. A future sample-rate-preserving backend
(see Roadmap) must preserve this behavior, applying gain in the integer
domain instead of float.

### Codecs

Enabled via rodio's symphonia features: **FLAC, MP3, AAC, WAV (PCM),
Vorbis/OGG, ALAC, AIFF**. Opus and DSD have no decoder in symphonia 0.5.5
and are unsupported.

### Known playback gaps

- **Gapless is implemented but not wired.** `PlayerEngine::enqueue_next`
  (append the next source before the current one ends) is tested but has no
  production caller; the app fetches the next track only after the current
  one ends, so transitions have a network/warmup gap.
- **No seeking.** `ChunkReader` is forward-only (`tell` only); the player
  bar shows progress but cannot scrub. The feeder's Range-resume machinery
  is the foundation for a seek implementation.
- **No MPRIS / media-key integration.**

## Jellyfin integration

- **Jellyfin 12.0+ only.** No legacy routes, no `/emby` prefixes.
- **Auth:** `MediaBrowser` scheme only; `?ApiKey=` (capital A) for stream
  and image URLs. Password sign-in in the app; the session token is kept in
  the system keyring with an owner-only (`0600`) file fallback, and resumed
  optimistically on launch (validated lazily on the first API call).
- **Streaming:** direct-play only (`static=true`). The bounded
  `StreamBuffer` (default 1048 KB high-water, 256 KB warmup) feeds the
  decoder with backpressure; mid-stream drops resume byte-exactly via
  HTTP `Range`.
- **API facts that still matter** (from the 12.x research, retained in
  `PLAN.md`): `/Artists` (not `/Persons`), `Recursive=true` on `/Items`,
  503 + `Retry-After` on server restart.

## UI reality

- **Dark only.** Cendre-inspired palette, three ground depths
  (Hard/Medium/Soft), `ember` accent. No light mode, no animations.
- **Mouse-first.** Pages: Home, Tracks, Albums, Artists, Search,
  AlbumDetail, ArtistDetail, Settings; Library / Player view modes with a
  floating pill player bar and a queue panel. Minimum window 720×560.
- **Keyboard:** `?` toggles the help dialog, `Esc` closes it, Tab cycles
  the login form, and the Search page takes typed input + Enter. The
  `hjkl` / `Space` / `n` / `p` bindings shown in the help dialog are
  marked "(planned)" — they are not implemented. Search is server-side
  (`Command::Search`, 50 results); the nucleo-based `impulse-sdk` search
  index is not wired in.
- **Playlists are not implemented** (no playlist types or views).

## Testing

CI runs `cargo clippy --workspace --all-targets` and
`cargo test --workspace` on every push. Tests focus on permanent
invariants: Launch/Generation staleness, typed `Outcome`, queue semantics,
`MediaBrowser` auth shape, `Net`-trait request building, stream buffer
behavior, engine tick/gapless state machine, image-cache budgets, and
GPUI layout regressions (`TestAppContext`). View rendering, themes, and
keyboard interaction are manual-check items on Hyprland/Wayland.

## Development

- Rust 2021+, `cargo fmt`, clippy with warnings treated as errors in CI.
- Conventional commits (`feat:`, `fix:`, `refactor:`…); `feature/<name>`
  branches; `main` is stable.
- Build: `cargo build --release -p impulse` (Linux needs
  `libxkbcommon-dev`, `libfontconfig-dev`, `libasound2-dev`). CI builds
  Linux x86_64, macOS arm64, and Windows x86_64 (experimental).
- GPUI-CE is pinned by `rev` in `Cargo.toml` (currently `3cc9f6c…`,
  2026-12-13) so `cargo update` cannot silently break the UI layer. Bump
  deliberately, not incidentally.

## Roadmap (post-v1.0)

1. Wire gapless prefetch (`enqueue_next`) into the drainer.
2. Seeking via Range re-fetch + decoder re-probe.
3. ~~Sample-rate-preserving output backend behind the `AudioBackend` trait
   (per-track stream reopen, integer-domain gain, normalization preserved);
   keep rodio as the fallback.~~ Landed in `native.rs` (rodio remains as
   `IMPULSE_AUDIO_BACKEND=rodio` fallback). Next: verify sink-rate
   switching on the FIIO KA11, wire gapless prefetch into the drainer.
4. Playlists, MPRIS, real keybindings, light mode, animations.
5. Linux aarch64 CI; distribution (AUR, Homebrew, Nix).