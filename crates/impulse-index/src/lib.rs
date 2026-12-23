//! Local, SQLite-backed library index.
//!
//! The app's source of truth at startup: libraries, albums, artists and tracks
//! are persisted here so launch is a read-only load from disk with zero server
//! requests. A background incremental scan (driven from the gpui worker) keeps
//! it fresh; this crate only owns storage, never network.
//!
//! # Layout
//! One row per item keyed by `(source, id)` so multiple servers can coexist
//! without collision. `source` is the [`SourceId`]'s display string
//! (`jellyfin:<instance>`). Durations are stored as integer milliseconds.
//!
//! # Incremental sync
//! Callers track a watermark (e.g. the server's last-modified cursor) via
//! [`LibraryIndex::get_meta`] / [`set_meta`] and upsert only changed items with
//! the `upsert_*` methods (they are `INSERT ... ON CONFLICT DO UPDATE`, so
//! re-syncing an item is idempotent).

use impulse_core::{Album, Artist, AudioFormat, ItemId, Library, SourceId, Track};
use rusqlite::{params, Connection, Result as SqlResult};
use std::path::PathBuf;
use std::time::Duration;

/// Schema version. Bump + add a migration step when the shape changes in a way
/// that old rows can't satisfy; `CREATE TABLE IF NOT EXISTS` alone only handles
/// additive changes.
const SCHEMA_VERSION: i64 = 3;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS libraries (
    source TEXT NOT NULL,
    id   TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (source, id)
);

CREATE TABLE IF NOT EXISTS albums (
    source      TEXT NOT NULL,
    id          TEXT NOT NULL,
    library_id  TEXT,
    title       TEXT NOT NULL,
    artist      TEXT NOT NULL DEFAULT '',
    artist_id   TEXT,
    year        INTEGER,
    genre       TEXT,
    track_count INTEGER,
    duration_ms INTEGER,
    image_url   TEXT,
    PRIMARY KEY (source, id)
);

CREATE TABLE IF NOT EXISTS artists (
    source      TEXT NOT NULL,
    id          TEXT NOT NULL,
    name        TEXT NOT NULL,
    album_count INTEGER,
    biography   TEXT,
    image_url   TEXT,
    has_albums  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source, id)
);

CREATE TABLE IF NOT EXISTS tracks (
    source             TEXT NOT NULL,
    id                 TEXT NOT NULL,
    album_id           TEXT,
    title              TEXT NOT NULL,
    track_number       INTEGER,
    disc_number        INTEGER,
    duration_ms        INTEGER NOT NULL DEFAULT 0,
    album              TEXT NOT NULL DEFAULT '',
    artist             TEXT NOT NULL DEFAULT '',
    artist_id          TEXT,
    year               INTEGER,
    genre              TEXT,
    image_url          TEXT,
    format_codec       TEXT,
    format_bit_depth   INTEGER,
    format_sample_rate INTEGER,
    format_channels    INTEGER,
    format_bitrate     INTEGER,
    normalization_gain       REAL,
    album_normalization_gain REAL,
    PRIMARY KEY (source, id)
);

CREATE INDEX IF NOT EXISTS idx_albums_library ON albums (source, library_id);
CREATE INDEX IF NOT EXISTS idx_tracks_album   ON tracks (source, album_id);
"#;

/// A SQLite-backed library index.
#[derive(Debug)]
pub struct LibraryIndex {
    conn: Connection,
}

