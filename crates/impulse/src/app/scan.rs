//! Background library scan — the single writer that keeps the local index
//! fresh so startup and browsing never need the server (see
//! [`crate::app::index_route`]).
//!
//! One scan per source at a time, running as a task on the worker's tokio
//! runtime: walk libraries → albums → artists → tracks page by page, upserting
//! everything into the [`LibraryIndex`] (idempotent, so re-scanning is safe),
//! then pre-warm artwork bytes into the on-disk image cache under the exact
//! keys the UI loader reads. Only when the whole walk succeeds is the source
//! marked synced — until then the UI keeps falling back to the server.
//!
//! The index mutex is held only inside synchronous blocks; no lock is ever
//! held across an `.await`, so UI reads on the worker thread never stall on a
//! scan in progress.
//!
//! Incremental notes: upserts make re-scans cheap on the index side, but the
//! walk itself re-pages the server each time — Jellyfin exposes no reliable
//! change feed through the current DTO subset, so "incremental" here means
//! cooldown-gated (never more than one walk per source per cooldown window)
//! plus idempotent upserts. Deletions are only reconciled by a `full` scan,
//! which clears the source's rows first.

use crate::app::events::Result;
use crate::app::index_route;
use crossbeam_channel::Sender;
use impulse_core::{ItemId, SourceId};
use impulse_index::LibraryIndex;
use impulse_server::JellyfinClient;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Page size for walk requests (matches the UI's page size).
const PAGE: u32 = 100;
/// Concurrent image downloads during the pre-warm phase.
const IMAGE_CONCURRENCY: usize = 4;

/// Runs a full scan walk for `source`. See the module docs.
pub async fn run_scan(
    client: Arc<JellyfinClient>,
    index: Arc<Mutex<LibraryIndex>>,
    source: SourceId,
    full: bool,
    result_tx: Sender<Result>,
    disk: impulse_server::ImageCache,
) {
    let mut image_urls: Vec<String> = Vec::new();
    // Artist ids seen as an album's album artist during the walk; reconciled
    // into artists.has_albums at the end (see phase 6).
    let mut tied_artist_ids: HashSet<ItemId> = HashSet::new();

    if full && with_index(&index, |idx| idx.clear_source(&source).is_err()).unwrap_or(true) {
        let _ = result_tx.send(Result::Err {
            error: "scan: failed to clear index".to_string(),
        });
        return;
    }

    // Phase 1 — libraries.
    let libs = match client.libraries().await {
        Ok(libs) => libs,
        Err(e) => return fail(&result_tx, format!("scan: libraries: {e:?}")),
    };
    with_index(&index, |idx| {
        for lib in &libs {
            let _ = idx.upsert_library(&source, lib);
        }
    });

    let mut done = 0u32;
    let mut total = 0u32;
    let progress = |done: u32, total: u32, tx: &Sender<Result>| {
        let _ = tx.send(Result::ScanProgress { done, total });
    };

    // Phase 2 — albums, per library, page by page.
    for lib in &libs {
        let (first, lib_total) = match client.albums_with_total(lib.id.as_str(), 0, PAGE).await {
            Ok(x) => x,
            Err(_) => continue,
        };
        total = total.saturating_add(lib_total);
        let mut page = first;
        let mut offset = PAGE;
        loop {
            if page.is_empty() {
                break;
            }
            with_index(&index, |idx| {
                let _ = idx.upsert_albums(&source, &page, Some(lib.id.as_str()));
            });
            for album in &page {
                tied_artist_ids.extend(album.artist_ids.iter().cloned());
                if let Some(url) = &album.image_url {
                    image_urls.push(url.clone());
                }
            }
            done += page.len() as u32;
            progress(done, total, &result_tx);
            if offset >= lib_total {
                break;
            }
            match client.albums(lib.id.as_str(), offset, PAGE).await {
                Ok(next) => page = next,
                Err(_) => break,
            }
            offset += PAGE;
        }
    }

    // Phase 3 — artists.
    {
        let (first, art_total) = client.artists_with_total(0, PAGE).await.unwrap_or_default();
        total = total.saturating_add(art_total);
        let mut page = first;
        let mut offset = PAGE;
        loop {
            if page.is_empty() {
                break;
            }
            with_index(&index, |idx| {
                let _ = idx.upsert_artists(&source, &page);
            });
            for artist in &page {
                if let Some(url) = &artist.image_url {
                    image_urls.push(url.clone());
                }
            }
            done += page.len() as u32;
            progress(done, total, &result_tx);
            if offset >= art_total {
                break;
            }
            match client.artists(offset, PAGE).await {
                Ok(next) => page = next,
                Err(_) => break,
            }
            offset += PAGE;
        }
    }

    // Phase 4 — tracks, per library, page by page (bulk upsert per page).
    for lib in &libs {
        let (first, lib_total) = match client.tracks_with_total(lib.id.as_str(), 0, PAGE).await {
            Ok(x) => x,
            Err(_) => continue,
        };
        total = total.saturating_add(lib_total);
        let mut page = first;
        let mut offset = PAGE;
        loop {
            if page.is_empty() {
                break;
            }
            with_index(&index, |idx| {
                let _ = idx.upsert_tracks(&source, &page);
            });
            for track in &page {
                if let Some(url) = &track.image_url {
                    image_urls.push(url.clone());
                }
            }
            done += page.len() as u32;
            progress(done, total, &result_tx);
            if offset >= lib_total {
                break;
            }
            match client.tracks(lib.id.as_str(), offset, PAGE).await {
                Ok(next) => page = next,
                Err(_) => break,
            }
            offset += PAGE;
        }
    }

    // Phase 5 — pre-warm artwork: fetch only what is not on disk yet, so a
    // second scan costs nothing here. Same disk keys the UI loader uses.
    let mut seen = HashSet::new();
    image_urls.retain(|u| seen.insert(u.clone()));
    let todo: Vec<String> = image_urls
        .into_iter()
        .filter(|u| !disk.contains_url(u))
        .collect();
    for chunk in todo.chunks(IMAGE_CONCURRENCY) {
        let futs = chunk.iter().map(|url| {
            let client = Arc::clone(&client);
            let disk = disk.clone();
            let url = url.clone();
            async move { fetch_one(&client, &disk, &url).await }
        });
        futures::future::join_all(futs).await;
        done += chunk.len() as u32;
        progress(done, total, &result_tx);
    }

    // Phase 6 — reconcile artist→album ties, then only a fully successful
    // walk makes the index authoritative. Artists without any album tied to
    // them (festival lineup combos, compilation credits) are flagged off and
    // disappear from the artists page.
    with_index(&index, |idx| {
        let tied: Vec<ItemId> = tied_artist_ids.into_iter().collect();
        let _ = idx.set_artist_album_presence(&source, &tied);
        let _ = idx.set_meta(&index_route::ties_key(&source), "1");
        // Tracks have now been upserted with their server-reported gains;
        // mark the backfill done so scan_due stops forcing a rescan.
        let _ = idx.set_meta(&index_route::gains_key(&source), "1");
        let _ = idx.set_meta(
            &index_route::last_scan_key(&source),
            &index_route::now_secs().to_string(),
        );
        index_route::mark_synced(idx, &source);
    });

    let _ = result_tx.send(Result::ScanDone);
}

/// Fetch one image and persist it under the shared disk key. Returns 1 when
/// bytes were stored, 0 otherwise (fetch failed or empty).
///
/// Shared with the worker's hi-res pre-fetch path so both writers use the
/// same disk-first, best-effort semantics.
pub async fn fetch_one(
    client: &JellyfinClient,
    disk: &impulse_server::ImageCache,
    url: &str,
) -> u32 {
    match client.fetch_url(url).await {
        Ok(bytes) if !bytes.is_empty() => {
            disk.put(&impulse_server::ImageCache::key_for_url(url), &bytes);
            1
        }
        _ => 0,
    }
}

fn with_index<T>(index: &Mutex<LibraryIndex>, f: impl FnOnce(&LibraryIndex) -> T) -> Option<T> {
    index.lock().ok().map(|idx| f(&idx))
}

fn fail(result_tx: &Sender<Result>, error: String) {
    let _ = result_tx.send(Result::Err { error });
}
