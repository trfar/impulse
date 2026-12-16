//! Disk-backed, byte-budgeted LRU image cache for the `img` elements, scoped
//! with [`image_cache`].
//!
//! Two bounds matter on a large library:
//!
//! * **RAM** — without a scoped cache, `img` falls back to the app-wide asset
//!   cache, an unbounded map: every artwork scrolled past stays in RAM and on the
//!   GPU for the life of the process. This cache instead keeps a hard cap on the
//!   *decoded byte size* it holds (see [`DEFAULT_BUDGET_BYTES`]). When a load
//!   would push it over, the least-recently-used images are released — their CPU
//!   pixel buffers drop with the cache entry and their GPU atlas tiles are
//!   removed with [`App::drop_image`] — so scroll-time RSS stays flat no matter
//!   how many albums the library holds.
//!
//!   A *byte* budget rather than an item count is deliberate: artwork sizes vary
//!   (a 400 px sleeve is ~640 KB decoded, a 128 px thumb ~64 KB), so a fixed item
//!   count gives no predictable RAM ceiling. Budgeting bytes bounds the thing we
//!   actually care about — memory — and adapts automatically: a grid of small
//!   thumbnails simply keeps more of them.
//!
//! * **Network isolation** — scrolling must never touch the network. URL
//!   artwork is served exclusively from the on-disk cache
//!   (`~/.cache/impulse/images`), and the only writer is the library scan's
//!   pre-warm phase (see [`crate::app::scan`]). A cover whose bytes are not on
//!   disk yet resolves to an error right away, so the `img` element draws its
//!   fallback placeholder instead — no fetch, no decode, no round-trip. A miss
//!   is recorded in a negative cache (see [`impulse_server::ImageCache`]) so the
//!   render path never re-`stat`s an absent file every frame; the scan's write
//!   clears the entry, so once the file lands the next layout picks it up and
//!   nothing needs restarting.
//!
//! The disk key is the image URL with the `ApiKey` query param stripped, so the
//! auth token never touches disk and the cache stays valid across logins.
//! Decoding always goes through gpui's own loader (pointed at the cached file via
//! `Resource::Path`), so every codec gpui supports works and nothing is
//! re-implemented here.
//!
//! # Eviction safety
//!
//! gpui repaints an `img` from the cache every frame and does not retain the
//! decoded image across frames, so releasing an image that is *off-screen* is
//! always safe: the next time it scrolls into view it is simply re-loaded. The
//! one hazard is releasing an image that is still being painted this frame — its
//! atlas tile would vanish mid-draw ("texture must exist" in the wgpu atlas). The
//! LRU keeps the visible covers (re-touched on every layout/paint) at the MRU end,
//! so as long as the budget comfortably exceeds the decoded size of the on-screen
//! covers, only cold, scrolled-past images are ever evicted. [`DEFAULT_BUDGET_BYTES`]
//! is sized with that headroom in mind; lowering it near the visible-set size
//! risks the panic above.