impl LibraryIndex {
    /// Opens (creating the file, parent dirs, and schema as needed) the index at
    /// `path`.
    pub fn open(path: impl Into<PathBuf>) -> SqlResult<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        // Tune for low memory: 2MB cache, no mmap, temp files on disk.
        conn.execute_batch(
            "PRAGMA cache_size = -2000;
             PRAGMA mmap_size = 0;
             PRAGMA temp_store = FILE;",
        )?;
        let idx = Self { conn };
        idx.migrate()?;
        Ok(idx)
    }

    /// An index in memory — used by tests and never persisted.
    pub fn in_memory() -> SqlResult<Self> {
        let conn = Connection::open_in_memory()?;
        let idx = Self { conn };
        idx.migrate()?;
        Ok(idx)
    }

    /// The standard location: the platform data directory plus
    /// `impulse/library.db` — `$XDG_DATA_HOME/impulse/library.db` on Linux
    /// (`~/.local/share/...` by default), `~/Library/Application Support` on
    /// macOS.
    pub fn default_path() -> PathBuf {
        let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("impulse").join("library.db")
    }

    /// Opens the index at [`LibraryIndex::default_path`].
    pub fn open_default() -> SqlResult<Self> {
        Self::open(Self::default_path())
    }

    fn migrate(&self) -> SqlResult<()> {
        self.conn.execute_batch(SCHEMA)?;
        // v2: artists.has_albums. `CREATE TABLE IF NOT EXISTS` does not add
        // columns to tables that already exist, so patch legacy databases.
        let has_column: bool = self
            .conn
            .prepare("PRAGMA table_info(artists)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(Result::ok)
            .any(|name| name == "has_albums");
        if !has_column {
            self.conn.execute(
                "ALTER TABLE artists ADD COLUMN has_albums INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        // v3: tracks normalization gains. Same additive column patch: existing
        // databases predate the columns, and gains are optional (NULL = play
        // unaltered), so no backfill is needed.
        let track_cols: Vec<String> = self
            .conn
            .prepare("PRAGMA table_info(tracks)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(Result::ok)
            .collect();
        if !track_cols.iter().any(|c| c == "normalization_gain") {
            self.conn
                .execute("ALTER TABLE tracks ADD COLUMN normalization_gain REAL", [])?;
        }
        if !track_cols.iter().any(|c| c == "album_normalization_gain") {
            self.conn.execute(
                "ALTER TABLE tracks ADD COLUMN album_normalization_gain REAL",
                [],
            )?;
        }
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SCHEMA_VERSION.to_string()],
        )?;
        Ok(())
    }

    // ── writes (idempotent upserts) ────────────────────────────────────────

    pub fn upsert_library(&self, source: &SourceId, lib: &Library) -> SqlResult<()> {
        self.conn.execute(
            "INSERT INTO libraries (source, id, name) VALUES (?1, ?2, ?3)
             ON CONFLICT (source, id) DO UPDATE SET name = excluded.name",
            params![source.to_string(), lib.id.as_str(), lib.name],
        )?;
        Ok(())
    }

    const UPSERT_ALBUM: &'static str = "INSERT INTO albums
                (source, id, library_id, title, artist, artist_id, year, genre,
                 track_count, duration_ms, image_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (source, id) DO UPDATE SET
                library_id = excluded.library_id,
                title = excluded.title,
                artist = excluded.artist,
                artist_id = excluded.artist_id,
                year = excluded.year,
                genre = excluded.genre,
                track_count = excluded.track_count,
                duration_ms = excluded.duration_ms,
                image_url = excluded.image_url";

    pub fn upsert_album(
        &self,
        source: &SourceId,
        album: &Album,
        library_id: Option<&str>,
    ) -> SqlResult<()> {
        self.conn.execute(
            Self::UPSERT_ALBUM,
            params![
                source.to_string(),
                album.id.as_str(),
                library_id,
                album.title,
                album.artist,
                album.artist_id.as_ref().map(|i| i.as_str().to_string()),
                album.year.map(i64::from),
                album.genre,
                album.track_count.map(i64::from),
                album.duration.map(|d| d.as_millis() as i64),
                album.image_url,
            ],
        )?;
        Ok(())
    }

    /// Upserts many albums (all in one library) in a single transaction — the
    /// scan writes page by page and per-row autocommit would fsync per album.
    pub fn upsert_albums(
        &self,
        source: &SourceId,
        albums: &[Album],
        library_id: Option<&str>,
    ) -> SqlResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        for album in albums {
            tx.execute(
                Self::UPSERT_ALBUM,
                params![
                    source.to_string(),
                    album.id.as_str(),
                    library_id,
                    album.title,
                    album.artist,
                    album.artist_id.as_ref().map(|i| i.as_str().to_string()),
                    album.year.map(i64::from),
                    album.genre,
                    album.track_count.map(i64::from),
                    album.duration.map(|d| d.as_millis() as i64),
                    album.image_url,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    const UPSERT_ARTIST: &'static str =
        "INSERT INTO artists (source, id, name, album_count, biography, image_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (source, id) DO UPDATE SET
                name = excluded.name,
                album_count = excluded.album_count,
                biography = excluded.biography,
                image_url = excluded.image_url";

    pub fn upsert_artist(&self, source: &SourceId, artist: &Artist) -> SqlResult<()> {
        self.conn.execute(
            Self::UPSERT_ARTIST,
            params![
                source.to_string(),
                artist.id.as_str(),
                artist.name,
                artist.album_count.map(i64::from),
                artist.biography,
                artist.image_url,
            ],
        )?;
        Ok(())
    }

    /// Upserts many artists in a single transaction (scan writes page by page).
    pub fn upsert_artists(&self, source: &SourceId, artists: &[Artist]) -> SqlResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        for artist in artists {
            tx.execute(
                Self::UPSERT_ARTIST,
                params![
                    source.to_string(),
                    artist.id.as_str(),
                    artist.name,
                    artist.album_count.map(i64::from),
                    artist.biography,
                    artist.image_url,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_track(&self, source: &SourceId, track: &Track) -> SqlResult<()> {
        self.upsert_track_stmt(source, track)
    }

    fn upsert_track_stmt(&self, source: &SourceId, track: &Track) -> SqlResult<()> {
        self.conn.execute(
            "INSERT INTO tracks
                (source, id, album_id, title, track_number, disc_number, duration_ms,
                 album, artist, artist_id, year, genre, image_url,
                 format_codec, format_bit_depth, format_sample_rate, format_channels,
                 format_bitrate)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT (source, id) DO UPDATE SET
                album_id = excluded.album_id,
                title = excluded.title,
                track_number = excluded.track_number,
                disc_number = excluded.disc_number,
                duration_ms = excluded.duration_ms,
                album = excluded.album,
                artist = excluded.artist,
                artist_id = excluded.artist_id,
                year = excluded.year,
                genre = excluded.genre,
                image_url = excluded.image_url,
                format_codec = excluded.format_codec,
                format_bit_depth = excluded.format_bit_depth,
                format_sample_rate = excluded.format_sample_rate,
                format_channels = excluded.format_channels,
                format_bitrate = excluded.format_bitrate",
            params![
                source.to_string(),
                track.id.as_str(),
                track.album_id.as_ref().map(|i| i.as_str().to_string()),
                track.title,
                track.track_number.map(i64::from),
                track.disc_number.map(i64::from),
                track.duration.as_millis() as i64,
                track.album,
                track.artist,
                track.artist_id.as_ref().map(|i| i.as_str().to_string()),
                track.year.map(i64::from),
                track.genre,
                track.image_url,
                track.format.as_ref().map(|f| f.codec.clone()),
                track
                    .format
                    .as_ref()
                    .and_then(|f| f.bit_depth)
                    .map(i64::from),
                track
                    .format
                    .as_ref()
                    .and_then(|f| f.sample_rate)
                    .map(i64::from),
                track
                    .format
                    .as_ref()
                    .and_then(|f| f.channels)
                    .map(i64::from),
                track
                    .format
                    .as_ref()
                    .and_then(|f| f.bitrate_kbps)
                    .map(i64::from),
            ],
        )?;
        Ok(())
    }

    /// Upserts many tracks in one transaction — the scan writes tracks in bulk
    /// and per-row autocommit would be needlessly slow.
    pub fn upsert_tracks(&self, source: &SourceId, tracks: &[Track]) -> SqlResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        for track in tracks {
            tx.execute(
                "INSERT INTO tracks
                    (source, id, album_id, title, track_number, disc_number, duration_ms,
                     album, artist, artist_id, year, genre, image_url,
                     format_codec, format_bit_depth, format_sample_rate, format_channels,
                     format_bitrate, normalization_gain, album_normalization_gain)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                         ?14, ?15, ?16, ?17, ?18, ?19, ?20)
                 ON CONFLICT (source, id) DO UPDATE SET
                    album_id = excluded.album_id,
                    title = excluded.title,
                    track_number = excluded.track_number,
                    disc_number = excluded.disc_number,
                    duration_ms = excluded.duration_ms,
                    album = excluded.album,
                    artist = excluded.artist,
                    artist_id = excluded.artist_id,
                    year = excluded.year,
                    genre = excluded.genre,
                    image_url = excluded.image_url,
                    format_codec = excluded.format_codec,
                    format_bit_depth = excluded.format_bit_depth,
                    format_sample_rate = excluded.format_sample_rate,
                    format_channels = excluded.format_channels,
                    format_bitrate = excluded.format_bitrate,
                    normalization_gain = excluded.normalization_gain,
                    album_normalization_gain = excluded.album_normalization_gain",
                params![
                    source.to_string(),
                    track.id.as_str(),
                    track.album_id.as_ref().map(|i| i.as_str().to_string()),
                    track.title,
                    track.track_number.map(i64::from),
                    track.disc_number.map(i64::from),
                    track.duration.as_millis() as i64,
                    track.album,
                    track.artist,
                    track.artist_id.as_ref().map(|i| i.as_str().to_string()),
                    track.year.map(i64::from),
                    track.genre,
                    track.image_url,
                    track.format.as_ref().map(|f| f.codec.clone()),
                    track
                        .format
                        .as_ref()
                        .and_then(|f| f.bit_depth)
                        .map(i64::from),
                    track
                        .format
                        .as_ref()
                        .and_then(|f| f.sample_rate)
                        .map(i64::from),
                    track
                        .format
                        .as_ref()
                        .and_then(|f| f.channels)
                        .map(i64::from),
                    track
                        .format
                        .as_ref()
                        .and_then(|f| f.bitrate_kbps)
                        .map(i64::from),
                    track.normalization_gain.map(f64::from),
                    track.album_normalization_gain.map(f64::from),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes every indexed row (used before a full rescan).
    pub fn clear(&self) -> SqlResult<()> {
        self.conn.execute("DELETE FROM albums", [])?;
        self.conn.execute("DELETE FROM artists", [])?;
        self.conn.execute("DELETE FROM tracks", [])?;
        self.conn.execute("DELETE FROM libraries", [])?;
        Ok(())
    }

    /// Deletes every row belonging to one source (used before a full rescan of
    /// that server, so items removed on the server disappear from the index
    /// without touching other servers' data).
    pub fn clear_source(&self, source: &SourceId) -> SqlResult<()> {
        let s = source.to_string();
        self.conn
            .execute("DELETE FROM albums WHERE source = ?1", params![s])?;
        self.conn
            .execute("DELETE FROM artists WHERE source = ?1", params![s])?;
        self.conn
            .execute("DELETE FROM tracks WHERE source = ?1", params![s])?;
        self.conn
            .execute("DELETE FROM libraries WHERE source = ?1", params![s])?;
        Ok(())
    }

    // ── reads ──────────────────────────────────────────────────────────────

    pub fn libraries(&self, source: &SourceId) -> SqlResult<Vec<Library>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM libraries WHERE source = ?1 ORDER BY name")?;
        let rows = stmt.query_map(params![source.to_string()], |row| {
            Ok(Library {
                id: ItemId::new(row.get::<_, String>(0)?),
                name: row.get(1)?,
            })
        })?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    pub fn album_count(&self, source: &SourceId, library_id: &str) -> SqlResult<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM albums WHERE source = ?1 AND library_id = ?2",
            params![source.to_string(), library_id],
            |row| row.get(0),
        )
    }

    pub fn albums(
        &self,
        source: &SourceId,
        library_id: &str,
        offset: i64,
        limit: i64,
    ) -> SqlResult<Vec<Album>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, artist, artist_id, year, genre, track_count, duration_ms,
                    image_url
             FROM albums
             WHERE source = ?1 AND library_id = ?2
             ORDER BY artist, title
             LIMIT ?3 OFFSET ?4",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(
            params![source.to_string(), library_id, limit, offset],
            move |row| album_from_row(row, &src),
        )?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    /// Every album for `source`, unpaged. Used to build the in-memory search
    /// index.
    pub fn all_albums(&self, source: &SourceId) -> SqlResult<Vec<Album>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, artist, artist_id, year, genre, track_count, duration_ms,
                    image_url
             FROM albums
             WHERE source = ?1
             ORDER BY artist, title",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(params![source.to_string()], move |row| {
            album_from_row(row, &src)
        })?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    /// One album by id, or `None` when absent.
    pub fn album_by_id(&self, source: &SourceId, id: &str) -> SqlResult<Option<Album>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, artist, artist_id, year, genre, track_count, duration_ms,
                    image_url
             FROM albums
             WHERE source = ?1 AND id = ?2",
        )?;
        let src = source.clone();
        let mut rows = stmt.query_map(params![source.to_string(), id], move |row| {
            album_from_row(row, &src)
        })?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    pub fn artist_count(&self, source: &SourceId) -> SqlResult<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM artists WHERE source = ?1 AND has_albums = 1",
            params![source.to_string()],
            |row| row.get(0),
        )
    }

    /// Scan-end reconciliation: flag every artist of `source` that appears in
    /// `with_albums` (their id among some album's album-artist ids) as having
    /// albums, and clear the flag for all the others. One transaction; the
    /// browse queries filter on `has_albums`, so the artists page never shows
    /// compilation/festival lineup entries with no albums of their own. The
    /// cost is a handful of indexed updates per scan — never per query.
    pub fn set_artist_album_presence(
        &self,
        source: &SourceId,
        with_albums: &[ItemId],
    ) -> SqlResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE artists SET has_albums = 0 WHERE source = ?1",
            params![source.to_string()],
        )?;
        for id in with_albums {
            tx.execute(
                "UPDATE artists SET has_albums = 1 WHERE source = ?1 AND id = ?2",
                params![source.to_string(), id.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn artists(&self, source: &SourceId, offset: i64, limit: i64) -> SqlResult<Vec<Artist>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, album_count, biography, image_url
             FROM artists WHERE source = ?1 AND has_albums = 1
             ORDER BY name LIMIT ?2 OFFSET ?3",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(params![source.to_string(), limit, offset], move |row| {
            artist_from_row(row, &src)
        })?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    /// Every artist for `source`, unpaged and unfiltered by `has_albums`.
    /// Search should find artists even before scan reconciliation flags them.
    pub fn all_artists(&self, source: &SourceId) -> SqlResult<Vec<Artist>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, album_count, biography, image_url
             FROM artists WHERE source = ?1
             ORDER BY name",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(params![source.to_string()], move |row| {
            artist_from_row(row, &src)
        })?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    /// One artist by id, or `None` when absent.
    pub fn artist_by_id(&self, source: &SourceId, id: &str) -> SqlResult<Option<Artist>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, album_count, biography, image_url
             FROM artists WHERE source = ?1 AND id = ?2",
        )?;
        let src = source.clone();
        let mut rows = stmt.query_map(params![source.to_string(), id], move |row| {
            artist_from_row(row, &src)
        })?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    pub fn album_tracks(&self, source: &SourceId, album_id: &str) -> SqlResult<Vec<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, track_number, disc_number, duration_ms, album, artist,
                    artist_id, year, genre, image_url,
                    format_codec, format_bit_depth, format_sample_rate, format_channels,
                    format_bitrate, album_id, normalization_gain, album_normalization_gain
             FROM tracks
             WHERE source = ?1 AND album_id = ?2
             ORDER BY disc_number, track_number",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(params![source.to_string(), album_id], move |row| {
            track_from_row(row, &src)
        })?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    pub fn library_track_count(&self, source: &SourceId, library_id: &str) -> SqlResult<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM tracks
             WHERE source = ?1
               AND album_id IN (SELECT id FROM albums WHERE source = ?1 AND library_id = ?2)",
            params![source.to_string(), library_id],
            |row| row.get(0),
        )
    }

    pub fn library_tracks(
        &self,
        source: &SourceId,
        library_id: &str,
        offset: i64,
        limit: i64,
    ) -> SqlResult<Vec<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.title, t.track_number, t.disc_number, t.duration_ms, t.album,
                    t.artist, t.artist_id, t.year, t.genre, t.image_url,
                    t.format_codec, t.format_bit_depth, t.format_sample_rate,
                    t.format_channels, t.format_bitrate, t.album_id, t.normalization_gain,
                    t.album_normalization_gain
             FROM tracks t
             JOIN albums a ON a.source = t.source AND a.id = t.album_id
             WHERE t.source = ?1 AND a.library_id = ?2
             ORDER BY a.artist, a.title, t.disc_number, t.track_number, t.id
             LIMIT ?3 OFFSET ?4",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(
            params![source.to_string(), library_id, limit, offset],
            move |row| track_from_row(row, &src),
        )?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    /// Every track for `source`, unpaged. Used to build the in-memory search
    /// index.
    pub fn all_tracks(&self, source: &SourceId) -> SqlResult<Vec<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, track_number, disc_number, duration_ms, album, artist,
                    artist_id, year, genre, image_url,
                    format_codec, format_bit_depth, format_sample_rate, format_channels,
                    format_bitrate, album_id, normalization_gain, album_normalization_gain
             FROM tracks
             WHERE source = ?1
             ORDER BY album, disc_number, track_number",
        )?;
        let src = source.clone();
        let rows = stmt.query_map(params![source.to_string()], move |row| {
            track_from_row(row, &src)
        })?;
        rows.collect::<SqlResult<Vec<_>>>()
    }

    /// One track by id, or `None` when absent.
    pub fn track_by_id(&self, source: &SourceId, id: &str) -> SqlResult<Option<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, track_number, disc_number, duration_ms, album, artist,
                    artist_id, year, genre, image_url,
                    format_codec, format_bit_depth, format_sample_rate, format_channels,
                    format_bitrate, album_id, normalization_gain, album_normalization_gain
             FROM tracks
             WHERE source = ?1 AND id = ?2",
        )?;
        let src = source.clone();
        let mut rows = stmt.query_map(params![source.to_string(), id], move |row| {
            track_from_row(row, &src)
        })?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    // ── sync watermark / meta ──────────────────────────────────────────────

    pub fn get_meta(&self, key: &str) -> SqlResult<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .ok())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> SqlResult<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

