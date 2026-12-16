//! Seeds a demo library into an index file — handy for offline smoke runs of
//! the app (`IMPULSE_INDEX_PATH=<db> ./impulse`). Seeded titles are
//! prefixed `IDX-` so they're obviously distinguishable from live server data.
//!
//! Usage:
//!   cargo run -p impulse-index --example seed -- [db-path] [server-url]
//!
//! Defaults: db-path = `./seed-library.db`, server-url = `http://seed.invalid:8096`.
//! The index is marked fully synced, so the app treats it as authoritative and
//! serves browsing from disk with zero server requests.

use impulse_core::{Album, Artist, AudioFormat, ItemId, Library, SourceId, Track};
use impulse_index::LibraryIndex;
use std::time::Duration;

fn main() {
    let mut args = std::env::args().skip(1);
    let db_path = args.next().unwrap_or_else(|| "./seed-library.db".into());
    let server_url = args
        .next()
        .unwrap_or_else(|| "http://seed.invalid:8096".into());
    let source = SourceId::jellyfin(&server_url);

    let idx = LibraryIndex::open(&db_path).expect("open seed db");

    let artists = ["IDX-Ada", "IDX-Bo", "IDX-Cy"];
    for (i, name) in artists.iter().enumerate() {
        idx.upsert_artist(
            &source,
            &Artist {
                id: ItemId::new(format!("artist-{}", i)),
                source: source.clone(),
                name: (*name).to_string(),
                album_count: Some(2),
                biography: None,
                image_url: None,
            },
        )
        .unwrap();
    }

    // 24 albums across 3 artists — exercises a full page (limit 100) plus
    // artist-ordered pagination ties.
    for a in 0..24 {
        let ai = a % artists.len();
        let artist = artists[ai];
        idx.upsert_album(
            &source,
            &Album {
                id: ItemId::new(format!("album-{}", a)),
                source: source.clone(),
                title: format!("IDX-Album {:02}", a),
                artist: artist.to_string(),
                artist_id: Some(ItemId::new(format!("artist-{}", ai))),
                artist_ids: vec![ItemId::new(format!("artist-{}", ai))],
                year: Some((2000 + a % 25) as u32),
                genre: Some("Electronic".to_string()),
                track_count: Some(3),
                duration: Some(Duration::from_secs((1800 + 60 * a) as u64)),
                image_url: None,
            },
            Some("lib-seed"),
        )
        .unwrap();
    }

    // Tracks for the first few albums (album detail + tracks page).
    let mut tracks = Vec::new();
    for al in 0..4 {
        for t in 1..=3 {
            tracks.push(Track {
                id: ItemId::new(format!("track-{}-{}", al, t)),
                source: source.clone(),
                title: format!("IDX-Track {}.{:02}", al, t),
                track_number: Some(t),
                disc_number: Some(1),
                duration: Duration::from_secs(120 + 30 * t as u64),
                album: format!("IDX-Album {:02}", al),
                album_id: Some(ItemId::new(format!("album-{}", al))),
                artist: artists[al % artists.len()].to_string(),
                artist_id: None,
                year: Some((2000 + al % 25) as u32),
                genre: Some("Electronic".to_string()),
                format: Some(AudioFormat {
                    codec: "flac".to_string(),
                    bit_depth: Some(16),
                    sample_rate: Some(44100),
                    channels: Some(2),
                    bitrate_kbps: Some(1000),
                }),
                image_url: None,
                normalization_gain: None,
                album_normalization_gain: None,
            });
        }
    }
    idx.upsert_tracks(&source, &tracks).unwrap();

    idx.upsert_library(
        &source,
        &Library {
            id: ItemId::new("lib-seed"),
            name: "Seeded Music".to_string(),
        },
    )
    .unwrap();

    // Mark authoritative: the app will serve browsing from this file with no
    // server requests (see crates/impulse/src/app/index_route.rs).
    idx.set_meta("last_source", &source.to_string()).unwrap();
    idx.set_meta(
        &format!("synced:{source}"),
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .to_string(),
    )
    .unwrap();

    println!(
        "seeded {} → {} (source={}, 1 library, 24 albums, {} artists, {} tracks)",
        artists.len(),
        db_path,
        source,
        artists.len(),
        tracks.len(),
    );
}
