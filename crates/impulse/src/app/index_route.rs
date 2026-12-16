//! Index-first routing — serves library browse data from the local SQLite
//! index instead of the Jellyfin server.
//!
//! The index is authoritative for a source only when a completed scan has
//! marked it: the `last_source` meta names the current server and a
//! `synced:<source>` meta (written by the scan worker, see P3) proves a full
//! pass landed. When the index isn't authoritative — first run, unscanned or
//! switched server — every helper returns `None` and the worker falls through
//! to the live client exactly as before, so startup and browsing make zero
//! server requests once a scan has completed.
//!
//! Initial loads additionally refuse to serve *empty* results (the safety
//! valve for libraries the scan hasn't seen yet): `None` there also means
//! "fall back to the server". Append loads (infinite scroll) always answer
//! from the index once it's authoritative — an empty page simply ends the
//! list — so scrolling never touches the network.

use crate::app::events::Result;
use impulse_core::SourceId;
use impulse_index::LibraryIndex;

/// Meta key naming the server whose data the index currently holds.
pub const META_LAST_SOURCE: &str = "last_source";

/// Meta key prefix proving a completed full scan for a source; the value is
/// the scan's completion timestamp (unix seconds), handy for "last synced" UI.
pub fn synced_key(source: &SourceId) -> String {
    format!("synced:{source}")
}

/// The source whose data the index authoritatively holds, if any:
/// `last_source` is set *and* a completed scan marker exists for it.
pub fn index_source(index: &LibraryIndex) -> Option<SourceId> {
    let source_str = index.get_meta(META_LAST_SOURCE).ok().flatten()?;
    let source = SourceId::parse(&source_str)?;
    index.get_meta(&synced_key(&source)).ok().flatten()?;
    Some(source)
}

/// Records `source` as the index's current server (called after auth). A
/// later auth against a different server flips `last_source`, which revokes
/// authority until that server's scan completes — stale rows for the old
/// server remain but are keyed by their own source and never surface.
pub fn remember_source(index: &LibraryIndex, source: &SourceId) {
    let _ = index.set_meta(META_LAST_SOURCE, &source.to_string());
}

/// Marks a completed full scan for `source` — from this moment on the index
/// is authoritative for it.
pub fn mark_synced(index: &LibraryIndex, source: &SourceId) {
    let _ = index.set_meta(&synced_key(source), &now_secs().to_string());
}

/// Meta key recording when a source was last scanned (unix seconds).
pub fn last_scan_key(source: &SourceId) -> String {
    format!("last_scan:{source}")
}

/// Meta key proving a scan reconciled `artists.has_albums` for the source.
/// Databases migrated from before the tie existed have every flag unset, so
/// [`scan_due`] forces one scan to reconcile them before the cooldown applies.
pub fn ties_key(source: &SourceId) -> String {
    format!("artist_ties:{source}")
}

/// Meta key proving a scan repopulated the source's tracks with
/// normalization gains. The v3 migration added the gain columns to an
/// already-scanned library, leaving every existing row NULL, so [`scan_due`]
/// forces exactly one scan to backfill the gains before the cooldown applies.
pub fn gains_key(source: &SourceId) -> String {
    format!("gains_backfill:{source}")
}

/// Current unix time in seconds (0 before the epoch — unreachable in practice).
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether an automatic scan is due for `source`: never scanned, the last
/// scan is older than the cooldown, the source's artist→album ties have never
/// been reconciled (databases migrated from before `has_albums` existed), or
/// its tracks have never been upserted with normalization gains (databases
/// migrated from before the gain columns existed). Manual rescans bypass this.
pub fn scan_due(index: &LibraryIndex, source: &SourceId, now: u64) -> bool {
    for key in [ties_key(source), gains_key(source)] {
        if index.get_meta(&key).ok().flatten().is_none() {
            return true;
        }
    }
    match index.get_meta(&last_scan_key(source)).ok().flatten() {
        None => true,
        Some(v) => match v.parse::<u64>() {
            Ok(t) => now.saturating_sub(t) >= scan_cooldown().as_secs(),
            Err(_) => true,
        },
    }
}

