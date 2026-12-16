//! On-disk cache for fetched artwork.
//!
//! A large library means thousands of images; re-downloading all of them on
//! every launch is wasteful and makes scrolling back to already-seen albums
//! slow. This caches raw image bytes on disk keyed by item id, so a relaunch
//! (or scrolling back) reads locally instead of hitting the network.
//!
//! Note: this removes *network* cost, not RAM. Only-visible-texture memory is
//! the job of a virtualized grid; the two are complementary.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The base cache directory: the platform cache directory — `$XDG_CACHE_HOME`
/// (or `~/.cache`) on Linux, `~/Library/Caches` on macOS.
fn cache_base() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// A best-effort on-disk cache for image bytes.
///
/// Reads/writes are plain `std::fs` (small files, called from background tasks,
/// so blocking IO is acceptable and we avoid pulling in async-fs). Failures are
/// never fatal: a cache miss just falls through to the network, and a failed
/// write is ignored.
#[derive(Debug, Clone)]
pub struct ImageCache {
    dir: PathBuf,
    /// Disk keys confirmed absent from the cache directory.
    ///
    /// The render path must never `stat()` a known-missing file on every frame:
    /// a full-library scroll would otherwise re-open thousands of absent files
    /// per second (a syscall storm, not a cache problem). A miss records the key
    /// here and the UI loader skips the `stat` for it; the scan worker's `put`
    /// removes the key the moment the bytes land, so the next frame re-checks and
    /// loads. The set is shared across every clone — the scan worker and the UI
    /// loader each hold a clone of the same cache — so a write in one un-blocks
    /// reads in the other without any extra plumbing.
    missing: Arc<Mutex<HashSet<String>>>,
}

impl ImageCache {
    /// Open (without creating) a cache rooted at `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            missing: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The standard platform cache directory: `$XDG_CACHE_HOME/impulse/images`,
    /// falling back to `~/.cache/impulse/images`.
    pub fn default_dir() -> PathBuf {
        cache_base().join("impulse").join("images")
    }

    /// Directory for the hi-res (player-mode) art cache: same base, separate
    /// subdirectory. Full-size covers have a different fidelity target and a
    /// different RAM budget than grid thumbnails, so their bytes never mix —
    /// two [`ImageCache`] instances over two directories, each with its own
    /// negative cache.
    pub fn hi_res_default_dir() -> PathBuf {
        cache_base().join("impulse").join("images-hi")
    }

    /// Open a cache at [`ImageCache::default_dir`].
    pub fn open_default() -> Self {
        Self::open(Self::default_dir())
    }

    /// The directory this cache writes into.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file path this cache uses for `key`.
    ///
    /// Exposed so callers that read the bytes directly (e.g. an image loader that
    /// hands gpui a [`gpui::Resource::Path`]) can point at the exact cached file
    /// instead of re-deriving the sanitized name and risking a mismatch.
    pub fn path(&self, key: &str) -> PathBuf {
        self.path_for(key)
    }

    /// Map a cache key to a filesystem-safe file name. Keys are item ids (which
    /// the server controls), but we sanitize anyway so a hostile or malformed
    /// key can never escape the cache directory. Only alphanumeric, `-`, and
    /// `_` survive; everything else (including `/`, `\`, and `.`) becomes `_`,
    /// so neither path separators nor `..` can appear in the file name. The
    /// `.img` extension is appended here, not taken from the key.
    fn path_for(&self, key: &str) -> PathBuf {
        let safe: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.join(format!("{safe}.img"))
    }

    /// Return the cached bytes for `key`, or `None` if absent/unreadable.
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.path_for(key)).ok()?;
        if bytes.is_empty() {
            None
        } else {
            Some(bytes)
        }
    }

    /// True when `key` was previously confirmed absent from disk. Callers skip
    /// the filesystem `stat` entirely for these keys, turning a per-frame
    /// syscall into an in-memory hash lookup. A poisoned lock fails open (treat
    /// as "not known missing") so a stale entry can never wedge the UI.
    pub fn is_known_missing(&self, key: &str) -> bool {
        self.missing
            .lock()
            .map(|s| s.contains(key))
            .unwrap_or(false)
    }

    /// Record that `key` is absent from disk so future lookups skip the `stat`.
    /// Cleared automatically by [`Self::put`] once the bytes are written.
    pub fn note_missing(&self, key: &str) {
        if let Ok(mut s) = self.missing.lock() {
            s.insert(key.to_string());
        }
    }

    /// The disk key for an image URL: a stable hash of the URL with the
    /// `ApiKey` query param stripped, so the token never touches disk and the
    /// cache stays valid across logins. Shared by the loader (which reads) and
    /// the scan worker (which pre-warms), so both agree on file names.
    pub fn key_for_url(url: &str) -> String {
        stable_hash_hex(&strip_api_key(url))
    }

    /// The URL with the `ApiKey` query param stripped — safe to log or display.
    /// Exposed so diagnostics (e.g. reporting a disk-miss) can name the missing
    /// artwork without ever leaking the auth token.
    pub fn redact_url(url: &str) -> String {
        strip_api_key(url)
    }

    /// The file path backing `url` in this cache.
    pub fn path_for_url(&self, url: &str) -> PathBuf {
        self.path_for(&Self::key_for_url(url))
    }

    /// True when raw bytes for `url` are already on disk.
    pub fn contains_url(&self, url: &str) -> bool {
        self.path_for_url(url).exists()
    }

    /// Store `bytes` under `key`, creating the cache directory if needed.
    /// Best-effort: IO errors (full disk, read-only fs) are ignored.
    pub fn put(&self, key: &str, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.path_for(key), bytes);
        // The bytes now exist; drop any negative-cache entry so the next frame
        // re-checks (and loads) instead of short-circuiting to a placeholder.
        if let Ok(mut s) = self.missing.lock() {
            s.remove(key);
        }
    }
}

