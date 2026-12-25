//! impulse GPUI frontend.
//!
//! Boots a GPUI window with the cendre dark theme and a sidebar/content/player-bar
//! shell. The UI sends commands to a dedicated tokio worker thread via channels;
//! a background drainer receives results and updates state.

mod app;
mod config;
#[cfg(target_os = "linux")]
mod desktop;
mod header;
mod help_dialog;
mod http_client;
mod icons;
mod now_playing;
mod player_bar;
mod queue_panel;
mod search_palette;
mod shell;
mod sidebar;
mod theme;

use app::state::AppState;
use app::{Controller, ResHandler};
use crossbeam_channel::unbounded;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use gpui::LinuxWindowBackground;
use gpui::{
    context::{AppContextEntity, AppContextGlobal},
    px, size, App, Bounds, Size, TitlebarOptions, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions,
};
use gpui_platform::application;
use http_client::ReqwestHttpClient;
use impulse_player::PlayerEngine;
use impulse_sdk::JellyfinOpener;
use shell::Shell;
use std::sync::Arc;
use theme::{Depth, Theme};

/// Whether the engine's opener should wrap `client`: true when nothing is
/// installed yet, or when the installed client is a *different* Arc. A re-auth
/// after `AuthLost` produces a fresh client, so the pointer check refreshes the
/// opener (which would otherwise keep the dead session's token).
fn client_needs_opener(
    installed: Option<&Arc<impulse_server::JellyfinClient>>,
    client: Option<&Arc<impulse_server::JellyfinClient>>,
) -> bool {
    match (installed, client) {
        (Some(inst), Some(c)) => !Arc::ptr_eq(inst, c),
        (None, Some(_)) => true,
        _ => false,
    }
}