/// Interval between automatic scans per source. Resolves env
/// `IMPULSE_SCAN_COOLDOWN_SECS` → `scan.cooldown_secs` in the config file →
/// the 6-hour default.
pub fn scan_cooldown() -> std::time::Duration {
    let secs = crate::config::resolve_u64(
        "IMPULSE_SCAN_COOLDOWN_SECS",
        crate::config::load().scan.cooldown_secs,
        6 * 3600,
    );
    std::time::Duration::from_secs(secs)
}

// ── serve helpers ─────────────────────────────────────────────────────────
//
// `None` means "cannot serve" (index error, or empty initial result) — the
// caller falls back to the server. Append helpers always return a Result.

pub fn serve_libraries(index: &LibraryIndex, source: &SourceId) -> Option<Result> {
    let libraries = index.libraries(source).ok()?;
    (!libraries.is_empty()).then_some(Result::LibrariesLoaded { libraries })
}

pub fn serve_albums(
    index: &LibraryIndex,
    source: &SourceId,
    library_id: &str,
    offset: u32,
    limit: u32,
) -> Option<Result> {
    let albums = index
        .albums(source, library_id, offset as i64, limit as i64)
        .ok()?;
    if albums.is_empty() {
        return None;
    }
    let total = index.album_count(source, library_id).ok()? as u32;
    Some(Result::AlbumsLoaded { albums, total })
}

pub fn serve_more_albums(
    index: &LibraryIndex,
    source: &SourceId,
    library_id: &str,
    offset: u32,
    limit: u32,
) -> Result {
    let albums = index
        .albums(source, library_id, offset as i64, limit as i64)
        .unwrap_or_default();
    Result::AlbumsAppended { albums }
}

pub fn serve_artists(
    index: &LibraryIndex,
    source: &SourceId,
    offset: u32,
    limit: u32,
) -> Option<Result> {
    let artists = index.artists(source, offset as i64, limit as i64).ok()?;
    if artists.is_empty() {
        return None;
    }
    let total = index.artist_count(source).ok()? as u32;
    Some(Result::ArtistsLoaded { artists, total })
}

pub fn serve_more_artists(
    index: &LibraryIndex,
    source: &SourceId,
    offset: u32,
    limit: u32,
) -> Result {
    let artists = index
        .artists(source, offset as i64, limit as i64)
        .unwrap_or_default();
    Result::ArtistsAppended { artists }
}

pub fn serve_album_tracks(
    index: &LibraryIndex,
    source: &SourceId,
    album_id: &str,
) -> Option<Result> {
    let tracks = index.album_tracks(source, album_id).ok()?;
    if tracks.is_empty() {
        return None;
    }
    Some(Result::AlbumTracksLoaded {
        album_id: album_id.to_string(),
        tracks,
    })
}

pub fn serve_library_tracks(
    index: &LibraryIndex,
    source: &SourceId,
    library_id: &str,
    offset: u32,
    limit: u32,
) -> Option<Result> {
    let tracks = index
        .library_tracks(source, library_id, offset as i64, limit as i64)
        .ok()?;
    if tracks.is_empty() {
        return None;
    }
    let total = index.library_track_count(source, library_id).ok()? as u32;
    Some(Result::TracksLoaded { tracks, total })
}