/// Strip the `ApiKey` query param from a URL so the disk key is stable across
/// logins (and the token is never written to disk). Everything else is kept, so
/// different `maxWidth`/`maxHeight` requests stay distinct cache entries.
fn strip_api_key(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|param| !param.starts_with("ApiKey="))
        .collect();
    if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

/// A stable 64-bit hash (FNV-1a) rendered as hex, used as the on-disk cache key.
/// Not cryptographic and not required to be stable across Rust versions — a
/// mismatch just means a cache miss, never a wrong image.
fn stable_hash_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("impulse-cache-tests").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn put_then_get_roundtrips() {
        let cache = ImageCache::open(temp_dir("roundtrip"));
        assert!(cache.get("album1").is_none());
        cache.put("album1", b"fake-image-bytes");
        assert_eq!(cache.get("album1").unwrap(), b"fake-image-bytes");
    }

    #[test]
    fn get_missing_returns_none() {
        let cache = ImageCache::open(temp_dir("missing"));
        assert!(cache.get("nope").is_none());
    }

    #[test]
    fn negative_cache_records_and_put_clears() {
        let cache = ImageCache::open(temp_dir("negcache"));
        assert!(!cache.is_known_missing("absent"));
        cache.note_missing("absent");
        assert!(cache.is_known_missing("absent"));
        // A write clears the negative entry so the next lookup re-checks disk.
        cache.put("absent", b"bytes");
        assert!(!cache.is_known_missing("absent"));
        // ...and the bytes are now a hit, not a placeholder.
        assert_eq!(cache.get("absent").unwrap(), b"bytes");
    }

    #[test]
    fn negative_cache_is_shared_across_clones() {
        // The scan worker and the UI loader each hold a clone of the same cache;
        // a put through one must clear the negative entry seen by the other.
        // This is the miss -> scan-write -> hit path that must not need restart.
        let loader = ImageCache::open(temp_dir("negshare"));
        let scan = loader.clone();
        loader.note_missing("k");
        assert!(loader.is_known_missing("k"));
        scan.put("k", b"bytes");
        assert!(!loader.is_known_missing("k"));
        assert_eq!(loader.get("k").unwrap(), b"bytes");
    }

    #[test]
    fn put_overwrites() {
        let cache = ImageCache::open(temp_dir("overwrite"));
        cache.put("k", b"first");
        cache.put("k", b"second");
        assert_eq!(cache.get("k").unwrap(), b"second");
    }

    #[test]
    fn empty_bytes_are_not_cached() {
        let cache = ImageCache::open(temp_dir("empty"));
        cache.put("k", b"");
        assert!(cache.get("k").is_none());
    }

    #[test]
    fn key_cannot_escape_cache_dir() {
        let cache = ImageCache::open(temp_dir("traversal"));
        // A malicious key must be neutralized, not used as a path.
        cache.put("../../evil", b"x");
        let path = cache.path_for("../../evil");
        assert!(path.starts_with(cache.dir()), "escaped dir: {path:?}");
        assert!(!path.to_string_lossy().contains(".."));
        // And it round-trips under the sanitized name.
        assert_eq!(cache.get("../../evil").unwrap(), b"x");
    }

    #[test]
    fn default_dir_is_under_cache_home() {
        let dir = ImageCache::default_dir();
        let s = dir.to_string_lossy();
        assert!(s.contains("impulse"), "{s}");
        assert!(s.contains("images"), "{s}");
    }

    #[test]
    fn hi_res_dir_is_separate_from_thumb_dir() {
        let hi = ImageCache::hi_res_default_dir();
        let thumb = ImageCache::default_dir();
        assert_ne!(hi, thumb);
        let s = hi.to_string_lossy();
        assert!(s.contains("images-hi"), "{s}");
    }

    #[test]
    fn url_keys_strip_api_key_and_stay_distinct() {
        let cache = ImageCache::open(temp_dir("url-keys"));
        let a = "https://srv/Items/x/Primary?maxWidth=320&ApiKey=secret";
        let b = "https://srv/Items/x/Primary?maxWidth=320";
        assert_eq!(ImageCache::key_for_url(a), ImageCache::key_for_url(b));
        assert_eq!(
            cache.path_for_url(a),
            cache.path_for_url("https://srv/Items/x/Primary?maxWidth=320")
        );
        let c = "https://srv/Items/y/Primary?maxWidth=320";
        assert_ne!(ImageCache::key_for_url(a), ImageCache::key_for_url(c));
        assert!(!cache.contains_url(a));
        cache.put(&ImageCache::key_for_url(a), b"bytes");
        assert!(cache.contains_url(a));
        assert_eq!(cache.get(&ImageCache::key_for_url(b)).unwrap(), b"bytes");
    }
}
