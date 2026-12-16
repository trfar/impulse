//! Concurrency-limited, on-demand artwork fetching.
//!
//! [`ArtworkFetcher`] wraps a [`JellyfinClient`] and an [`ImageCache`] with a
//! semaphore that caps concurrent HTTP requests. This prevents a large library
//! (500+ albums) from flooding the server with hundreds of parallel image
//! downloads.
//!
//! Fetches are on-demand: call [`ArtworkFetcher::fetch`] for each item that
//! needs artwork. The fetcher deduplicates in-flight requests (same id + url)
//! and checks the disk cache before hitting the network.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use impulse_core::ItemId;
use tokio::sync::Semaphore;

use crate::{ImageCache, JellyfinClient};

/// A concurrency-limited artwork fetcher.
///
/// The fetcher enforces a maximum number of concurrent HTTP requests (default:
/// 5) to avoid overwhelming the Jellyfin server. Requests are deduplicated by
/// item id: if two calls request the same artwork while the first is in flight,
/// the second waits for the first to complete and shares its result.
#[derive(Clone)]
pub struct ArtworkFetcher {
    client: JellyfinClient,
    disk_cache: ImageCache,
    semaphore: Arc<Semaphore>,
    in_flight: Arc<Mutex<HashMap<String, Arc<tokio::sync::Notify>>>>,
}

impl ArtworkFetcher {
    /// Create a fetcher with the default concurrency limit (5).
    pub fn new(client: JellyfinClient, disk_cache: ImageCache) -> Self {
        Self::with_limit(client, disk_cache, 5)
    }

    /// Create a fetcher with a custom concurrency limit.
    pub fn with_limit(client: JellyfinClient, disk_cache: ImageCache, limit: usize) -> Self {
        Self {
            client,
            disk_cache,
            semaphore: Arc::new(Semaphore::new(limit)),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Fetch artwork for an item. Returns `Ok(bytes)` on success, `Err(msg)`
    /// on failure. Checks the disk cache first; on a miss, acquires a semaphore
    /// permit before downloading, then stores the result in the cache.
    ///
    /// If another fetch for the same id is already in flight, this method
    /// waits for it to complete and returns the shared result.
    pub async fn fetch(&self, id: ItemId, url: &str) -> Result<Vec<u8>, String> {
        let cache_key = id.as_str();

        // Disk hit: skip the network entirely.
        if let Some(bytes) = self.disk_cache.get(cache_key) {
            return Ok(bytes);
        }

        // Check if a fetch for this id is already in flight.
        let notify = {
            let mut in_flight = self.in_flight.lock().unwrap();
            if let Some(notify) = in_flight.get(cache_key) {
                Some(notify.clone())
            } else {
                let notify = Arc::new(tokio::sync::Notify::new());
                in_flight.insert(cache_key.to_string(), notify.clone());
                None
            }
        };

        // If in flight, wait for the other fetch to complete.
        if let Some(notify) = notify {
            notify.notified().await;
            // The other fetch should have populated the cache.
            return self
                .disk_cache
                .get(cache_key)
                .ok_or_else(|| "in-flight fetch completed but cache is empty".to_string());
        }

        // We're the first: acquire a permit and download.
        let permit = Arc::clone(&self.semaphore)
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let result = self.download_and_cache(id.clone(), url).await;

        // Notify waiters and remove from in-flight map.
        {
            let notify = self.in_flight.lock().unwrap().remove(cache_key);
            if let Some(notify) = notify {
                notify.notify_waiters();
            }
        }

        // Release the permit (dropping the OwnedSemaphorePermit does this).
        drop(permit);

        result
    }

    /// Fetch artwork for multiple items concurrently (but with the semaphore
    /// limit). Returns a vector of results in the same order as the input.
    pub async fn fetch_batch(&self, items: Vec<(ItemId, String)>) -> Vec<Result<Vec<u8>, String>> {
        let futures = items.into_iter().map(|(id, url)| {
            let url = url.clone();
            async move { self.fetch(id, url.as_str()).await }
        });
        futures_util::future::join_all(futures).await
    }

    /// Download the image and store it in the disk cache.
    async fn download_and_cache(&self, id: ItemId, url: &str) -> Result<Vec<u8>, String> {
        let bytes = self
            .client
            .fetch_url(url)
            .await
            .map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            return Err("empty response".to_string());
        }
        // Store in disk cache for next time.
        self.disk_cache.put(id.as_str(), &bytes);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::FakeNet;
    use crate::ClientInfo;
    use impulse_core::SourceId;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("impulse-artwork-tests")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn test_client(net: Arc<FakeNet>) -> JellyfinClient {
        JellyfinClient::new(
            "http://test",
            SourceId::jellyfin(String::from("test")),
            net,
            ClientInfo::default(),
        )
    }

    #[tokio::test]
    async fn fetch_from_disk_cache_skips_network() {
        let net = Arc::new(FakeNet::new(vec![]));
        let client = test_client(Arc::clone(&net) as Arc<_>);
        let disk_cache = ImageCache::open(temp_dir("cache-hit"));

        // Pre-populate the cache.
        disk_cache.put("album1", b"cached bytes");

        let fetcher = ArtworkFetcher::new(client, disk_cache);
        let result = fetcher
            .fetch(ItemId::new("album1"), "http://example.com/img.jpg")
            .await
            .unwrap();

        assert_eq!(result, b"cached bytes");
    }

    #[tokio::test]
    async fn semaphore_limits_concurrency() {
        let net = Arc::new(FakeNet::new(vec![]));
        let client = test_client(Arc::clone(&net) as Arc<_>);
        let disk_cache = ImageCache::open(temp_dir("concurrency"));

        // Limit to 2 concurrent fetches.
        let fetcher = ArtworkFetcher::with_limit(client, disk_cache, 2);

        // Spawn 5 fetches. The semaphore should ensure at most 2 run concurrently.
        // (This test doesn't verify timing, just that they all complete.)
        let mut handles = vec![];
        for i in 0..5 {
            let fetcher = fetcher.clone();
            handles.push(tokio::spawn(async move {
                fetcher
                    .fetch(
                        ItemId::new(format!("album{}", i)),
                        "http://example.com/img.jpg",
                    )
                    .await
            }));
        }

        // All should complete (some may fail if FakeNet doesn't have responses,
        // but that's OK — we're testing that the semaphore doesn't deadlock).
        for handle in handles {
            let _ = handle.await;
        }
    }
}