pub fn serve_more_library_tracks(
    index: &LibraryIndex,
    source: &SourceId,
    library_id: &str,
    offset: u32,
    limit: u32,
) -> Result {
    let tracks = index
        .library_tracks(source, library_id, offset as i64, limit as i64)
        .unwrap_or_default();
    Result::TracksAppended { tracks }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impulse_core::{Album, Artist, ItemId, Library, SourceId, Track};

    fn src() -> SourceId {
        SourceId::jellyfin("http://srv:8096")
    }

    fn album(id: &str, title: &str) -> Album {
        Album {
            id: ItemId::new(id),
            source: src(),
            title: title.to_string(),
            artist: "Artist X".to_string(),
            artist_id: None,
            artist_ids: Vec::new(),
            year: Some(2024),
            genre: None,
            track_count: Some(1),
            duration: None,
            image_url: None,
        }
    }

    fn track(id: &str, album_id: &str) -> Track {
        Track {
            id: ItemId::new(id),
            source: src(),
            title: format!("Track {id}"),
            track_number: Some(1),
            disc_number: Some(1),
            duration: std::time::Duration::from_secs(180),
            album: "A1".to_string(),
            album_id: Some(ItemId::new(album_id)),
            artist: "Artist X".to_string(),
            artist_id: None,
            year: Some(2024),
            genre: None,
            format: None,
            image_url: None,
            normalization_gain: None,
            album_normalization_gain: None,
        }
    }

    /// An index seeded with one library, one album, one artist, one track —
    /// and marked as fully synced for `src()`.
    fn seeded() -> LibraryIndex {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_library(
            &src(),
            &Library {
                id: ItemId::new("lib1"),
                name: "Music".into(),
            },
        )
        .unwrap();
        idx.upsert_album(&src(), &album("al1", "A1"), Some("lib1"))
            .unwrap();
        idx.upsert_artist(
            &src(),
            &Artist {
                id: ItemId::new("ar1"),
                source: src(),
                name: "Artist X".into(),
                album_count: Some(1),
                biography: None,
                image_url: None,
            },
        )
        .unwrap();
        idx.upsert_tracks(&src(), &[track("t1", "al1")]).unwrap();
        // The scan flags artists with albums at its end; flag ar1 here so the
        // filtered browse queries still serve the seeded artist.
        idx.set_artist_album_presence(&src(), &[ItemId::new("ar1")])
            .unwrap();
        remember_source(&idx, &src());
        mark_synced(&idx, &src());
        idx
    }

    #[test]
    fn unmarked_index_is_never_authoritative() {
        let idx = LibraryIndex::in_memory().unwrap();
        // Empty index, no metas.
        assert_eq!(index_source(&idx), None);
        // Data but no metas — not authoritative.
        idx.upsert_library(
            &src(),
            &Library {
                id: ItemId::new("lib1"),
                name: "Music".into(),
            },
        )
        .unwrap();
        assert_eq!(index_source(&idx), None);
        // last_source but no scan marker — not authoritative.
        remember_source(&idx, &src());
        assert_eq!(index_source(&idx), None);
    }

    #[test]
    fn remember_then_mark_synced_grants_authority() {
        let idx = LibraryIndex::in_memory().unwrap();
        remember_source(&idx, &src());
        assert_eq!(index_source(&idx), None);
        mark_synced(&idx, &src());
        assert_eq!(index_source(&idx), Some(src()));
    }

    #[test]
    fn switching_servers_revokes_authority() {
        let idx = seeded();
        assert_eq!(index_source(&idx), Some(src()));
        // Auth against a different server flips last_source; the new server
        // has no scan marker, so the index stops serving until it scans.
        let other = SourceId::jellyfin("http://other:8096");
        remember_source(&idx, &other);
        assert_eq!(index_source(&idx), None);
    }

    #[test]
    fn marked_index_serves_every_browse_query() {
        let idx = seeded();
        let source = index_source(&idx).unwrap();

        match serve_libraries(&idx, &source).unwrap() {
            Result::LibrariesLoaded { libraries } => {
                assert_eq!(libraries.len(), 1);
                assert_eq!(libraries[0].id.as_str(), "lib1");
            }
            _ => panic!("expected LibrariesLoaded"),
        }

        match serve_albums(&idx, &source, "lib1", 0, 100).unwrap() {
            Result::AlbumsLoaded { albums, total } => {
                assert_eq!(albums.len(), 1);
                assert_eq!(albums[0].title, "A1");
                assert_eq!(total, 1);
            }
            _ => panic!("expected AlbumsLoaded"),
        }

        match serve_more_albums(&idx, &source, "lib1", 0, 100) {
            Result::AlbumsAppended { albums } => assert_eq!(albums.len(), 1),
            _ => panic!("expected AlbumsAppended"),
        }

        match serve_artists(&idx, &source, 0, 100).unwrap() {
            Result::ArtistsLoaded { artists, total } => {
                assert_eq!(artists.len(), 1);
                assert_eq!(total, 1);
            }
            _ => panic!("expected ArtistsLoaded"),
        }

        match serve_more_artists(&idx, &source, 0, 100) {
            Result::ArtistsAppended { artists } => assert_eq!(artists.len(), 1),
            _ => panic!("expected ArtistsAppended"),
        }

        match serve_album_tracks(&idx, &source, "al1").unwrap() {
            Result::AlbumTracksLoaded { album_id, tracks } => {
                assert_eq!(album_id, "al1");
                assert_eq!(tracks.len(), 1);
            }
            _ => panic!("expected AlbumTracksLoaded"),
        }

        match serve_library_tracks(&idx, &source, "lib1", 0, 100).unwrap() {
            Result::TracksLoaded { tracks, total } => {
                assert_eq!(tracks.len(), 1);
                assert_eq!(total, 1);
            }
            _ => panic!("expected TracksLoaded"),
        }

        match serve_more_library_tracks(&idx, &source, "lib1", 0, 100) {
            Result::TracksAppended { tracks } => assert_eq!(tracks.len(), 1),
            _ => panic!("expected TracksAppended"),
        }
    }

    #[test]
    fn empty_initial_results_signal_server_fallback() {
        let idx = seeded();
        let source = index_source(&idx).unwrap();
        // Unknown library / album / empty artist set → None → server fallback.
        assert!(serve_albums(&idx, &source, "lib-unknown", 0, 100).is_none());
        assert!(serve_album_tracks(&idx, &source, "al-unknown").is_none());
        let empty = LibraryIndex::in_memory().unwrap();
        remember_source(&empty, &src());
        mark_synced(&empty, &src());
        let empty_src = index_source(&empty).unwrap();
        assert!(serve_artists(&empty, &empty_src, 0, 100).is_none());
    }

    #[test]
    fn scan_due_gates_on_last_scan_timestamp() {
        let idx = LibraryIndex::in_memory().unwrap();
        // Never scanned → due.
        assert!(scan_due(&idx, &src(), 1_000_000));
        // Ties reconciled, gains backfilled, and just scanned → not due.
        idx.set_meta(&ties_key(&src()), "1").unwrap();
        idx.set_meta(&gains_key(&src()), "1").unwrap();
        idx.set_meta(&last_scan_key(&src()), "999999").unwrap();
        assert!(!scan_due(&idx, &src(), 1_000_000));
        // Old enough → due again (cooldown default is 6h).
        assert!(scan_due(&idx, &src(), 999_999 + 7 * 3600));
        // Garbage timestamp → treat as due.
        idx.set_meta(&last_scan_key(&src()), "not-a-number")
            .unwrap();
        assert!(scan_due(&idx, &src(), 1_000_000));
        // A database whose ties were never reconciled (migrated from before
        // has_albums existed) is always due, even right after a scan.
        let idx2 = LibraryIndex::in_memory().unwrap();
        idx2.set_meta(&last_scan_key(&src()), "999999").unwrap();
        assert!(scan_due(&idx2, &src(), 1_000_000));
        // A database migrated from before the gain columns existed (ties
        // reconciled, recent scan, but no gains backfill marker) is due too,
        // so exactly one scan repopulates the gains.
        let idx3 = LibraryIndex::in_memory().unwrap();
        idx3.set_meta(&ties_key(&src()), "1").unwrap();
        idx3.set_meta(&last_scan_key(&src()), "999999").unwrap();
        assert!(scan_due(&idx3, &src(), 1_000_000));
        idx3.set_meta(&gains_key(&src()), "1").unwrap();
        assert!(!scan_due(&idx3, &src(), 1_000_000));
    }

    #[test]
    fn append_queries_answer_even_when_empty() {
        let idx = seeded();
        let source = index_source(&idx).unwrap();
        // Past the end: an empty append, not a fallback (scrolling never
        // touches the network once the index is authoritative).
        match serve_more_albums(&idx, &source, "lib1", 999, 100) {
            Result::AlbumsAppended { albums } => assert!(albums.is_empty()),
            _ => panic!("expected AlbumsAppended"),
        }
        match serve_more_library_tracks(&idx, &source, "lib1", 999, 100) {
            Result::TracksAppended { tracks } => assert!(tracks.is_empty()),
            _ => panic!("expected TracksAppended"),
        }
    }
}
