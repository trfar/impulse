//! Tokio worker — handles commands from the UI on a dedicated async runtime.

use crate::app::events::{Command, Result};
use crate::app::{index_route, scan};
use crossbeam_channel::Sender;
use impulse_core::{HitKind, SearchHit, SourceId};
use impulse_index::LibraryIndex;
use impulse_sdk::SearchIndex;
use impulse_server::{
    ClientInfo, CredentialStore, JellyfinClient, JellyfinError, ReqwestNet, StoredCredentials,
};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread;

/// Concurrent hi-res downloads for the player-mode art pre-fetch. Smaller
/// than the scan's pre-warm (4): hi-res sleeves are multi-megabyte originals
/// and the queue look-ahead is short (current + a few next), so a couple of
/// parallel fetches land the current sleeve fastest without competing with
/// playback streaming for bandwidth.
const HI_RES_CONCURRENCY: usize = 2;

/// Open the local library index for this worker. `IMPULSE_INDEX_PATH`
/// overrides the default location (used by tests and smoke runs); failing to
/// open simply leaves the app in server-only mode.
fn open_index() -> Option<LibraryIndex> {
    let opened = match std::env::var("IMPULSE_INDEX_PATH") {
        Ok(path) => LibraryIndex::open(path),
        Err(_) => LibraryIndex::open_default(),
    };
    match opened {
        Ok(idx) => Some(idx),
        Err(e) => {
            eprintln!("[impulse] library index unavailable ({e}); server-only mode");
            None
        }
    }
}

