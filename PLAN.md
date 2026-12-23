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

## Feature plan: hover scrollbar + seamless auto-load (Albums / Artists / Tracks)

Implemented (Phases 1–3). Design reviewed against the pinned GPUI-CE
rev (`3cc9f6c`, `crates/impulse/Cargo.toml`); the `docs/` site in that
checkout has no scroll/list pages, so the API surface below was read from
the crate source (`crates/gpui/src/elements/uniform_list.rs`,
`list.rs`, `div.rs`, `interactive.rs`, `window.rs`).

### Findings (why this shape)

- All three pages already use `uniform_list` (virtualized, wheel-scrollable,
  no visual scrollbar) with a clickable sentinel "Load more…" row appended
  when `len < total` (`shell.rs:727-842`, `1028-1165`, `1167-1286`).
  Pages are 100 items; the worker serves them from the local index first,
  server second (`worker.rs`, `index_route.rs`).
- **There is no built-in scrollbar widget** in this GPUI-CE rev. What
  exists: `UniformList::track_scroll(&UniformListScrollHandle)` +
  `UniformListScrollHandle` (wraps `ScrollHandle`: `offset()`,
  `max_offset()`, `is_scrollable()`, `is_scrolled_to_end()`),
  `UniformList::with_decoration(...)` (`UniformListDecoration::compute`
  receives `visible_range`, `bounds`, `scroll_offset`, `item_height`,
  `item_count` and runs **every prepaint**, i.e. on every scroll frame
  without any `cx.notify()`), `window.mouse_position()`, and
  `absolute().top(px).right(px)` positioning.
- Scrolling a `uniform_list` does **not** re-render the parent `Shell`
  (dirty-flag gated). So a sibling overlay reading handle state at
  render time would freeze between `AppState` changes. The decoration
  is the only per-scroll-frame update path that doesn't rebuild the
  shell — this is the whole perf argument.
- Two pre-existing wedges auto-load would inherit and must be fixed
  first: `Result::Err` (`handler.rs:252`) never clears
  `loading_albums` / `loading_artists` / `loading_library_tracks`, so
  one failed page wedges the click handler forever; and an empty
  `*Appended` never sets `*_total`, so `has_more` stays true and an
  auto-trigger would re-fire every frame.

### Design

1. **Scroll handles.** Add `albums_scroll`, `artists_scroll`,
   `tracks_scroll: UniformListScrollHandle` fields to `Shell`
   (`UniformListScrollHandle::new()` in `Shell::new`, cheap
   `Rc<RefCell>`). Attach with `.track_scroll(&self.albums_scroll)`
   etc. `albums_page`/`artists_page` change `&self` → `&mut self`
   (`content()` already takes `&mut self`). Handles persist across
   page switches, so scroll position is retained per page (documented
   behaviour, not a bug); prepaint clamps offsets when `item_count`
   shrinks after a rescan.
2. **Hover scrollbar (visual only, Phase 1).** One shared
   `HoverScrollbar { theme }` implementing `UniformListDecoration`,
   added via `.with_decoration(...)` on all three lists. `compute`
   returns an empty element unless `content_h > viewport_h` and
   `window.mouse_position()` is within the right **28 px of the list
   bounds** (list edge, not window edge — the pages carry 29 px root
   padding) and vertically inside the list. Otherwise a 2-element
   overlay: track (invisible hit area) + thumb, drawn with
   `theme.bg2`/`fg_dim`, inset 6 px from the right. Geometry is pure
   math from the `compute` arguments:
   `thumb_h = max(32px, viewport_h² / content_h)`,
   `thumb_y = (−scroll_offset.y / (content_h − viewport_h)) × (viewport_h − thumb_h)`.
   **Gotcha:** decoration `bounds.origin` already includes
   `scroll_offset` (the decoration scrolls with the content), so pin
   the overlay with `top(px(−scroll_offset.y + thumb_y))` to keep it
   fixed to the viewport — verify in a `TestAppContext` test.
   No timers, no `cx.notify()`, no animation loop: show/hide is
   instant (dark-only, no-animations house style). Idle cost is
   exactly zero — `compute` only runs during frames the scroll
   already caused, and allocates two divs.
3. **Auto-load (Phase 2).** Trigger inside the existing
   `uniform_list` render closure, which already receives the visible
   `range`. When `range.end >= desired − PREFETCH` (Tracks: 10 rows;
   Albums/Artists: 2 rows — roughly one viewport ahead), fire once:
   re-read `AppState` fresh, require `len < total && !loading_*`,
   set `loading_* = true` **before** sending, and derive
   `offset = len` from the fresh read — never the render-time
   captured `offset` (stale after an append). Single in-flight per
   page via the existing `loading_*` flag (same pattern as the click
   handler, but synchronous in the closure). The sentinel row stays
   as a fallback: while loading it reads "Loading…"; its click
   handler is kept for manual retry after an error. Appending below
   the viewport does not move content above it, so the scroll
   position survives the append; prepaint clamps if the sentinel
   disappears on the last page. Keep page size 100 — no worker,
   command, or index changes.
4. **Fix the wedges.** `Result::Err` clears all three browse
   `loading_*` flags. Each `*Appended` handler: if the appended vec
   is empty, set `*_total = len` (exhausted) so auto-load cannot
   loop on a past-the-end offset.
5. **Drag (Phase 3, gated spike).** Only if decoration hitboxes
   dispatch mouse events reliably in `TestAppContext`:
   `on_mouse_down` on the thumb records start-y + start offset;
   `on_mouse_move_all` maps `dy × (content_h − viewport_h) /
   (viewport_h − thumb_h)` and calls
   `handle.0.borrow().base_handle.set_offset(point(x, −new_scroll))`
   (clamped next prepaint); `on_mouse_up_all` releases. If hitboxes
   don't fire, ship Phase 1–2 without drag (wheel/trackpad remain
   primary) or fall back to click-to-page. Do not add an overlay
   sibling + `notify` fallback — that reintroduces full-shell
   re-renders per scroll frame.

### CPU / footprint budget

- No new dependencies, no background threads, no polling, no frame
  scheduling on the scroll hot path. Three `UniformListScrollHandle`s
  are `Rc<RefCell>`s — negligible bytes. Decoration adds O(1) work
  (two divs, a few divisions) per already-scheduled prepaint; the
  virtualized `render_items` path is untouched. Auto-load adds one
  integer compare per prepaint and at most one 100-item page per
  in-flight request; the image cache budgets (24/16 MiB) and
  `uniform_list` virtualization are unchanged, so the ~120 MB idle
  footprint is not at risk. Acceptance check: `top`/`htop` during
  fast wheel-scroll on a 90 GB library should show no sustained
  extra core vs. today.

### Tests

- `TestAppContext`: decoration geometry (thumb height/position at
  top, middle, bottom; hidden when `content_h <= viewport_h` or the
  pointer is outside the 28 px zone); auto-load fires exactly once
  when the range crosses the threshold, never while `loading_*` or
  exhausted, and uses the fresh `len` as offset; `Err` clears the
  browse loading flags; empty append marks `*_total` exhausted.
- Manual (Hyprland/Wayland): hover zone show/hide on all three
  pages, drag if Phase 3 lands, seamless append mid-scroll with no
  visible sentinel flash, scroll position retained on page revisit.

### Out of scope

AlbumDetail / ArtistDetail (single fetch, no paging), Home,
horizontal scrollbars, wheel-behavior changes, fade/animation on
show/hide (revisit with wgpui-motion only if wanted later).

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