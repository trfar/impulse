# Impulse — Post-v1.0 Roadmap & Reference Notes

> v1.0 shipped (tag `v1.0`, 2026-12-15). This file is no longer the
> pre-implementation plan: the iced/Elm design, milestones M1–M5, and
> engine-strategy decisions that preceded it were superseded during
> development. Current architecture and status live in `AGENTS.md` and
> `README.md`. What follows is the forward-looking roadmap plus the
> Jellyfin 12.x API facts that were researched before the build and still
> constrain the client.

## Roadmap

1. **Gapless prefetch** — wire `PlayerEngine::enqueue_next` into the
   drainer: fetch the next track while the current one plays and append
   its source instead of fetching after the end.
2. **Seeking** — Range re-fetch + decoder re-probe; `ChunkReader` is
   forward-only today.
3. **Sample-rate-preserving output** — *done*: `crates/impulse-player/src/native.rs`
   decodes with Symphonia into native integer PCM and opens an exact-format
   cpal stream (per-track reopen, integer-domain loudness gain,
   normalization preserved). Rodio remains the fallback
   (`IMPULSE_AUDIO_BACKEND=rodio`). Remaining: verify sink-rate switching
   on the FIIO KA11 under PipeWire, and wire gapless prefetch into the
   drainer so same-format albums hand off seamlessly. True bit-perfect
   (no gain, volume = 1.0) is explicitly out of scope — it conflicts
   with the normalization/volume behavior the player is built around.
4. **Playlists** — types, server sync, and views.
5. **MPRIS** — system media controls (planned since the first plan).
6. **Keybindings** — the `hjkl` / `Space` / `n` / `p` / `/` set shown as
   "(planned)" in the help dialog; wire the Search page's input to the
   local nucleo index instead of only the server.
7. **Polish** — light mode, animations (scoped to avoid full re-renders),
   Linux aarch64 CI, AUR/Homebrew/Nix distribution.

## Jellyfin 12.x API facts (still binding)

- Jellyfin 12.0 dropped the leading `10.` from version numbers. Target
  **12.0+ only**; no legacy routes or endpoints.
- **Auth:** only the `MediaBrowser` scheme and `?ApiKey=` (capital A) for
  URLs that can't set headers. `X-Emby-*`, `Bearer`, and lowercase
  `?api_key=` are disabled by default and return 401/400.
- Legacy prefixes `/emby/*` and `/mediabrowser/*` are removed; base path
  is `/` only.
- `/Items` is async; always pass `Recursive=true` explicitly.
- **Use `/Artists`, not `/Persons`** — the deprecation was reverted;
  `/Persons` has no `sortBy`/`sortOrder`.
- `AlbumNormalizationGain` on `BaseItemDto` is parsed; Impulse prefers
  the album gain over the track gain for normalization.
- Servers may return **503 with `Retry-After`** during startup/shutdown.
- Stream URLs use `?ApiKey=`; Impulse requests `static=true` for
  direct-play (no transcoding).
- Support policy: endpoints not in the OpenAPI spec may be removed
  without warning — stick to spec endpoints.

## Decisions made during v1.0 (for the record)

1. **Renderer:** GPUI-CE (git-pinned), not iced — retained-mode entities
   gave the low-RAM, dirty-flag-gated rendering the priorities demanded.
2. **Engine:** rodio + symphonia, with chilpa's patterns (Launch/Generation,
   typed Outcome, `Net` trait, `RemoteOpener`) right-sized for music.
3. **Client:** hand-rolled, `Net`-trait based, music-focused subset of
   the API.
4. **Scope:** music only, single server, password auth, keyring session
   persistence.
5. **Theme:** Cendre-inspired, dark only, ember accent.
6. **Local index:** SQLite, scan-gated, authoritative for browsing once
   synced; server is the fallback.