fn album_from_row(row: &rusqlite::Row, source: &SourceId) -> SqlResult<Album> {
    Ok(Album {
        id: ItemId::new(row.get::<_, String>(0)?),
        source: source.clone(),
        title: row.get(1)?,
        artist: row.get(2)?,
        artist_id: row.get::<_, Option<String>>(3)?.map(ItemId::new),
        // Album-artist ids are not persisted; the scan carries them in memory
        // to compute has_albums at scan end.
        artist_ids: Vec::new(),
        year: row.get::<_, Option<i64>>(4)?.map(|v| v as u32),
        genre: row.get(5)?,
        track_count: row.get::<_, Option<i64>>(6)?.map(|v| v as u32),
        duration: row
            .get::<_, Option<i64>>(7)?
            .map(|ms| Duration::from_millis(ms as u64)),
        image_url: row.get(8)?,
    })
}

fn artist_from_row(row: &rusqlite::Row, source: &SourceId) -> SqlResult<Artist> {
    Ok(Artist {
        id: ItemId::new(row.get::<_, String>(0)?),
        source: source.clone(),
        name: row.get(1)?,
        album_count: row.get::<_, Option<i64>>(2)?.map(|v| v as u32),
        biography: row.get(3)?,
        image_url: row.get(4)?,
    })
}