/// Spawn the tokio worker thread.
/// Returns senders for commands and results. `disk` is the shared on-disk image
/// cache; the same instance is held by the UI's `BoundedImageCache`, so a scan
/// `put` here clears the loader's negative-cache entries there. `store` persists
/// the session after password auth and is cleared when the server rejects the
/// token (401/403 → [`Result::AuthLost`]).
pub fn spawn(
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
    result_tx: Sender<Result>,
    disk: impulse_server::ImageCache,
    hi_disk: impulse_server::ImageCache,
    store: Arc<dyn CredentialStore>,
) {
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to create tokio runtime");

        runtime.block_on(async move {
            let mut client: Option<Arc<JellyfinClient>> = None;
            // Hi-res pre-fetch in-flight dedupe: album art URLs currently being
            // downloaded for the hi-res cache. Shared with the spawned fetch
            // task so it can clear its entries when done. Same-URL requests
            // that arrive while a fetch is in flight are dropped (the bytes are
            // already on their way), so queue shuffles that re-request the same
            // sleeves never stack duplicate downloads.
            let hi_in_flight: Arc<Mutex<HashSet<String>>> = Arc::default();
            // Local index: browse data is served from here once a scan has
            // marked it authoritative; every command falls back to the server.
            // Shared with background scan tasks (mutex held only synchronously).
            let index: Option<Arc<Mutex<LibraryIndex>>> =
                open_index().map(|i| Arc::new(Mutex::new(i)));
            // Local search index, built lazily from the SQLite index and
            // rebuilt when the source changes or a scan re-marks it synced.
            // `search_built` records (source, synced-meta value) at build
            // time so a finished scan invalidates it without extra plumbing.
            let mut search_index: Option<SearchIndex> = None;
            let mut search_built: Option<(SourceId, Option<String>)> = None;
            // Tracks from server-side fallback searches, keyed by id, so
            // their hits can still be opened without a local index row.
            let mut fallback_tracks: std::collections::HashMap<String, impulse_core::Track> =
                std::collections::HashMap::new();

            // Command loop. `recv().await` yields to the executor while waiting,
            // so spawned tasks — the audio feeder, background scans — keep being
            // polled between commands. A blocking crossbeam `recv()` here froze
            // the current-thread runtime and starved them: the feeder was never
            // polled to refill the `StreamBuffer`, so playback stopped right after
            // the warmup buffer with a cpal "buffer underrun or overrun" error.
            // `recv()` yields `None` once every command sender is dropped — that ends the loop.
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    Command::Authenticate {
                        server_url,
                        username,
                        password,
                    } => {
                        let result = handle_auth(
                            server_url,
                            username,
                            password,
                            &mut client,
                            index.as_deref(),
                            &store,
                        )
                        .await;
                        // Auto-scan: refresh the index in the background
                        // unless a recent scan already did (cooldown).
                        if let (Some(idx), Result::AuthOk { client }) = (&index, &result) {
                            let source = client.source().clone();
                            let due = idx
                                .lock()
                                .map(|i| {
                                    index_route::scan_due(&i, &source, index_route::now_secs())
                                })
                                .unwrap_or(false);
                            if due {
                                let (idx, client) = (Arc::clone(idx), Arc::clone(client));
                                let tx = result_tx.clone();
                                let disk = disk.clone();
                                spawn_scan(client, idx, source, false, tx, disk);
                            }
                        }
                        let _ = result_tx.send(result);
                    }

                    Command::ResumeAuth {
                        server_url,
                        token,
                        user_id,
                    } => {
                        // Rebuild the client around the stored token — no
                        // network I/O here. The session validates lazily: the
                        // first real API call surfaces a dead token as
                        // `Result::AuthLost` via [`classify_err`].
                        let net = match ReqwestNet::new() {
                            Ok(n) => Arc::new(n),
                            Err(e) => {
                                let _ = result_tx.send(Result::Err {
                                    error: format!("Failed to create network client: {}", e),
                                });
                                continue;
                            }
                        };
                        let source = SourceId::jellyfin(&server_url);
                        let new_client = JellyfinClient::new(
                            server_url,
                            source.clone(),
                            net,
                            ClientInfo::default(),
                        )
                        .with_token(token);
                        let new_client = match user_id {
                            Some(uid) => new_client.with_user_id(uid),
                            None => new_client,
                        };
                        let client_arc = Arc::new(new_client);
                        client = Some(client_arc.clone());
                        // Mirror `handle_auth`: the index may only serve the
                        // source we last authenticated against.
                        if let Some(m) = &index {
                            if let Ok(idx) = m.lock() {
                                index_route::remember_source(&idx, &source);
                            }
                        }
                        // Mirror `handle_auth`: a resumed session must also
                        // (re)scan — without this, a fresh machine that only
                        // ever resumes a stored token never pre-warms the
                        // index or artwork cache (the render path is
                        // disk-only, so covers stay placeholders forever).
                        if let Some(idx) = &index {
                            let due = idx
                                .lock()
                                .map(|i| {
                                    index_route::scan_due(&i, &source, index_route::now_secs())
                                })
                                .unwrap_or(false);
                            if due {
                                let (idx, client) = (Arc::clone(idx), Arc::clone(&client_arc));
                                let tx = result_tx.clone();
                                let disk = disk.clone();
                                spawn_scan(client, idx, source, false, tx, disk);
                            }
                        }
                        let _ = result_tx.send(Result::AuthOk { client: client_arc });
                    }

                    Command::LoadLibraries => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx)
                                .and_then(|src| index_route::serve_libraries(&idx, &src))
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.libraries().await {
                                Ok(libs) => {
                                    let _ =
                                        result_tx.send(Result::LibrariesLoaded { libraries: libs });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadAlbums {
                        library_id,
                        offset,
                        limit,
                    } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).and_then(|src| {
                                index_route::serve_albums(&idx, &src, &library_id, offset, limit)
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.albums_with_total(&library_id, offset, limit).await {
                                Ok((albums, total)) => {
                                    let _ = result_tx.send(Result::AlbumsLoaded { albums, total });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadMoreAlbums {
                        library_id,
                        offset,
                        limit,
                    } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).map(|src| {
                                index_route::serve_more_albums(
                                    &idx,
                                    &src,
                                    &library_id,
                                    offset,
                                    limit,
                                )
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.albums(&library_id, offset, limit).await {
                                Ok(albums) => {
                                    let _ = result_tx.send(Result::AlbumsAppended { albums });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadArtists { offset, limit } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).and_then(|src| {
                                index_route::serve_artists(&idx, &src, offset, limit)
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.artists_with_total(offset, limit).await {
                                Ok((artists, total)) => {
                                    let _ =
                                        result_tx.send(Result::ArtistsLoaded { artists, total });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadMoreArtists { offset, limit } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).map(|src| {
                                index_route::serve_more_artists(&idx, &src, offset, limit)
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.artists(offset, limit).await {
                                Ok(artists) => {
                                    let _ = result_tx.send(Result::ArtistsAppended { artists });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadAlbumTracks { album_id } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).and_then(|src| {
                                index_route::serve_album_tracks(&idx, &src, &album_id)
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.album_tracks(&album_id).await {
                                Ok(tracks) => {
                                    let _ = result_tx
                                        .send(Result::AlbumTracksLoaded { album_id, tracks });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadArtistAlbums { artist_id } => {
                        // No index equivalent: the index does not persist
                        // album-artist ids, so artist→album linkage is a
                        // server query (albumArtistIds), not a local filter.
                        if let Some(c) = client.clone() {
                            match c.artist_albums(&artist_id, 100).await {
                                Ok(albums) => {
                                    let _ = result_tx
                                        .send(Result::ArtistAlbumsLoaded { artist_id, albums });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadLibraryTracks {
                        library_id,
                        offset,
                        limit,
                    } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).and_then(|src| {
                                index_route::serve_library_tracks(
                                    &idx,
                                    &src,
                                    &library_id,
                                    offset,
                                    limit,
                                )
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.tracks_with_total(&library_id, offset, limit).await {
                                Ok((tracks, total)) => {
                                    let _ = result_tx.send(Result::TracksLoaded { tracks, total });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::LoadMoreTracks {
                        library_id,
                        offset,
                        limit,
                    } => {
                        let served = index.as_ref().and_then(|m| {
                            let idx = m.lock().ok()?;
                            index_route::index_source(&idx).map(|src| {
                                index_route::serve_more_library_tracks(
                                    &idx,
                                    &src,
                                    &library_id,
                                    offset,
                                    limit,
                                )
                            })
                        });
                        if let Some(result) = served {
                            let _ = result_tx.send(result);
                        } else if let Some(c) = client.clone() {
                            match c.tracks(&library_id, offset, limit).await {
                                Ok(tracks) => {
                                    let _ = result_tx.send(Result::TracksAppended { tracks });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        }
                    }

                    Command::Search { query, generation } => {
                        // Local fuzzy search over the SQLite-backed index when
                        // it has rows; server search (tracks only) otherwise.
                        let mut local_hits: Option<Vec<SearchHit>> = None;
                        if let (Some(c), Some(idx)) = (client.clone(), index.as_ref()) {
                            let source = c.source().clone();
                            let synced = idx.lock().ok().and_then(|i| {
                                i.get_meta(&index_route::synced_key(&source)).ok().flatten()
                            });
                            let stale =
                                search_built.as_ref() != Some(&(source.clone(), synced.clone()));
                            if stale {
                                search_index = build_search_index(idx, &source);
                                search_built = Some((source.clone(), synced));
                            }
                            if let Some(idx_search) = search_index.as_mut() {
                                if !idx_search.is_empty() {
                                    local_hits = Some(idx_search.search(&query, 20));
                                }
                            }
                        }
                        if let Some(hits) = local_hits {
                            let _ = result_tx.send(Result::SearchHits { hits, generation });
                        } else if let Some(c) = client.clone() {
                            match c.search(&query, 0, 50).await {
                                Ok(tracks) => {
                                    let hits = tracks
                                        .iter()
                                        .map(|t| {
                                            fallback_tracks
                                                .insert(t.id.as_str().to_string(), t.clone());
                                            SearchHit {
                                                kind: HitKind::Track,
                                                id: t.id.clone(),
                                                title: t.title.clone(),
                                                subtitle: format!("{} — {}", t.artist, t.album),
                                                score: 0,
                                            }
                                        })
                                        .collect();
                                    let _ = result_tx.send(Result::SearchHits { hits, generation });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(classify_err(&mut client, &store, e));
                                }
                            }
                        } else {
                            let _ = result_tx.send(Result::Err {
                                error: "Not authenticated".to_string(),
                            });
                        }
                    }

                    Command::OpenSearchHit { kind, id } => {
                        let source = client.as_ref().map(|c| c.source().clone());
                        let resolved = match (source, index.as_ref()) {
                            (Some(source), Some(idx)) => idx.lock().ok().and_then(|i| match kind {
                                HitKind::Album => i
                                    .album_by_id(&source, &id)
                                    .ok()
                                    .flatten()
                                    .map(|a| Result::OpenAlbum { album: a }),
                                HitKind::Artist => i
                                    .artist_by_id(&source, &id)
                                    .ok()
                                    .flatten()
                                    .map(|a| Result::OpenArtist { artist: a }),
                                HitKind::Track => i
                                    .track_by_id(&source, &id)
                                    .ok()
                                    .flatten()
                                    .map(|t| Result::PlaySearchTrack { track: t }),
                            }),
                            _ => None,
                        };
                        let resolved = resolved.or_else(|| {
                            (kind == HitKind::Track)
                                .then(|| fallback_tracks.get(&id).cloned())
                                .flatten()
                                .map(|t| Result::PlaySearchTrack { track: t })
                        });
                        match resolved {
                            Some(result) => {
                                let _ = result_tx.send(result);
                            }
                            None => {
                                let _ = result_tx.send(Result::Err {
                                    error: "Search result unavailable".to_string(),
                                });
                            }
                        }
                    }

                    Command::Scan { full } => match (index.as_ref(), client.as_ref()) {
                        (Some(idx), Some(c)) => {
                            let source = c.source().clone();
                            let (idx, client) = (Arc::clone(idx), Arc::clone(c));
                            let tx = result_tx.clone();
                            let disk = disk.clone();
                            spawn_scan(client, idx, source, full, tx, disk);
                        }
                        _ => {
                            let _ = result_tx.send(Result::Err {
                                error: "Scan requires authentication".to_string(),
                            });
                        }
                    },

                    Command::PrefetchHiRes { urls } => {
                        // Disk-first + in-flight dedupe, then a
                        // chunked background fetch into the hi-res
                        // cache. Never blocks the command loop: the
                        // fetches run as a task on this runtime, so
                        // playback and browsing keep their ticks.
                        if let Some(ref c) = client {
                            let todo: Vec<String> = {
                                let mut inflight = hi_in_flight.lock().unwrap();
                                urls.into_iter()
                                    .filter(|u| {
                                        !hi_disk.contains_url(u) && inflight.insert(u.clone())
                                    })
                                    .collect()
                            };
                            if !todo.is_empty() {
                                let client = Arc::clone(c);
                                let hi_disk = hi_disk.clone();
                                let inflight = Arc::clone(&hi_in_flight);
                                let tx = result_tx.clone();
                                let todo_for_task = todo.clone();
                                tokio::spawn(async move {
                                    let mut fetched = 0u32;
                                    for chunk in todo.chunks(HI_RES_CONCURRENCY) {
                                        let futs =
                                            chunk.iter().map(|url| {
                                                let client = Arc::clone(&client);
                                                let hi_disk = hi_disk.clone();
                                                let url = url.clone();
                                                async move {
                                                    scan::fetch_one(&client, &hi_disk, &url).await
                                                }
                                            });
                                        for n in futures::future::join_all(futs).await {
                                            fetched += n;
                                        }
                                    }
                                    if let Ok(mut s) = inflight.lock() {
                                        for url in &todo_for_task {
                                            s.remove(url);
                                        }
                                    }
                                    if fetched > 0 {
                                        let _ = tx.send(Result::HiResArtReady { fetched });
                                    }
                                });
                            }
                        }
                    }

                    Command::StreamTrack { track, buffer_kb } => {
                        if let Some(ref c) = client {
                            match stream_track(Arc::clone(c), *track, buffer_kb).await {
                                Ok((track, reader)) => {
                                    let _ = result_tx.send(Result::StreamReady {
                                        track: Box::new(track),
                                        reader,
                                    });
                                }
                                Err(e) => {
                                    let _ = result_tx.send(Result::Err {
                                        error: format!("{}: {}", "Stream failed", e),
                                    });
                                }
                            }
                        } else {
                            let _ = result_tx.send(Result::Err {
                                error: "Not authenticated".to_string(),
                            });
                        }
                    }
                }
            }
        });
    });
}

/// Build the in-memory fuzzy search index from the local SQLite index.
/// Returns `None` when the index is empty or unreadable (caller falls back
/// to a server search). The mutex is held only for the synchronous reads.
fn build_search_index(index: &Arc<Mutex<LibraryIndex>>, source: &SourceId) -> Option<SearchIndex> {
    let guard = index.lock().ok()?;
    let mut search = SearchIndex::new();
    for album in guard.all_albums(source).ok()? {
        search.add_album(&album);
    }
    for artist in guard.all_artists(source).ok()? {
        search.add_artist(&artist);
    }
    for track in guard.all_tracks(source).ok()? {
        search.add_track(&track);
    }
    if search.is_empty() {
        None
    } else {
        Some(search)
    }
}

/// Run a library scan on its own dedicated thread + tokio runtime. The scan
/// interleaves heavy synchronous SQLite upserts and disk writes with network
/// calls; on the worker's current-thread runtime those synchronous parts block
/// the executor and starve the audio feeder (the underrun bug). A dedicated
/// runtime isolates the scan so playback keeps ticking during a library sync.
fn spawn_scan(
    client: Arc<JellyfinClient>,
    index: Arc<Mutex<LibraryIndex>>,
    source: SourceId,
    full: bool,
    result_tx: Sender<Result>,
    disk: impulse_server::ImageCache,
) {
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to create scan runtime");
        runtime.block_on(scan::run_scan(client, index, source, full, result_tx, disk));
    });
}

/// Open a Jellyfin stream, warm the buffer so the decoder's format probe is
/// served from memory, then hand back a reader plus a spawned feeder task that
/// keeps the buffer topped up with backpressure. Mirrors the flow proven in
/// the original prototype.
async fn stream_track(
    client: Arc<JellyfinClient>,
    track: impulse_core::Track,
    buffer_kb: u32,
) -> std::result::Result<(impulse_core::Track, Box<dyn impulse_player::AudioReader>), String> {
    use futures::StreamExt;
    use impulse_player::{ChunkReader, StreamBuffer};

    /// Bytes buffered before playback starts; the decoder probe reads a few
    /// KB eagerly on the caller's thread inside `play_source`.
    const WARMUP_BYTES: usize = 256 * 1024;
    /// How often the feeder re-checks backpressure while the buffer is full.
    const BACKPRESSURE_POLL: std::time::Duration = std::time::Duration::from_millis(20);
    /// Attempts to reopen a stream that died mid-track before declaring it
    /// fatal. The first attempt is immediate (a transient TCP reset often
    /// reconnects right away), then 200/400/800 ms backoff — ~1.4 s total,
    /// short enough that a genuinely dead server fails fast with a clear
    /// error instead of hanging playback.
    const RESUME_ATTEMPTS: u32 = 4;
    /// First resume backoff; doubles per attempt after the immediate one.
    const RESUME_BACKOFF: std::time::Duration = std::time::Duration::from_millis(200);

    let url = client.stream_url(track.id.as_str());
    let high_water = (buffer_kb as usize) * 1024;
    let mut stream = client
        .stream_chunks(&url)
        .await
        .map_err(|e| format!("{}: {}", track.title, e))?;

    let buf = Arc::new(StreamBuffer::new());

    // Warmup: fill enough for the probe + a few seconds of audio before
    // signalling readiness. `None` mid-warmup means a very small file finished
    // entirely within the warmup — fine, the reader sees EOF. `delivered`
    // counts every byte the server has sent (warmup included) so a mid-stream
    // drop can resume from the exact offset instead of replaying or skipping.
    let warmup_target = high_water.min(WARMUP_BYTES);
    let mut delivered: u64 = 0;
    while buf.buffered_bytes() < warmup_target {
        match stream.next().await {
            Some(Ok(chunk)) => {
                delivered += chunk.len() as u64;
                buf.push(chunk.to_vec());
            }
            Some(Err(e)) => return Err(format!("{}: {}", track.title, e)),
            None => break,
        }
    }

    let reader = ChunkReader::new(Arc::clone(&buf));

    // Continuation: keep the buffer fed until the stream ends. If the reader
    // is dropped (track skipped/stopped) the Arc count falls to 1 and this
    // task exits, releasing the connection.
    let feeder_buf = Arc::clone(&buf);
    let feeder_client = Arc::clone(&client);
    let feeder_url = url;
    let feeder_title = track.title.clone();
    tokio::spawn(async move {
        let mut fatal: Option<String> = None;
        'feed: while Arc::strong_count(&feeder_buf) > 1 {
            while feeder_buf.buffered_bytes() >= high_water && Arc::strong_count(&feeder_buf) > 1 {
                tokio::time::sleep(BACKPRESSURE_POLL).await;
            }
            if Arc::strong_count(&feeder_buf) <= 1 {
                break;
            }
            match stream.next().await {
                Some(Ok(chunk)) => {
                    delivered += chunk.len() as u64;
                    feeder_buf.push(chunk.to_vec());
                }
                Some(Err(e)) => {
                    // Transient network drop: reopen the stream resuming from
                    // the last byte the server delivered. Jellyfin's direct
                    // stream honours Range, so the resume is byte-exact and
                    // the buffer keeps playing throughout — the track
                    // continues seamlessly instead of being skipped.
                    let mut resumed = false;
                    for attempt in 0..RESUME_ATTEMPTS {
                        if Arc::strong_count(&feeder_buf) <= 1 {
                            break 'feed;
                        }
                        if attempt > 0 {
                            tokio::time::sleep(RESUME_BACKOFF * 2u32.pow(attempt - 1)).await;
                            if Arc::strong_count(&feeder_buf) <= 1 {
                                break 'feed;
                            }
                        }
                        match feeder_client
                            .stream_chunks_from(&feeder_url, delivered)
                            .await
                        {
                            Ok(next) => {
                                stream = next;
                                resumed = true;
                                break;
                            }
                            Err(_) => continue,
                        }
                    }
                    if !resumed {
                        // Retries exhausted: this is a fatal stream failure,
                        // not end-of-track. Latch it into the engine below so
                        // playback stops with an error instead of silently
                        // advancing the queue.
                        fatal = Some(format!(
                            "{}: stream lost after {} bytes: {}",
                            feeder_title, delivered, e
                        ));
                        break;
                    }
                }
                // Clean EOF: the track finished normally. Closing lets the
                // source end and the queue advance via `tick`.
                None => break,
            }
        }
        // A fatal stream error must stop playback, not advance the queue:
        // latch it into the engine *before* closing so the next tick surfaces
        // OutputError instead of treating the drained buffer as end-of-track
        // (the spontaneous-skip bug). Only latch while this feeder's reader
        // is still alive: a stale feeder whose track was already skipped or
        // stopped must not kill the new playback.
        if let Some(msg) = fatal {
            if Arc::strong_count(&feeder_buf) > 1 {
                crate::app::engine::with(|engine| engine.report_stream_error(msg));
            }
        }
        feeder_buf.close();
    });

    Ok((track, Box::new(reader)))
}

/// Classify a client error from an authenticated call. A 401/403 means the
/// session token was rejected: the stored credential is dead, so clear it,
/// drop the client, and surface [`Result::AuthLost`] — the UI falls back to
/// the login form (this is how a lazily-resumed session validates). Every
/// other error is a generic toast, keeping the previous `{:?}` formatting.
fn classify_err(
    client: &mut Option<Arc<JellyfinClient>>,
    store: &Arc<dyn CredentialStore>,
    e: JellyfinError,
) -> Result {
    match e {
        JellyfinError::Unauthorized(msg) => {
            store.clear();
            *client = None;
            Result::AuthLost {
                error: format!("Session expired ({msg}) — sign in again"),
            }
        }
        other => Result::Err {
            error: format!("{other:?}"),
        },
    }
}

/// Handle authentication.
async fn handle_auth(
    server_url: String,
    username: String,
    password: String,
    client: &mut Option<Arc<JellyfinClient>>,
    index: Option<&Mutex<LibraryIndex>>,
    store: &Arc<dyn CredentialStore>,
) -> Result {
    // Create the network layer.
    let net = match ReqwestNet::new() {
        Ok(n) => Arc::new(n),
        Err(e) => {
            return Result::AuthErr {
                error: format!("Failed to create network client: {}", e),
            };
        }
    };

    // Create the Jellyfin client.
    let source = SourceId::jellyfin(&server_url);
    let client_info = ClientInfo::default();
    let mut new_client = JellyfinClient::new(server_url.clone(), source.clone(), net, client_info);

    // Authenticate.
    match new_client.authenticate(&username, &password).await {
        Ok(()) => {
            // Wrap in Arc and store for future commands.
            let client_arc = Arc::new(new_client);
            *client = Some(client_arc.clone());
            // Persist the session so the next launch resumes without a
            // password (best effort: a failure only costs the next launch its
            // shortcut — this session is unaffected).
            if let Some(token) = client_arc.token() {
                let creds = StoredCredentials {
                    server_url: client_arc.server_url().to_string(),
                    username,
                    token: token.to_string(),
                    user_id: client_arc.user_id().map(str::to_string),
                };
                if let Err(e) = store.save(&creds) {
                    eprintln!("[impulse] failed to persist session: {e}");
                }
            }
            // Remember which server's data the index may serve. Authority is
            // only granted once a scan marks the source synced; authenticating
            // against a different server flips last_source and revokes it
            // until that server's scan completes.
            if let Some(m) = index {
                if let Ok(idx) = m.lock() {
                    index_route::remember_source(&idx, &source);
                }
            }
            Result::AuthOk { client: client_arc }
        }
        Err(e) => Result::AuthErr {
            error: format!("Authentication failed: {}", e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impulse_server::{ChunkStream, MemoryCredentialStore, Net, NetError, Reply, Request};
    use std::future::Future;
    use std::pin::Pin;

    /// A `Net` that always fails: `classify_err` never touches the network,
    /// but building a real `JellyfinClient` requires one.
    struct UnreachableNet;

    impl Net for UnreachableNet {
        fn send(
            &self,
            _: Request,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<Reply, NetError>> + Send + '_>>
        {
            Box::pin(std::future::ready(Err(NetError::Transport(
                "unreachable".into(),
            ))))
        }

        fn stream(
            &self,
            _: Request,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<ChunkStream, NetError>> + Send + '_>>
        {
            Box::pin(std::future::ready(Err(NetError::Transport(
                "unreachable".into(),
            ))))
        }
    }

    fn sample_creds() -> StoredCredentials {
        StoredCredentials {
            server_url: "http://server".into(),
            username: "alice".into(),
            token: "tok".into(),
            user_id: Some("uid".into()),
        }
    }

    fn make_client() -> Arc<JellyfinClient> {
        Arc::new(JellyfinClient::new(
            "http://server".to_string(),
            SourceId::jellyfin("http://server"),
            Arc::new(UnreachableNet),
            ClientInfo::default(),
        ))
    }

    /// A rejected token (401/403 → `Unauthorized`) is how a lazily-resumed
    /// session dies: the stored credential must be cleared, the client
    /// dropped, and `AuthLost` surfaced so the UI falls back to the login
    /// form.
    #[test]
    fn classify_err_unauthorized_clears_session() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
        store.save(&sample_creds()).unwrap();
        let mut client = Some(make_client());

        let result = classify_err(
            &mut client,
            &store,
            JellyfinError::Unauthorized("401".into()),
        );

        assert!(matches!(result, Result::AuthLost { .. }));
        assert!(store.load().is_none(), "stored session must be cleared");
        assert!(client.is_none(), "client must be dropped");
    }

    /// Every other error is a transient/generic failure: the session must
    /// survive so the next call can retry against the same token.
    #[test]
    fn classify_err_other_errors_keep_session() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
        store.save(&sample_creds()).unwrap();
        let client = make_client();
        let mut client_opt = Some(client.clone());

        let result = classify_err(
            &mut client_opt,
            &store,
            JellyfinError::Status {
                status: 500,
                body: "boom".into(),
            },
        );

        assert!(matches!(result, Result::Err { .. }));
        assert!(
            store.load().is_some(),
            "non-auth errors must not clear the session"
        );
        assert!(
            Arc::ptr_eq(client_opt.as_ref().unwrap(), &client),
            "client must be preserved"
        );
    }
}