fn main() {
    // Cap glibc malloc arenas before any thread spawns. The app runs ~30 threads
    // (gpui dispatcher, tokio, audio); glibc's default (8 × ncores) arenas each
    // hold freed memory instead of returning it. Measured on this app: two arenas
    // return ~4-6 MB of private anon memory. M_MMAP_THRESHOLD / M_TRIM_THRESHOLD
    // send large decode buffers and the freed heap top straight back to the OS.
    // glibc-only.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 1024 * 1024);
    }

    // Load .env for dev auto-login (if present).
    let _ = dotenvy::dotenv();

    // Register with the desktop's application launcher (Linux): shows the app
    // in fuzzel/rofi/app grids with zero setup, and follows the binary if it
    // moves. Best-effort — a failed registration never blocks startup.
    #[cfg(target_os = "linux")]
    if let Ok(exe) = std::env::current_exe() {
        let _ = desktop::register(&exe);
    }

    // Create a tokio runtime for the opener (separate from the worker thread's
    // runtime). Clamped to a single worker thread: the opener only drives a few
    // short async tasks, and the default (one per core = 16) spawned 16 extra
    // threads whose malloc arenas cost private memory.
    let opener_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("failed to create opener runtime");
    let opener_handle = opener_runtime.handle().clone();

    // Set up the HTTP client for image loading (GPUI defaults to NullHttpClient).
    let http_client = Arc::new(ReqwestHttpClient::new());

    application()
        .with_http_client(http_client)
        .run(move |cx: &mut App| {
            // Editable-text bindings (backspace, undo, paste, arrows) for the
            // search palette's text input; scoped to the EditableText context.
            cx.bind_keys(
                gpui_ce_elements::editable_text::actions::default_bindings().as_keybindings(Some(
                    gpui_ce_elements::editable_text::actions::DEFAULT_INPUT_CONTEXT,
                )),
            );
            // Globals: theme, app state, and player engine, stored as entity-based globals.
            let theme = cx.new(|_| Theme::dark(Depth::Hard));
            cx.insert_global_by_type(theme);

            let app_state = cx.new(|_| AppState::default());
            cx.insert_global_by_type(app_state.clone());

            // Player engine — synchronous polling state machine, ticked by the drainer.
            // Lives outside gpui's entity/notify machinery (see app::engine) so the
            // hot tick never schedules a UI frame.
            app::engine::install(PlayerEngine::new());

            // One shared on-disk image cache for both the UI loader and the scan
            // worker, so a scan `put` clears the loader's negative-cache entries.
            let disk = impulse_server::ImageCache::open_default();
            let image_cache = app::image_cache::BoundedImageCache::entity(cx, disk.clone());

            // Separate hi-res cache for player-mode album art: its own disk dir
            // (`images-hi`) and its own smaller RAM budget, so 1200px sleeves never
            // compete with grid thumbnails for cache space. The worker holds the
            // same instance for pre-fetch writes; the Now Playing view scopes its
            // `img` to it.
            let hi_disk =
                impulse_server::ImageCache::open(impulse_server::ImageCache::hi_res_default_dir());
            let hi_image_cache =
                app::image_cache::BoundedImageCache::hires_entity(cx, hi_disk.clone());

            // Command channel is a tokio mpsc so the worker's loop can `recv().await`
            // and yield to the executor between commands — a blocking crossbeam recv
            // froze the current-thread runtime and starved the audio feeder (the
            // underrun bug). Results stay on a crossbeam channel, drained
            // non-blockingly by the UI's 16ms poller.
            let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
            let (result_tx, result_rx) = unbounded();

            // Credential store: the platform keyring (Keychain / Credential
            // Manager / Secret Service). Shared with the worker so it can save
            // the session after auth and clear it when the server rejects the
            // token. Degrades to a no-op when no keyring is reachable
            // (headless), so boot never blocks or fails on it.
            let credential_store: Arc<dyn impulse_server::CredentialStore> =
                Arc::new(impulse_server::FallbackCredentialStore::new(
                    Arc::new(impulse_server::KeyringCredentialStore::new()),
                    Arc::new(impulse_server::FileCredentialStore::new()),
                ));

            // Spawn the tokio worker thread.
            app::worker::spawn(
                cmd_rx,
                result_tx,
                disk,
                hi_disk,
                Arc::clone(&credential_store),
            );

            // Create controller (sent to views) and handler (drained every 16ms).
            let controller = Controller::new(cmd_tx);
            let mut handler = ResHandler::new(result_rx);

            // Boot priority: .env credentials (dev auto-login) win; otherwise
            // resume a stored session from the keyring (optimistic — show the
            // library now, validate the token lazily on the first API call);
            // otherwise fall through to the login form (default LoggedOut).
            if let (Ok(server), Ok(user), Ok(pass)) = (
                std::env::var("IMPULSE_SERVER"),
                std::env::var("IMPULSE_USERNAME"),
                std::env::var("IMPULSE_PASSWORD"),
            ) {
                eprintln!("[impulse] Auto-login from .env: {}", server);
                app_state.update(cx, |state, cx| {
                    state.auth_state = app::state::AuthState::LoggingIn;
                    cx.notify();
                });
                controller.authenticate(server, user, pass);
            } else if let Some(creds) = credential_store.load() {
                eprintln!(
                    "[impulse] Resuming stored session for {} @ {}",
                    creds.username, creds.server_url
                );
                app_state.update(cx, |state, cx| {
                    // Optimistic: show the library immediately. Pre-fill the
                    // login form so a later re-auth (e.g. after AuthLost)
                    // starts from the saved server/username, not blank fields.
                    state.auth_state = app::state::AuthState::LoggedIn;
                    state.login.server_url = creds.server_url.clone();
                    state.login.username = creds.username.clone();
                    cx.notify();
                });
                controller.resume_auth(creds.server_url, creds.token, creds.user_id);
            }

            // Periodically drain results and tick the player engine.
            // Uses GPUI's background executor timer (non-blocking, yields to the executor).
            let drainer_controller = controller.clone();
            cx.spawn(async move |cx: &mut gpui::AsyncApp| {
                // The client the installed opener wraps. Tracked (not just a
                // bool) so a re-auth after AuthLost — which produces a fresh
                // client — refreshes the opener instead of leaving it holding
                // the dead session's token.
                let mut opener_client: Option<Arc<impulse_server::JellyfinClient>> = None;
                // Start cold; each body update reports whether the next tick runs hot
                // (16 ms, playback/buffering live) or cold (1000 ms, idle). Folding the
                // cadence probe into the body halves the cross-thread round-trips per
                // tick versus a separate pre-timer `cx.update`.
                let mut hot = false;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(if hot {
                            16
                        } else {
                            1000
                        }))
                        .await;
                    hot = cx.update(|cx| {
                        use impulse_core::Track;
                        use impulse_player::{AudioReader, AudioSource, TickEvent};

                        let mut stream_ready: Vec<(Track, Box<dyn AudioReader>)> = Vec::new();
                        let mut prefetch_hi_res: Vec<String> = Vec::new();
                        let mut fetch_next: Option<Track> = None;
                        let mut client_for_opener = None;

                        // 1. Collect worker results WITHOUT touching the global; only
                        //    take the (auto-notifying) mutable borrow when non-empty.
                        let results = handler.poll();
                        if !results.is_empty() {
                            if let Some(mut state) = cx.try_mut_global::<AppState>() {
                                let (ready, prefetch) = handler.apply(results, &mut state);
                                stream_ready = ready;
                                prefetch_hi_res = prefetch;
                            }
                        }
                        // Fire any hi-res art pre-fetch the results asked for. The
                        // worker skips what is already on disk and dedupes in-flight
                        // URLs, so repeat triggers (queue shuffles etc.) are cheap.
                        if !prefetch_hi_res.is_empty() {
                            drainer_controller
                                .prefetch_hi_res(std::mem::take(&mut prefetch_hi_res));
                        }

                        // 2. Tick the engine — it lives outside gpui (app::engine), so
                        //    ticking never notifies and never schedules a frame. Only
                        //    tick while playback is live (or we just have audio to hand
                        //    it); idle ticks sample nothing.
                        let active = cx
                            .try_read_global::<AppState>()
                            .map(|s| s.current_track.is_some() || s.buffering)
                            .unwrap_or(false);

                        let tick = if active || !stream_ready.is_empty() {
                            app::engine::with(|engine| {
                                let event = engine.tick();
                                (
                                    event,
                                    engine.state(),
                                    engine.current_track().cloned(),
                                    engine.position(),
                                    engine.volume(),
                                )
                            })
                        } else {
                            None
                        };

                        // 3. Sync playback state into AppState. Sample it read-only and
                        //    compute what actually changed; take the (auto-notifying)
                        //    mutable borrow only when there is something to write. A
                        //    steady tick changes nothing but the position bucket, so the
                        //    UI stays quiet between those (250 ms granularity).
                        if let Some((event, pstate, track, pos, vol)) = tick {
                            let new_pstate: crate::app::events::PlaybackState = pstate.into();
                            let (pstate_changed, track_changed, pos_changed, vol_changed) = cx
                                .try_read_global::<AppState>()
                                .map(|s| {
                                    (
                                        s.playback_state != new_pstate,
                                        track.is_some()
                                            && s.current_track.as_ref() != track.as_ref(),
                                        pos.as_millis() as u64 / 250
                                            != s.position.as_millis() as u64 / 250,
                                        (s.volume - vol).abs() > 0.001,
                                    )
                                })
                                .unwrap_or((true, true, true, true));

                            let event_sync = matches!(
                                event,
                                TickEvent::Advanced(_)
                                    | TickEvent::Ended
                                    | TickEvent::OutputError(_)
                            );

                            if pstate_changed
                                || track_changed
                                || pos_changed
                                || vol_changed
                                || event_sync
                            {
                                if let Some(mut state) = cx.try_mut_global::<AppState>() {
                                    if state.playback_state != new_pstate {
                                        state.playback_state = new_pstate;
                                        state.dirty.playback_changed = true;
                                    }
                                    if let Some(trk) = &track {
                                        if state.current_track.as_ref() != Some(trk) {
                                            state.current_track = Some(trk.clone());
                                            state.dirty.track_changed = true;
                                        }
                                    }
                                    if pos.as_millis() as u64 / 250
                                        != state.position.as_millis() as u64 / 250
                                    {
                                        state.position = pos;
                                        state.dirty.position_changed = true;
                                    }
                                    if (state.volume - vol).abs() > 0.001 {
                                        state.volume = vol;
                                        state.dirty.volume_changed = true;
                                    }

                                    match event {
                                        TickEvent::Advanced(track) => {
                                            // Source ended; queue moved on — buffer next.
                                            state.buffering = true;
                                            fetch_next = Some(*track);
                                        }
                                        TickEvent::Ended => {
                                            if state.buffering {
                                                state.buffering = false;
                                            }
                                        }
                                        TickEvent::OutputError(msg) => {
                                            state.error_message = Some(msg);
                                            state.buffering = false;
                                        }
                                        _ => {}
                                    }

                                    if state.auth_state == crate::app::state::AuthState::LoggedIn
                                        && client_needs_opener(
                                            opener_client.as_ref(),
                                            state.client.as_ref(),
                                        )
                                    {
                                        client_for_opener = state.client.clone();
                                    }
                                }
                            }
                        }

                        // 4. Hand buffered audio to the engine (outside gpui).
                        for (_track, reader) in stream_ready {
                            app::engine::with(|engine| {
                                engine.play_source(AudioSource::Stream(reader))
                            });
                        }

                        // 5. Queue advanced: ask the worker to buffer the next track.
                        if let Some(track) = fetch_next {
                            let buffer_kb = cx
                                .try_read_global::<AppState>()
                                .map(|s| s.stream_buffer_kb)
                                .unwrap_or(1048);
                            drainer_controller.stream_track(track, buffer_kb);
                        }

                        // 6. Install/refresh the opener when the client changed
                        // (first login, or a fresh client after re-auth).
                        if let Some(client) = client_for_opener {
                            app::engine::with(|engine| {
                                let opener =
                                    JellyfinOpener::new(Arc::clone(&client), opener_handle.clone());
                                engine.set_opener(std::sync::Arc::new(opener));
                            });
                            opener_client = Some(client);
                        }

                        // Cadence for the next tick: hot while playback/buffering is
                        // live, cold otherwise. Read-only — never notifies.
                        cx.try_read_global::<AppState>()
                            .map(|s| s.current_track.is_some() || s.buffering)
                            .unwrap_or(false)
                    });
                }
            })
            .detach();

            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.0), px(760.0)),
                    cx,
                ))),
                app_id: Some(String::from("impulse")),
                focus: true,
                // A transparent titlebar (not `None`): GPUI only adds the
                // Resizable style-mask flag when a titlebar is present, so
                // `None` makes the window server reject every resize and
                // window managers (Hammerspoon) can only move it, never tile.
                titlebar: Some(TitlebarOptions {
                    title: Some("Impulse".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                is_resizable: true,
                window_decorations: Some(WindowDecorations::Client),
                window_min_size: Some(Size {
                    // 720 fits a half-screen column on the 1512pt built-in
                    // display (754px); 880 overflowed the right edge when tiled.
                    width: px(720.0),
                    height: px(560.0),
                }),
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                linux_window_background: LinuxWindowBackground::Opaque,
                ..Default::default()
            };

            cx.open_window(window_options, move |_window, cx| {
                cx.new(|cx| {
                    Shell::new(
                        controller,
                        app_state.clone(),
                        image_cache.clone(),
                        hi_image_cache.clone(),
                        cx,
                    )
                })
            })
            .expect("failed to open GPUI window");

            cx.activate(true);
        });
}