fn track_from_row(row: &rusqlite::Row, source: &SourceId) -> SqlResult<Track> {
    // Extract every format field at function scope first; the AudioFormat
    // constructor is a plain closure and cannot use `?` itself.
    let format_codec = row.get::<_, Option<String>>(11)?;
    let format_bit_depth = row.get::<_, Option<i64>>(12)?;
    let format_sample_rate = row.get::<_, Option<i64>>(13)?;
    let format_channels = row.get::<_, Option<i64>>(14)?;
    let format_bitrate = row.get::<_, Option<i64>>(15)?;
    let format = format_codec.map(|codec| AudioFormat {
        codec,
        bit_depth: format_bit_depth.map(|v| v as u16),
        sample_rate: format_sample_rate.map(|v| v as u32),
        channels: format_channels.map(|v| v as u8),
        bitrate_kbps: format_bitrate.map(|v| v as u32),
    });
    let normalization_gain = row.get::<_, Option<f64>>(17)?.map(|v| v as f32);
    let album_normalization_gain = row.get::<_, Option<f64>>(18)?.map(|v| v as f32);
    Ok(Track {
        id: ItemId::new(row.get::<_, String>(0)?),
        source: source.clone(),
        title: row.get(1)?,
        track_number: row.get::<_, Option<i64>>(2)?.map(|v| v as u32),
        disc_number: row.get::<_, Option<i64>>(3)?.map(|v| v as u32),
        duration: Duration::from_millis(row.get::<_, i64>(4)? as u64),
        album: row.get(5)?,
        album_id: row.get::<_, Option<String>>(16)?.map(ItemId::new),
        artist: row.get(6)?,
        artist_id: row.get::<_, Option<String>>(7)?.map(ItemId::new),
        year: row.get::<_, Option<i64>>(8)?.map(|v| v as u32),
        genre: row.get(9)?,
        image_url: row.get(10)?,
        format,
        normalization_gain,
        album_normalization_gain,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src() -> SourceId {
        SourceId::jellyfin("test-server")
    }

    fn album(id: &str, title: &str, artist: &str) -> Album {
        Album {
            id: ItemId::new(id),
            source: SourceId::jellyfin("test-server"),
            title: title.to_string(),
            artist: artist.to_string(),
            artist_id: None,
            artist_ids: Vec::new(),
            year: Some(2024),
            genre: Some("Electronic".to_string()),
            track_count: Some(10),
            duration: Some(Duration::from_secs(3600)),
            image_url: Some("http://x/art.jpg".to_string()),
        }
    }

    fn track(id: &str, album_id: &str, title: &str, disc: u32, num: u32) -> Track {
        Track {
            id: ItemId::new(id),
            source: SourceId::jellyfin("test-server"),
            title: title.to_string(),
            track_number: Some(num),
            disc_number: Some(disc),
            duration: Duration::from_secs(200),
            album: "Album".to_string(),
            album_id: Some(ItemId::new(album_id)),
            artist: "Artist".to_string(),
            artist_id: None,
            year: Some(2024),
            genre: None,
            format: Some(AudioFormat {
                codec: "flac".to_string(),
                bit_depth: Some(24),
                sample_rate: Some(96000),
                channels: Some(2),
                bitrate_kbps: Some(1411),
            }),
            image_url: None,
            normalization_gain: None,
            album_normalization_gain: None,
        }
    }

    #[test]
    fn album_roundtrips_all_fields() {
        let idx = LibraryIndex::in_memory().unwrap();
        let a = album("al1", "Kick Out The Jams", "MC5");
        idx.upsert_album(&src(), &a, Some("lib1")).unwrap();

        let got = idx.albums(&src(), "lib1", 0, 10).unwrap();
        assert_eq!(got.len(), 1);
        let g = &got[0];
        assert_eq!(g.id.as_str(), "al1");
        assert_eq!(g.title, "Kick Out The Jams");
        assert_eq!(g.artist, "MC5");
        assert_eq!(g.year, Some(2024));
        assert_eq!(g.genre.as_deref(), Some("Electronic"));
        assert_eq!(g.track_count, Some(10));
        assert_eq!(g.duration, Some(Duration::from_secs(3600)));
        assert_eq!(g.image_url.as_deref(), Some("http://x/art.jpg"));
    }

    #[test]
    fn upsert_is_idempotent_and_updates() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_album(&src(), &album("al1", "Old", "X"), Some("lib1"))
            .unwrap();
        // Re-upsert same id with changed title — must update, not duplicate.
        idx.upsert_album(&src(), &album("al1", "New", "X"), Some("lib1"))
            .unwrap();
        assert_eq!(idx.album_count(&src(), "lib1").unwrap(), 1);
        let got = idx.albums(&src(), "lib1", 0, 10).unwrap();
        assert_eq!(got[0].title, "New");
    }

    #[test]
    fn albums_paginate_and_filter_by_library() {
        let idx = LibraryIndex::in_memory().unwrap();
        for i in 0..5 {
            idx.upsert_album(
                &src(),
                &album(&format!("a{i}"), &format!("T{i}"), "X"),
                Some("lib1"),
            )
            .unwrap();
        }
        idx.upsert_album(&src(), &album("other", "O", "Y"), Some("lib2"))
            .unwrap();
        assert_eq!(idx.album_count(&src(), "lib1").unwrap(), 5);
        let page = idx.albums(&src(), "lib1", 0, 2).unwrap();
        assert_eq!(page.len(), 2);
        let page2 = idx.albums(&src(), "lib1", 2, 2).unwrap();
        assert_eq!(page2.len(), 2);
        // lib2 sees only its own album.
        assert_eq!(idx.album_count(&src(), "lib2").unwrap(), 1);
    }

    #[test]
    fn track_format_and_ordering_survive_roundtrip() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_track(&src(), &track("t2", "al1", "Side B", 2, 1))
            .unwrap();
        idx.upsert_track(&src(), &track("t1", "al1", "Side A", 1, 1))
            .unwrap();
        let tracks = idx.album_tracks(&src(), "al1").unwrap();
        assert_eq!(tracks.len(), 2);
        // Ordered by disc, then track number.
        assert_eq!(tracks[0].disc_number, Some(1));
        assert_eq!(tracks[1].disc_number, Some(2));
        let f = tracks[0].format.as_ref().unwrap();
        assert_eq!(f.codec, "flac");
        assert_eq!(f.bit_depth, Some(24));
        assert_eq!(f.sample_rate, Some(96000));
        assert_eq!(f.channels, Some(2));
        assert_eq!(f.bitrate_kbps, Some(1411));
    }

    #[test]
    fn bulk_track_upsert_in_transaction() {
        let idx = LibraryIndex::in_memory().unwrap();
        let tracks: Vec<Track> = (0..50)
            .map(|i| track(&format!("t{i}"), "al1", "T", 1, i))
            .collect();
        idx.upsert_tracks(&src(), &tracks).unwrap();
        assert_eq!(idx.album_tracks(&src(), "al1").unwrap().len(), 50);
    }

    #[test]
    fn normalization_gains_survive_roundtrip() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_album(&src(), &album("al1", "A1", "X"), Some("lib1"))
            .unwrap();
        // Realistic server values (dB): a quiet album needing boost, and a
        // track whose album gain the server never reported.
        let mut boosted = track("t1", "al1", "x", 1, 1);
        boosted.normalization_gain = Some(-6.2);
        boosted.album_normalization_gain = Some(2.18);
        let mut plain = track("t2", "al1", "y", 1, 2);
        plain.normalization_gain = Some(4.0);
        idx.upsert_tracks(&src(), &[boosted, plain]).unwrap();

        // f32 -> f64 -> f32 is exact, so assert equality without tolerance.
        let by_album = idx.album_tracks(&src(), "al1").unwrap();
        assert_eq!(by_album.len(), 2);
        assert_eq!(by_album[0].normalization_gain, Some(-6.2));
        assert_eq!(by_album[0].album_normalization_gain, Some(2.18));
        assert_eq!(by_album[1].normalization_gain, Some(4.0));
        assert_eq!(by_album[1].album_normalization_gain, None);

        // The library-wide join (queue source after a scan) must carry them too.
        let by_library = idx.library_tracks(&src(), "lib1", 0, 10).unwrap();
        assert_eq!(by_library.len(), 2);
        let t1 = by_library.iter().find(|t| t.id.as_str() == "t1").unwrap();
        assert_eq!(t1.normalization_gain, Some(-6.2));
        assert_eq!(t1.album_normalization_gain, Some(2.18));
    }

    #[test]
    fn library_tracks_join_through_albums() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_album(&src(), &album("al1", "A1", "X"), Some("lib1"))
            .unwrap();
        idx.upsert_album(&src(), &album("al2", "A2", "X"), Some("lib1"))
            .unwrap();
        idx.upsert_album(&src(), &album("al3", "A3", "X"), Some("lib2"))
            .unwrap();
        idx.upsert_tracks(
            &src(),
            &[track("t1", "al1", "x", 1, 1), track("t2", "al2", "y", 1, 1)],
        )
        .unwrap();
        idx.upsert_tracks(&src(), &[track("t3", "al3", "z", 1, 1)])
            .unwrap();
        assert_eq!(idx.library_track_count(&src(), "lib1").unwrap(), 2);
        assert_eq!(idx.library_tracks(&src(), "lib1", 0, 10).unwrap().len(), 2);
        assert_eq!(idx.library_track_count(&src(), "lib2").unwrap(), 1);
    }

    #[test]
    fn meta_watermark_roundtrips() {
        let idx = LibraryIndex::in_memory().unwrap();
        assert_eq!(idx.get_meta("cursor").unwrap(), None);
        idx.set_meta("cursor", "42").unwrap();
        assert_eq!(idx.get_meta("cursor").unwrap().as_deref(), Some("42"));
        idx.set_meta("cursor", "99").unwrap();
        assert_eq!(idx.get_meta("cursor").unwrap().as_deref(), Some("99"));
    }

    #[test]
    fn clear_empties_every_table() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_library(
            &src(),
            &Library {
                id: ItemId::new("lib1"),
                name: "L".into(),
            },
        )
        .unwrap();
        idx.upsert_album(&src(), &album("al1", "T", "X"), Some("lib1"))
            .unwrap();
        idx.upsert_artist(
            &src(),
            &Artist {
                id: ItemId::new("ar1"),
                source: SourceId::jellyfin("test-server"),
                name: "A".into(),
                album_count: None,
                biography: None,
                image_url: None,
            },
        )
        .unwrap();
        idx.upsert_track(&src(), &track("t1", "al1", "x", 1, 1))
            .unwrap();
        idx.clear().unwrap();
        assert!(idx.libraries(&src()).unwrap().is_empty());
        assert_eq!(idx.album_count(&src(), "lib1").unwrap(), 0);
        assert!(idx.artists(&src(), 0, 10).unwrap().is_empty());
        assert!(idx.album_tracks(&src(), "al1").unwrap().is_empty());
    }

    #[test]
    fn clear_source_only_touches_that_source() {
        let idx = LibraryIndex::in_memory().unwrap();
        let s1 = SourceId::jellyfin("server-a");
        let s2 = SourceId::jellyfin("server-b");
        idx.upsert_album(&s1, &album("a1", "A", "X"), Some("lib"))
            .unwrap();
        idx.upsert_album(&s2, &album("b1", "B", "X"), Some("lib"))
            .unwrap();
        idx.clear_source(&s1).unwrap();
        assert!(idx.albums(&s1, "lib", 0, 10).unwrap().is_empty());
        assert_eq!(idx.albums(&s2, "lib", 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn separate_sources_do_not_collide() {
        let idx = LibraryIndex::in_memory().unwrap();
        let s1 = SourceId::jellyfin("server-a");
        let s2 = SourceId::jellyfin("server-b");
        idx.upsert_album(&s1, &album("same-id", "On A", "X"), Some("lib"))
            .unwrap();
        idx.upsert_album(&s2, &album("same-id", "On B", "X"), Some("lib"))
            .unwrap();
        assert_eq!(idx.albums(&s1, "lib", 0, 10).unwrap()[0].title, "On A");
        assert_eq!(idx.albums(&s2, "lib", 0, 10).unwrap()[0].title, "On B");
    }

    fn artist(id: &str, name: &str) -> Artist {
        Artist {
            id: ItemId::new(id),
            source: SourceId::jellyfin("test-server"),
            name: name.into(),
            album_count: None,
            biography: None,
            image_url: None,
        }
    }

    #[test]
    fn artists_without_albums_are_filtered_out() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_artists(
            &src(),
            &[
                artist("ar1", "Real Artist"),
                artist("ar2", "Festival Lineup"),
                artist("ar3", "Solo"),
            ],
        )
        .unwrap();
        // Nothing reconciled yet: the browse queries see no artists at all.
        assert!(idx.artists(&src(), 0, 10).unwrap().is_empty());
        assert_eq!(idx.artist_count(&src()).unwrap(), 0);

        // Scan-end reconciliation flags the artists that have albums.
        idx.set_artist_album_presence(&src(), &[ItemId::new("ar1"), ItemId::new("ar3")])
            .unwrap();
        let names: Vec<String> = idx
            .artists(&src(), 0, 10)
            .unwrap()
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, vec!["Real Artist".to_string(), "Solo".to_string()]);
        assert_eq!(idx.artist_count(&src()).unwrap(), 2);

        // A later scan with a different tie set clears stale flags.
        idx.set_artist_album_presence(&src(), &[ItemId::new("ar2")])
            .unwrap();
        assert_eq!(idx.artist_count(&src()).unwrap(), 1);
        assert_eq!(
            idx.artists(&src(), 0, 10).unwrap()[0].name,
            "Festival Lineup"
        );
    }

    #[test]
    fn all_and_by_id_lookups_cover_unfiltered_rows() {
        let idx = LibraryIndex::in_memory().unwrap();
        idx.upsert_album(&src(), &album("al1", "First", "A"), Some("lib1"))
            .unwrap();
        idx.upsert_album(&src(), &album("al2", "Second", "B"), Some("lib2"))
            .unwrap();
        idx.upsert_track(&src(), &track("t1", "al1", "One", 1, 1))
            .unwrap();

        assert_eq!(idx.all_albums(&src()).unwrap().len(), 2);
        assert_eq!(idx.all_tracks(&src()).unwrap().len(), 1);
        assert_eq!(
            idx.album_by_id(&src(), "al2").unwrap().unwrap().title,
            "Second"
        );
        assert!(idx.album_by_id(&src(), "nope").unwrap().is_none());
        assert_eq!(idx.track_by_id(&src(), "t1").unwrap().unwrap().title, "One");
        assert!(idx.track_by_id(&src(), "nope").unwrap().is_none());
    }

    #[test]
    fn legacy_database_gains_has_albums_column() {
        let path =
            std::env::temp_dir().join(format!("impulse-index-legacy-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            // Simulate a v1 database: artists table without has_albums.
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE artists (
                     source TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL,
                     album_count INTEGER, biography TEXT, image_url TEXT,
                     PRIMARY KEY (source, id)
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO artists (source, id, name) VALUES (?1, 'ar1', 'Old Artist')",
                params![src().to_string()],
            )
            .unwrap();
        }
        {
            // Reopening migrates the table; the row starts unflagged (hidden)
            // until a scan reconciles it.
            let idx = LibraryIndex::open(&path).unwrap();
            assert!(idx.artists(&src(), 0, 10).unwrap().is_empty());
            idx.set_artist_album_presence(&src(), &[ItemId::new("ar1")])
                .unwrap();
            assert_eq!(idx.artists(&src(), 0, 10).unwrap()[0].name, "Old Artist");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_database_gains_normalization_columns() {
        let path = std::env::temp_dir().join(format!(
            "impulse-index-legacy-tracks-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        {
            // Simulate a pre-v3 database: tracks table without the gain columns.
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (
                     source TEXT NOT NULL, id TEXT NOT NULL, album_id TEXT,
                     title TEXT NOT NULL, track_number INTEGER, disc_number INTEGER,
                     duration_ms INTEGER NOT NULL DEFAULT 0,
                     album TEXT NOT NULL DEFAULT '', artist TEXT NOT NULL DEFAULT '',
                     artist_id TEXT, year INTEGER, genre TEXT, image_url TEXT,
                     format_codec TEXT, format_bit_depth INTEGER,
                     format_sample_rate INTEGER, format_channels INTEGER,
                     format_bitrate INTEGER,
                     PRIMARY KEY (source, id)
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tracks (source, id, album_id, title, duration_ms, album, artist)
                 VALUES (?1, 't1', 'al1', 'Old Track', 200000, 'Album', 'Artist')",
                params![src().to_string()],
            )
            .unwrap();
        }
        {
            // Reopening patches the columns in; the legacy row reads back with
            // no gain (play unaltered), and a fresh upsert persists them.
            let idx = LibraryIndex::open(&path).unwrap();
            let tracks = idx.album_tracks(&src(), "al1").unwrap();
            assert_eq!(tracks.len(), 1);
            assert_eq!(tracks[0].normalization_gain, None);
            assert_eq!(tracks[0].album_normalization_gain, None);

            let mut updated = tracks[0].clone();
            updated.album_normalization_gain = Some(-8.6);
            idx.upsert_tracks(&src(), &[updated]).unwrap();
            let tracks = idx.album_tracks(&src(), "al1").unwrap();
            assert_eq!(tracks[0].album_normalization_gain, Some(-8.6));
        }
        let _ = std::fs::remove_file(&path);
    }
}
