# Impulse

A media player for [Jellyfin](https://jellyfin.org). Built on [GPUI-CE](https://github.com/gpui-ce/gpui-ce) (the community edition of Zed's GPUI framework). Direct-play lossless streaming with a ~120 MB RAM & ~70 MB VRAM footprint.

> **Status:** v1.0 (stable). Runs on **Linux** and **macOS**; Windows binaries are built by CI but considered experimental. See [PLAN.md](PLAN.md) for the post-v1.0 roadmap and [AGENTS.md](AGENTS.md) for architecture notes.

## What do you get?

- **Music only** - albums, artists, tracks; playlists are on the roadmap
- **High-quality audio** - direct-play (never transcoded) FLAC, ALAC, WAV, MP3, AAC, and OGG via [symphonia](https://github.com/pdeljanov/Symphonia); per-album loudness normalization from server-reported gain so volume stays consistent across albums. The default backend plays at the source's native sample rate and bit depth (no resampling); normalization is applied in the integer domain
- **Fast and light** - a local SQLite index makes browsing instant after the first scan; measured ~120 MB idle and ~2% CPU during playback on a 90 Gb library
- **Virtualized artwork grids** — large libraries scroll smoothly with a bounded memory footprint
- **Sleek UI** - dark palette, floating pill player bar, full-screen player view with queue panel
- **Search** - server-side search over tracks (type in the Search page, Enter to run)
- **In-app sign-in** - credentials entered in the app, session token kept in the system keyring (with an owner-only file fallback when no keyring daemon is available)

## Inspiration

- [chilpa](https://github.com/vicrodh/chilpa) — engine patterns (Command/Event facade, Launch/Generation, Net trait)

## Installing

Download the archive for your platform from [Releases](../../releases), unpack it, and run `impulse`.

On first launch you'll be asked for credentials in the login form; the app then scans your library in the background and everything after that is served from the local index. Signed-in sessions are persisted — in the system keyring where one is available, otherwise in `~/.config/impulse/credentials.json` (mode `0600`) — so later launches resume without a password.

### App-launcher integration (Linux)

Nothing to set up: on launch Impulse registers itself with your desktop's application launcher — it writes a `.desktop` entry pointing at wherever the binary lives and installs its icon, so it shows up in fuzzel, rofi, wofi, and app grids. Move or rename the binary and the entry follows on the next launch.

## Building from source

You need a [Rust toolchain](https://rustup.rs) (stable) and, on Linux:

```sh
# Debian/Ubuntu
sudo apt install libxkbcommon-dev libfontconfig-dev libasound2-dev libpipewire-0.3-dev libclang-dev pkg-config
# Arch
sudo pacman -S libxkbcommon fontconfig alsa-lib pipewire clang
```

Then:

```sh
cargo build --release -p impulse
./target/release/impulse
```

CI builds the same binaries for Linux x86_64, macOS (Apple Silicon), and Windows x86_64 — see [.github/workflows/build.yml](.github/workflows/build.yml).

## Configuration and data

Impulse follows the XDG base-directory spec on Linux (and the equivalent on macOS/Windows):

| What | Where |
| --- | --- |
| Config (optional) | `~/.config/impulse/config.toml` |
| Library index | `~/.local/share/impulse/library.db` |
| Artwork cache | `~/.cache/impulse/images` (thumbnails) and `…/images-hi` (full-size) |

The config file is optional; every key is optional. Example:

```toml
[cache]
# Decoded-image RAM budget for grid thumbnails, in bytes (default: 24 MiB).
image_budget_bytes = 25165824
# Same for the hi-res player-mode artwork cache.
hires_budget_bytes = 16777216

[scan]
# Minimum seconds between automatic library scans per source (default: 6 h).
cooldown_secs = 3600
```

## License

GPL-3.0-only - see [LICENSE](LICENSE) for the full text and [NOTICE](NOTICE) for third-party attributions.

---

*Not affiliated with the Jellyfin project. Jellyfin is a registered trademark of its respective owners.*