use futures::FutureExt;
use gpui::{
    context::AppContextEntity, hash, App, Asset, Entity, ImageCache, ImageCacheError,
    ImageCacheItem, ImageLoadingTask, ImgResourceLoader, RenderImage, Resource, Window,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Maximum decoded image bytes held in RAM (CPU pixel buffers).
///
/// This is a ceiling, not a target: the cache only grows toward it while you keep
/// scrolling new artwork. 32 MiB holds ~82 album sleeves (a 320 px sleeve is
/// ~410 KB decoded), which comfortably exceeds the on-screen set on a 2K
/// fullscreen window (~35 visible albums, ~14 MB decoded) with a 2.3× safety
/// margin. The LRU keeps the painted set resident so only scrolled-past covers
/// are ever released. That headroom matters for safety, not just smoothness: as
/// long as the whole on-screen set fits under the ceiling, a cover that is being
/// painted can never have its GPU tile yanked out from under it (see "Eviction
/// safety" above).
///
/// The budget is sized against the *drawn* image size (album art is capped at
/// 320 px, ~410 KB decoded), so it holds more covers than an equivalent larger
/// budget of full-size art would. The on-disk cache backs this, so an evicted
/// cover only costs a local read + decode to bring back. Override with
/// `IMPULSE_IMAGE_CACHE_BYTES` for tuning.
const DEFAULT_BUDGET_BYTES: u64 = 24 * 1024 * 1024;

/// Maximum decoded image bytes held in RAM by the *hi-res* (player-mode) cache.
///
/// Hi-res sleeves are requested at [`impulse_server::HI_RES_MAX_SIDE`] (1200px),
/// so one decoded cover costs up to ~5.8 MB — 16 MiB holds two or three, which
/// is all the player needs (one big sleeve on screen, one in flight while the
/// next track's art loads). The thumb cache keeps the grid's 24 MiB; the two
/// budgets are independent entities over independent disk caches.
const DEFAULT_HIRES_BUDGET_BYTES: u64 = 16 * 1024 * 1024;

/// Max distinct disk-miss keys reported to stderr. A miss means the artwork was
/// never pre-warmed by the scan (or the disk key drifted); logging the first few
/// lets that root cause be fixed instead of silently papered over by the negative
/// cache. Bounded so it can never become a log storm — the negative cache already
/// ensures each distinct key reaches the miss path at most once per session.
const MISS_LOG_CAP: usize = 20;

pub struct BoundedImageCache {
    items: HashMap<u64, ImageCacheItem>,
    /// Oldest first; keys of [`Self::items`].
    lru: VecDeque<u64>,
    /// Decoded-byte ceiling; see [`DEFAULT_BUDGET_BYTES`].
    budget_bytes: u64,
    /// Decoded byte size of each tracked (loaded) image, keyed like [`Self::items`].
    /// Only images whose load has finished are present; in-flight loads contribute
    /// nothing until they resolve and are read back through a cache hit.
    bytes: HashMap<u64, u64>,
    /// Running sum of [`Self::bytes`], kept in sync on track/untrack so the
    /// eviction check is O(1) instead of rescanning every entry.
    current_bytes: u64,
    /// On-disk cache of the raw image bytes, keyed by a stable hash of the URL
    /// minus its `ApiKey` param.
    disk: impulse_server::ImageCache,
    /// Distinct disk-miss keys already reported to stderr (see [`MISS_LOG_CAP`]).
    logged_miss_keys: HashSet<String>,
    /// Total `load()` calls served by *this* cache instance. Instance-scoped so
    /// tests can attribute loads to a specific cache even when several exist.
    #[cfg(test)]
    loads: std::sync::atomic::AtomicU64,
}

impl BoundedImageCache {
    pub fn new(budget_bytes: u64, disk: impulse_server::ImageCache) -> Self {
        Self {
            items: HashMap::default(),
            lru: VecDeque::new(),
            budget_bytes: budget_bytes.max(1),
            bytes: HashMap::default(),
            current_bytes: 0,
            disk,
            logged_miss_keys: HashSet::default(),
            #[cfg(test)]
            loads: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// `load()` calls served by this cache so far (see [`Self::loads`]).
    #[cfg(test)]
    pub fn load_calls(&self) -> u64 {
        self.loads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Creates the cache as an app entity; decoded images are dropped from the
    /// windows when the entity is released. `disk` is the shared on-disk cache
    /// (the same instance the scan worker writes through, so a scan `put`
    /// clears this loader's negative-cache entries). The byte budget resolves
    /// env `IMPULSE_IMAGE_CACHE_BYTES` → `cache.image_budget_bytes` in the
    /// config file → [`DEFAULT_BUDGET_BYTES`].
    pub fn entity(cx: &mut App, disk: impulse_server::ImageCache) -> Entity<Self> {
        let budget = crate::config::resolve_u64(
            "IMPULSE_IMAGE_CACHE_BYTES",
            crate::config::load().cache.image_budget_bytes,
            DEFAULT_BUDGET_BYTES,
        );
        Self::with_budget(cx, disk, budget)
    }

    /// Creates the hi-res (player-mode) cache entity: same LRU machinery, but
    /// sized for 1200px sleeves (see [`DEFAULT_HIRES_BUDGET_BYTES`]) and over
    /// the separate `images-hi` disk cache, so full-size art never competes
    /// with grid thumbnails for the thumb budget. Budget resolves env
    /// `IMPULSE_HIRES_CACHE_BYTES` → `cache.hires_budget_bytes` in the config
    /// file → [`DEFAULT_HIRES_BUDGET_BYTES`].
    pub fn hires_entity(cx: &mut App, disk: impulse_server::ImageCache) -> Entity<Self> {
        let budget = crate::config::resolve_u64(
            "IMPULSE_HIRES_CACHE_BYTES",
            crate::config::load().cache.hires_budget_bytes,
            DEFAULT_HIRES_BUDGET_BYTES,
        );
        Self::with_budget(cx, disk, budget)
    }

    fn with_budget(
        cx: &mut App,
        disk: impulse_server::ImageCache,
        budget_bytes: u64,
    ) -> Entity<Self> {
        let e = cx.new(|_cx| Self::new(budget_bytes, disk));
        cx.observe_release(&e, |cache, cx| {
            for (_, mut item) in std::mem::take(&mut cache.items) {
                if let Some(Ok(image)) = item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        e
    }

    fn touch(&mut self, key: u64) {
        if let Some(pos) = self.lru.iter().position(|k| *k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key);
    }

    /// Records the decoded size of `image` under `key` the first time it is seen
    /// loaded. Idempotent: a key already tracked keeps its original size, so
    /// repeated cache hits never double-count.
    fn track(&mut self, key: u64, image: &RenderImage) {
        if let std::collections::hash_map::Entry::Vacant(slot) = self.bytes.entry(key) {
            let bytes = decoded_bytes(image);
            slot.insert(bytes);
            self.current_bytes += bytes;
        }
    }

    /// Forgets `key`'s decoded size, subtracting it from the running total. A
    /// no-op for keys that were never tracked (still-loading entries).
    fn untrack(&mut self, key: u64) {
        if let Some(bytes) = self.bytes.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(bytes);
        }
    }

    /// Releases the least-recently-used entries (CPU pixel buffers and GPU atlas
    /// tiles) until the decoded size is back within the byte budget.
    ///
    /// Always keeps at least one entry so a single image larger than the budget
    /// is retained rather than thrashed (re-loaded on every frame). See the
    /// module-level "Eviction safety" note for why the budget must exceed the
    /// on-screen set.
    fn evict(&mut self, window: &mut Window, cx: &mut App) {
        while self.current_bytes > self.budget_bytes && self.items.len() > 1 {
            let Some(key) = self.lru.pop_front() else {
                break;
            };
            if let Some(mut item) = self.items.remove(&key) {
                // Drop the GPU atlas tile (a no-op if it was never painted), then
                // forget its byte accounting. Dropping `item` releases the CPU
                // pixel buffer once this is the last reference.
                if let Some(Ok(image)) = item.get() {
                    cx.drop_image(image, Some(window));
                }
                self.untrack(key);
            }
        }
    }

    /// Resolve a URL source to its on-disk cache file and key, or `None` for
    /// non-URL sources (paths, embedded assets), which skip the disk layer
    /// entirely. The key is returned alongside the path so the caller can consult
    /// and update the negative cache.
    fn disk_source(&self, source: &Resource) -> Option<(String, PathBuf)> {
        let url = match source {
            Resource::Uri(uri) => uri.as_ref().to_string(),
            _ => return None,
        };
        let key = impulse_server::ImageCache::key_for_url(&url);
        let path = self.disk.path(&key);
        Some((key, path))
    }

    /// Record a freshly started background load, schedule the repaint that will
    /// pick it up, and return `None` ("still loading") for the caller.
    fn start_load(
        &mut self,
        key: u64,
        task: ImageLoadingTask,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.touch(key);
        self.items
            .insert(key, ImageCacheItem::Loading(task.clone()));
        self.evict(window, cx);

        let entity = window.current_view();
        window
            .spawn(cx, {
                async move |cx| {
                    _ = task.await;
                    cx.on_next_frame(move |_, cx| {
                        cx.notify(entity);
                    });
                }
            })
            .detach();

        None
    }
}

impl ImageCache for BoundedImageCache {
    fn load(
        &mut self,
        source: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        #[cfg(test)]
        self.loads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let key = hash(source);
        // Pull the cached result out first: `item.get()` returns an owned
        // value, and ending the `self.items` borrow here lets the
        // bookkeeping calls below (touch/track/evict) take `&mut self`.
        let hit = self.items.get_mut(&key).map(|item| item.get());
        if let Some(result) = hit {
            self.touch(key);
            // A hit may be the first read of a just-finished load; start tracking
            // its decoded size so the budget accounts for it.
            if let Some(Ok(image)) = &result {
                self.track(key, image);
            }
            // Enforce the ceiling here as well as on misses: loads finish in the
            // background and are only accounted for when first read back, so
            // `current_bytes` can drift over budget between misses. Evicting on
            // every hit (a cheap O(1) check while under budget) keeps the cap tight.
            self.evict(window, cx);
            return result;
        }

        // Miss. URL sources are disk-only: the library scan's pre-warm is the
        // sole writer of the cache, so a missing file resolves to an error right
        // away and the `img` element draws its fallback placeholder — scrolling
        // never fetches from the network. The first miss for a key is recorded in
        // the negative cache so later frames skip the `stat` entirely; the scan's
        // write clears it, so once the file lands the next layout picks it up
        // without a restart.
        if let Some((disk_key, disk_path)) = self.disk_source(source) {
            // Negative cache: this file was already confirmed absent this session,
            // so skip the `stat` and resolve to the placeholder without touching
            // the filesystem. The scan's `put` clears the entry the moment the
            // bytes land, so the next frame picks them up.
            if self.disk.is_known_missing(&disk_key) {
                return Some(Err(ImageCacheError::from(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "artwork not in disk cache; waiting for library scan",
                ))));
            }
            if !disk_path.exists() {
                self.disk.note_missing(&disk_key);
                // Report the first few distinct missing keys (ApiKey redacted) so
                // the root cause — art the scan never pre-warmed, or a key drift —
                // can be fixed rather than hidden by the negative cache.
                if self.logged_miss_keys.len() < MISS_LOG_CAP
                    && self.logged_miss_keys.insert(disk_key.clone())
                {
                    let url = match source {
                        Resource::Uri(uri) => impulse_server::ImageCache::redact_url(uri.as_ref()),
                        _ => String::new(),
                    };
                    eprintln!("[impulse][img-miss] artwork absent from disk cache: key={disk_key} url={url}");
                }
                return Some(Err(ImageCacheError::from(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "artwork not in disk cache; waiting for library scan",
                ))));
            }
            // Decode from the cached file via gpui's loader (it reads + decodes
            // the bytes) on the background executor.
            let decode = <ImgResourceLoader as Asset>::load(Resource::from(disk_path), cx);
            let task: ImageLoadingTask = cx.background_executor().spawn(decode).shared();
            return self.start_load(key, task, window, cx);
        }

        // Non-URL source (path, embedded asset): gpui's loader directly, no disk
        // tier.
        let fut = <ImgResourceLoader as Asset>::load(source.clone(), cx);
        let task: ImageLoadingTask = cx.background_executor().spawn(fut).shared();
        self.start_load(key, task, window, cx)
    }
}

/// Decoded size of a [`RenderImage`] in bytes: every frame is `width * height * 4`
/// bytes of packed BGRA.
fn decoded_bytes(image: &RenderImage) -> u64 {
    let mut bytes = 0u64;
    for frame in 0..image.frame_count() {
        let size = image.size(frame);
        bytes += (size.width.0.max(0) as u64) * (size.height.0.max(0) as u64) * 4;
    }
    bytes
}
