//! The Jellyfin client. Holds a server URL, an injected [`Net`], and the
//! current token. All library methods are async and music-only.

use std::sync::Arc;
use std::time::Duration;

use impulse_core::{Album, Artist, Library, SourceId, Track};

use crate::auth::{
    media_browser_header, with_api_key, AuthenticateByNameRequest, AuthenticationResult, ClientInfo,
};
use crate::dto::ItemsResult;
use crate::error::JellyfinError;
use crate::net::{ChunkStream, Net, Reply, Request};

/// How many times to retry a 503 (server starting/shutting down) before
/// giving up.
const MAX_503_RETRIES: u32 = 3;

/// Upper bound (px) requested for album artwork. Album art is only ever drawn
/// at the grid sleeve (~334px on the 6-across grid in a 2K window); a 320px
/// request is ~1:1 at 1x UI scale and stays inside the ~1.4x crisp headroom
/// at typical UI scales. Decoding the old 400px request cost ~640KB/image vs
/// ~410KB here — a 36% cut across the CPU cache, the GPU atlas, and in-flight
/// buffers alike.
const ALBUM_ART_MAX_SIDE: u32 = 320;
/// Upper bound (px) requested for artist art. Avatars draw at 44px (list) and
/// 72px (detail header), and as ~330px circles on the 6-across artist grid,
/// so 320px keeps the grid circles crisp (160px was a 2x upscale at that size).
const ARTIST_ART_MAX_SIDE: u32 = 320;
/// Upper bound (px) requested for track sleeves (player-bar thumbnail).
/// Drawn at ~48-58px, so 128px stays crisp on 2× displays.
const TRACK_ART_MAX_SIDE: u32 = 128;
/// Upper bound (px) requested for player-mode ("hi-res") album art.
///
/// The Now Playing sleeve draws at 440 logical px — 880 physical on a 2×
/// display — so the 128px queue thumbnail upscaled into it is visibly soft.
/// 1200px covers that with headroom while bounding the decoded RAM cost of a
/// single image (1200 × 1200 × 4 ≈ 5.8 MB), which is what the hi-res cache's
/// small budget is sized against. Jellyfin serves the requested size, so a
/// hi-res URL is a distinct image — and a distinct disk-cache key — from the
/// thumbnail (see [`hi_res_variant`]).
pub const HI_RES_MAX_SIDE: u32 = 1200;

/// Rewrite an artwork URL's `maxWidth`/`maxHeight` query params to `max_side`,
/// preserving every other param (quality, ApiKey) and the param order.
///
/// The disk cache keys on the URL minus its `ApiKey`, so the hi-res variant
/// lands in its own cache entry instead of colliding with the thumbnail —
/// both resolutions can coexist on disk for the same album. Size params that
/// are absent are appended; an empty URL yields `None`.
pub fn hi_res_variant(url: &str, max_side: u32) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, q),
        None => (url, ""),
    };
    let target_w = format!("maxWidth={max_side}");
    let target_h = format!("maxHeight={max_side}");
    if query.is_empty() {
        return Some(format!("{base}?{target_w}&{target_h}"));
    }
    let mut rewritten = String::with_capacity(query.len());
    let mut has_w = false;
    let mut has_h = false;
    for (i, param) in query.split('&').enumerate() {
        if i > 0 {
            rewritten.push('&');
        }
        if param.starts_with("maxWidth=") {
            rewritten.push_str(&target_w);
            has_w = true;
        } else if param.starts_with("maxHeight=") {
            rewritten.push_str(&target_h);
            has_h = true;
        } else {
            rewritten.push_str(param);
        }
    }
    if !has_w {
        rewritten.push('&');
        rewritten.push_str(&target_w);
    }
    if !has_h {
        rewritten.push('&');
        rewritten.push_str(&target_h);
    }
    Some(format!("{base}?{rewritten}"))
}

/// Normalize a user-supplied Jellyfin server URL into a form reqwest accepts.
///
/// The classic footgun is omitting the scheme. `Url::parse("host.ts.net:10010")`
/// does *not* fail — it treats the dotted host as a URI *scheme* (dots and
/// hyphens are legal there) and returns a host-less URL, which reqwest then
/// rejects with a generic "builder error". We prepend a scheme when one is
/// missing: `http://` for loopback / private LAN hosts, `https://` otherwise.
///
/// Idempotent: a value that already carries a scheme is returned trimmed.
pub fn normalize_server_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.contains("://") {
        return trimmed.to_string();
    }
    let scheme = if is_local_host(host_of(trimmed)) {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{trimmed}")
}

/// The hostname/IP portion of a scheme-less `host[:port][/path]` string.
fn host_of(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix('[') {
        // Bracketed IPv6 literal, e.g. `[::1]:8096`.
        return rest.split(']').next().unwrap_or(rest);
    }
    let end = s.find(['/', '?', '#', ':']).unwrap_or(s.len());
    &s[..end]
}

/// Whether `host` should default to plaintext `http://` (loopback or private).
fn is_local_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "::1" {
        return true;
    }
    is_private_ipv4(&h)
}

fn is_private_ipv4(ip: &str) -> bool {
    let octets: Vec<u32> = ip.split('.').filter_map(|o| o.parse().ok()).collect();
    if octets.len() != 4 || !octets.iter().all(|o| *o <= 255) {
        return false;
    }
    match octets[0] {
        127 => true,                                   // 127.0.0.0/8 loopback
        10 => true,                                    // 10.0.0.0/8
        192 if octets[1] == 168 => true,               // 192.168.0.0/16
        172 if (16..=31).contains(&octets[1]) => true, // 172.16.0.0/12
        _ => false,
    }
}

#[derive(Clone)]
pub struct JellyfinClient {
    server_url: String,
    source: SourceId,
    net: Arc<dyn Net>,
    client_info: ClientInfo,
    token: Option<String>,
    user_id: Option<String>,
}

impl JellyfinClient {
    pub fn new(
        server_url: impl Into<String>,
        source: SourceId,
        net: Arc<dyn Net>,
        client_info: ClientInfo,
    ) -> Self {
        Self {
            server_url: normalize_server_url(&server_url.into()),
            source,
            net,
            client_info,
            token: None,
            user_id: None,
        }
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Attach a user id (chainable like [`Self::with_token`]). Restored
    /// sessions keep the id their token was issued for.
    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    pub fn source(&self) -> &SourceId {
        &self.source
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    // ---- auth -------------------------------------------------------------

    /// `POST /Users/AuthenticateByName` (password sign-in). Stores the
    /// returned access token and user id.
    pub async fn authenticate(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<(), JellyfinError> {
        let url = format!("{}/Users/AuthenticateByName", self.server_url);
        let body = serde_json::to_string(&AuthenticateByNameRequest {
            username: username.to_string(),
            password: password.to_string(),
        })
        .map_err(|e| JellyfinError::Decode(e.to_string()))?;
        let header = media_browser_header(None, &self.client_info);
        let request = Request::post(url)
            .with_header("Authorization", header)
            .with_json_body(&body);
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: AuthenticationResult = reply.json()?;
        self.token = Some(result.access_token);
        self.user_id = Some(result.user.id);
        Ok(())
    }

    // ---- library ----------------------------------------------------------

    /// Music libraries only (`/UserViews` filtered to `CollectionType=music`).
    pub async fn libraries(&self) -> Result<Vec<Library>, JellyfinError> {
        let request = self.authed_get("/UserViews")?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .filter(|item| {
                item.collection_type
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("music"))
            })
            .map(|item| item.to_library())
            .collect())
    }

    /// Albums in a library, paged. `recursive=true` is required on 12.x.
    pub async fn albums(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Album>, JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=MusicAlbum&recursive=true&parentId={library_id}\
             &startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .map(|item| {
                let mut album = item.to_album(self.source.clone());
                album.image_url =
                    Some(self.image_url(album.id.as_str(), "Primary", ALBUM_ART_MAX_SIDE));
                album
            })
            .collect())
    }

    /// Artists via `/Items` with `includeItemTypes=MusicArtist`.
    /// The `/Artists` endpoint is deprecated in Jellyfin 12.x.
    pub async fn artists(&self, offset: u32, limit: u32) -> Result<Vec<Artist>, JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=MusicArtist&startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .map(|item| {
                let mut artist = item.to_artist(self.source.clone());
                artist.image_url =
                    Some(self.image_url(artist.id.as_str(), "Primary", ARTIST_ART_MAX_SIDE));
                artist
            })
            .collect())
    }

    /// Like [`artists`], but also returns the library's true artist count from
    /// Jellyfin's `TotalRecordCount`, so callers can page past the first result
    /// set instead of treating one page as the whole library.
    pub async fn artists_with_total(
        &self,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Artist>, u32), JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=MusicArtist&startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        let artists: Vec<Artist> = result
            .items
            .iter()
            .map(|item| {
                let mut artist = item.to_artist(self.source.clone());
                artist.image_url =
                    Some(self.image_url(artist.id.as_str(), "Primary", ARTIST_ART_MAX_SIDE));
                artist
            })
            .collect();
        let total = result.total_record_count.unwrap_or(artists.len() as u32);
        Ok((artists, total))
    }

    /// Like [`albums`], but also returns the library's true album count from
    /// Jellyfin's `TotalRecordCount`, so callers can page past the first result
    /// set instead of treating one page as the whole library.
    pub async fn albums_with_total(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Album>, u32), JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=MusicAlbum&recursive=true&parentId={library_id}\
             &startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        let albums: Vec<Album> = result
            .items
            .iter()
            .map(|item| {
                let mut album = item.to_album(self.source.clone());
                album.image_url =
                    Some(self.image_url(album.id.as_str(), "Primary", ALBUM_ART_MAX_SIDE));
                album
            })
            .collect();
        let total = result.total_record_count.unwrap_or(albums.len() as u32);
        Ok((albums, total))
    }

    /// Tracks via `/Items` with `includeItemTypes=Audio`.
    pub async fn tracks(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Track>, JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=Audio&recursive=true&parentId={library_id}\
             &startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .map(|item| {
                let mut track = item.to_track(self.source.clone());
                if let Some(ref album_id) = track.album_id {
                    track.image_url =
                        Some(self.image_url(album_id.as_str(), "Primary", TRACK_ART_MAX_SIDE));
                }
                track
            })
            .collect())
    }

    /// Like [`tracks`], but also returns the library's true track count from
    /// Jellyfin's `TotalRecordCount`, so callers can page past the first result
    /// set instead of treating one page as the whole library.
    pub async fn tracks_with_total(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Track>, u32), JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=Audio&recursive=true&parentId={library_id}\
             &startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        let tracks: Vec<Track> = result
            .items
            .iter()
            .map(|item| {
                let mut track = item.to_track(self.source.clone());
                if let Some(ref album_id) = track.album_id {
                    track.image_url =
                        Some(self.image_url(album_id.as_str(), "Primary", TRACK_ART_MAX_SIDE));
                }
                track
            })
            .collect();
        let total = result.total_record_count.unwrap_or(tracks.len() as u32);
        Ok((tracks, total))
    }

    /// Albums credited to an album artist, newest first. Uses `albumArtistIds`
    /// (not `artistIds`, which also matches albums the artist merely guests on).
    pub async fn artist_albums(
        &self,
        artist_id: &str,
        limit: u32,
    ) -> Result<Vec<Album>, JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=MusicAlbum&recursive=true&albumArtistIds={artist_id}\
             &sortBy=ProductionYear,SortName&sortOrder=Descending&limit={limit}"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .map(|item| {
                let mut album = item.to_album(self.source.clone());
                album.image_url =
                    Some(self.image_url(album.id.as_str(), "Primary", ALBUM_ART_MAX_SIDE));
                album
            })
            .collect())
    }

    /// Tracks in an album, ordered by disc then track number.
    pub async fn album_tracks(&self, album_id: &str) -> Result<Vec<Track>, JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=Audio&recursive=true&parentId={album_id}\
             &sortBy=IndexNumber,ParentIndexNumber&sortOrder=Ascending"
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .map(|i| {
                let mut track = i.to_track(self.source.clone());
                // Jellyfin audio items carry their album's id — reuse the
                // album's Primary art so the player can show a sleeve per track.
                if let Some(album_id) = &track.album_id {
                    track.image_url =
                        Some(self.image_url(album_id.as_str(), "Primary", TRACK_ART_MAX_SIDE));
                }
                track
            })
            .collect())
    }

    /// Search for tracks across the entire library.
    pub async fn search(
        &self,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Track>, JellyfinError> {
        let path = format!(
            "/Items?includeItemTypes=Audio&searchTerm={}\
             &startIndex={offset}&limit={limit}&sortBy=SortName&sortOrder=Ascending",
            urlencoding::encode(query)
        );
        let request = self.authed_get(&path)?;
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        let result: ItemsResult = reply.json()?;
        Ok(result
            .items
            .iter()
            .map(|i| {
                let mut track = i.to_track(self.source.clone());
                if let Some(album_id) = &track.album_id {
                    track.image_url =
                        Some(self.image_url(album_id.as_str(), "Primary", TRACK_ART_MAX_SIDE));
                }
                track
            })
            .collect())
    }

    // ---- URLs -------------------------------------------------------------

    /// Direct-play stream URL for a track. `static=true` asks Jellyfin not to
    /// transcode, which matters for FLAC fidelity. Uses `?ApiKey=` (capital A)
    /// because media elements cannot set headers.
    pub fn stream_url(&self, track_id: &str) -> String {
        let base = format!("{}/Audio/{track_id}/stream?static=true", self.server_url);
        match &self.token {
            Some(token) => with_api_key(&base, token),
            None => base,
        }
    }

    /// Item image URL (album/artist art). `image_type` is typically `Primary`.
    ///
    /// `max_side` caps the requested dimensions via Jellyfin's `maxWidth` /
    /// `maxHeight`. Without it the server returns the original upload (often
    /// 1000px+), which GPUI decodes to a large RGBA texture per tile — the main
    /// driver of memory use in a big artwork grid. Requesting only what we draw
    /// (sleeves are 160px, avatars 44px) keeps decoded textures tiny. Jellyfin
    /// never upscales, so small originals are returned as-is.
    pub fn image_url(&self, item_id: &str, image_type: &str, max_side: u32) -> String {
        let base = format!(
            "{}/Items/{item_id}/Images/{image_type}?quality=90&maxWidth={max_side}&maxHeight={max_side}",
            self.server_url
        );
        match &self.token {
            Some(token) => with_api_key(&base, token),
            None => base,
        }
    }

    /// Fetch an arbitrary (already fully-formed) URL and return the raw body.
    /// Used for media streams and images, which carry `?ApiKey=` in the query
    /// and cannot always use the header path.
    pub async fn fetch_url(&self, url: &str) -> Result<Vec<u8>, JellyfinError> {
        let token = self
            .token
            .as_deref()
            .ok_or_else(|| JellyfinError::Unauthorized("not authenticated".into()))?;
        let header = media_browser_header(Some(token), &self.client_info);
        let request = Request::get(url).with_header("Authorization", header);
        let reply = self.send(request).await?;
        let reply = Self::check_status(reply)?;
        Ok(reply.body)
    }

    /// Open a track (or other binary) stream, yielding body chunks as they
    /// arrive instead of buffering the whole file. Used by the audio path so
    /// only a bounded buffer is resident during playback.
    ///
    /// No 503 retry here: that retry guards API calls during server startup,
    /// and a media stream that 503s simply surfaces the error to the caller.
    pub async fn stream_chunks(&self, url: &str) -> Result<ChunkStream, JellyfinError> {
        self.stream_request(url, None).await
    }

    /// Like [`stream_chunks`](Self::stream_chunks) but resumes from byte
    /// `offset`. Jellyfin's direct-play endpoint (`static=true`) honours HTTP
    /// Range — a `Range: bytes=N-` request is answered with `206 Partial
    /// Content` starting at N — so the audio feeder can recover from a
    /// mid-track network drop by resuming at the exact byte the server last
    /// delivered instead of replaying the track or ending it early.
    pub async fn stream_chunks_from(
        &self,
        url: &str,
        offset: u64,
    ) -> Result<ChunkStream, JellyfinError> {
        self.stream_request(url, Some(offset)).await
    }

    async fn stream_request(
        &self,
        url: &str,
        range: Option<u64>,
    ) -> Result<ChunkStream, JellyfinError> {
        let token = self
            .token
            .as_deref()
            .ok_or_else(|| JellyfinError::Unauthorized("not authenticated".into()))?;
        let header = media_browser_header(Some(token), &self.client_info);
        let mut request = Request::get(url).with_header("Authorization", header);
        if let Some(offset) = range {
            request = request.with_header("Range", format!("bytes={offset}-"));
        }
        let stream = self.net.stream(request).await?;
        Ok(stream)
    }

    // ---- internals --------------------------------------------------------

    fn authed_get(&self, path: &str) -> Result<Request, JellyfinError> {
        let token = self
            .token
            .as_deref()
            .ok_or_else(|| JellyfinError::Unauthorized("not authenticated".into()))?;
        let url = format!("{}{}", self.server_url, path);
        let header = media_browser_header(Some(token), &self.client_info);
        Ok(Request::get(url).with_header("Authorization", header))
    }

    /// Send a request, retrying 503s (server restart) up to a small budget,
    /// honoring `Retry-After`.
    async fn send(&self, request: Request) -> Result<Reply, JellyfinError> {
        let mut attempts = 0;
        loop {
            let reply = self.net.send(request.clone()).await?;
            if reply.status == 503 && attempts < MAX_503_RETRIES {
                attempts += 1;
                let delay = reply
                    .header("Retry-After")
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(1)
                    .min(10);
                tokio::time::sleep(Duration::from_secs(delay)).await;
                continue;
            }
            return Ok(reply);
        }
    }

    fn check_status(reply: Reply) -> Result<Reply, JellyfinError> {
        match reply.status {
            200..=299 => Ok(reply),
            401 | 403 => Err(JellyfinError::Unauthorized(format!(
                "status {}",
                reply.status
            ))),
            _ => Err(JellyfinError::Status {
                status: reply.status,
                body: String::from_utf8_lossy(&reply.body).into(),
            }),
        }
    }
}

#[cfg(test)]
mod normalize_tests {
    use super::normalize_server_url;

    #[test]
    fn prepends_https_for_remote_host() {
        assert_eq!(
            normalize_server_url("hserv-core.lionfish-ghoul.ts.net:10010"),
            "https://hserv-core.lionfish-ghoul.ts.net:10010"
        );
        assert_eq!(
            normalize_server_url("jellyfin.example.com"),
            "https://jellyfin.example.com"
        );
    }

    #[test]
    fn prepends_http_for_loopback_and_private_lan() {
        assert_eq!(
            normalize_server_url("localhost:8096"),
            "http://localhost:8096"
        );
        assert_eq!(
            normalize_server_url("127.0.0.1:8096"),
            "http://127.0.0.1:8096"
        );
        assert_eq!(
            normalize_server_url("192.168.1.5:8096"),
            "http://192.168.1.5:8096"
        );
        assert_eq!(
            normalize_server_url("10.0.0.2:8096"),
            "http://10.0.0.2:8096"
        );
        assert_eq!(
            normalize_server_url("172.16.0.9:8096"),
            "http://172.16.0.9:8096"
        );
    }

    #[test]
    fn leaves_existing_scheme_alone() {
        assert_eq!(
            normalize_server_url("https://example.com:10010"),
            "https://example.com:10010"
        );
        assert_eq!(
            normalize_server_url("http://localhost:8096"),
            "http://localhost:8096"
        );
    }

    #[test]
    fn trims_whitespace_and_trailing_slash() {
        assert_eq!(
            normalize_server_url("  https://example.com/  "),
            "https://example.com"
        );
        assert_eq!(
            normalize_server_url("localhost:8096/"),
            "http://localhost:8096"
        );
    }

    #[test]
    fn idempotent() {
        for raw in ["host.ts.net:10010", "localhost:8096", "https://example.com"] {
            let once = normalize_server_url(raw);
            let twice = normalize_server_url(&once);
            assert_eq!(once, twice, "not idempotent for {raw}");
        }
    }

    /// Regression for the "builder error" class of bug: whatever we hand
    /// reqwest must satisfy its pre-conditions (parseable, has a host, and an
    /// http/https scheme). A scheme-less `host:port` fails exactly these, so it
    /// surfaces here instead of as an opaque runtime "builder error".
    #[test]
    fn normalized_url_satisfies_reqwest_preconditions() {
        for raw in [
            "hserv-core.lionfish-ghoul.ts.net:10010",
            "localhost:8096",
            "192.168.1.5",
            "example.com",
            "https://already-fine.example.com:1234",
        ] {
            let url = normalize_server_url(raw);
            let parsed = url::Url::parse(&url).unwrap_or_else(|e| panic!("{raw} -> {url}: {e}"));
            assert!(parsed.has_host(), "{raw} -> {url} has no host");
            assert!(
                matches!(parsed.scheme(), "http" | "https"),
                "{raw} -> {url} has scheme {:?}",
                parsed.scheme()
            );
        }
    }
}

#[cfg(test)]
mod artist_albums_tests {
    use super::*;
    use crate::net::FakeNet;

    fn ok_json(body: &str) -> Reply {
        Reply {
            status: 200,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    /// An artist's albums must be queried by `albumArtistIds` (the artist's own
    /// albums), not `artistIds` (which also pulls in guest appearances), and the
    /// 12.x object-form `AlbumArtists` must deserialize. Regression for the
    /// "artist detail is empty" bug.
    #[tokio::test]
    async fn queries_by_album_artist_ids_and_parses_object_form() {
        let body = r#"{
            "Items": [
                {
                    "Name": "The Off-Season",
                    "Id": "album1",
                    "AlbumArtists": [{"Name": "J. Cole", "Id": "artist1"}],
                    "ProductionYear": 2021
                }
            ],
            "TotalRecordCount": 1
        }"#;
        let net = Arc::new(FakeNet::new(vec![ok_json(body)]));
        let client = JellyfinClient::new(
            "http://server",
            SourceId::jellyfin(String::from("test")),
            net.clone(),
            ClientInfo::default(),
        )
        .with_token("tok");

        let albums = client.artist_albums("artist1", 100).await.unwrap();

        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].title, "The Off-Season");
        assert_eq!(albums[0].artist, "J. Cole");
        assert_eq!(albums[0].year, Some(2021));
        assert!(
            albums[0]
                .image_url
                .as_deref()
                .unwrap()
                .contains("/Items/album1/Images/Primary"),
            "album art url not set"
        );

        let seen = net.seen.lock().unwrap();
        let url = &seen[0].url;
        assert!(url.contains("albumArtistIds=artist1"), "got {url}");
        assert!(url.contains("includeItemTypes=MusicAlbum"), "got {url}");
    }

    /// Artwork requests must cap dimensions so GPUI decodes small textures —
    /// uncapped originals are the main memory hog in a large artwork grid.
    #[test]
    fn image_url_caps_dimensions() {
        let net = Arc::new(FakeNet::new(vec![]));
        let client = JellyfinClient::new(
            "http://server",
            SourceId::jellyfin(String::from("test")),
            net,
            ClientInfo::default(),
        )
        .with_token("tok");

        let url = client.image_url("album1", "Primary", 400);
        assert!(url.contains("maxWidth=400"), "{url}");
        assert!(url.contains("maxHeight=400"), "{url}");
        assert!(url.contains("quality=90"), "{url}");
        assert!(url.contains("ApiKey=tok"), "{url}");
    }

    /// The hi-res variant must rewrite both size params, keep everything else
    /// (quality, ApiKey, order), and — because the disk cache keys on the URL
    /// — land in a *different* cache entry than the thumbnail it was derived
    /// from, so both resolutions coexist on disk.
    #[test]
    fn hi_res_variant_rewrites_sizes_and_keeps_other_params() {
        let url = "http://server/Items/a1/Images/Primary?quality=90&maxWidth=128&maxHeight=128&ApiKey=secret";
        let hi = super::hi_res_variant(url, 1200).unwrap();
        assert!(hi.contains("maxWidth=1200"), "{hi}");
        assert!(hi.contains("maxHeight=1200"), "{hi}");
        assert!(hi.contains("quality=90"), "{hi}");
        assert!(hi.contains("ApiKey=secret"), "{hi}");
        assert!(!hi.contains("maxWidth=128"), "{hi}");
        assert_ne!(
            crate::cache::ImageCache::key_for_url(url),
            crate::cache::ImageCache::key_for_url(&hi),
            "thumb and hi-res must not share a disk key"
        );
    }

    #[test]
    fn hi_res_variant_appends_missing_size_params() {
        let hi = super::hi_res_variant("http://server/Items/a1/Images/Primary?quality=90", 1200)
            .unwrap();
        assert!(hi.contains("maxWidth=1200"), "{hi}");
        assert!(hi.contains("maxHeight=1200"), "{hi}");
        assert!(
            hi.starts_with("http://server/Items/a1/Images/Primary?quality=90&"),
            "{hi}"
        );
        assert_eq!(super::hi_res_variant("", 1200), None);
    }

    /// A resumed session authenticates with the stored token alone: the
    /// Authorization header must carry `Token="<tok>"`. This is the wire
    /// contract the worker's ResumeAuth handler relies on — it rebuilds the
    /// client via `with_token` and never re-sends the password.
    #[tokio::test]
    async fn authed_api_call_carries_stored_token() {
        let net = Arc::new(FakeNet::new(vec![ok_json("{}")]));
        let client = JellyfinClient::new(
            "http://server",
            SourceId::jellyfin(String::from("test")),
            net.clone(),
            ClientInfo::default(),
        )
        .with_token("tok");

        // fetch_url needs no response parsing — isolates the header path.
        client.fetch_url("http://server/x").await.unwrap();

        let seen = net.seen.lock().unwrap();
        assert!(
            seen[0]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v.starts_with("MediaBrowser Token=\"tok\"")),
            "token header missing: {:?}",
            seen[0].headers
        );
    }

    /// Without a token the client must refuse locally — no request hits the
    /// network. This guard is what makes lazy resume safe: a missing token
    /// surfaces as Unauthorized before any I/O happens.
    #[tokio::test]
    async fn unauthenticated_call_fails_without_network() {
        let net = Arc::new(FakeNet::new(vec![]));
        let client = JellyfinClient::new(
            "http://server",
            SourceId::jellyfin(String::from("test")),
            net.clone(),
            ClientInfo::default(),
        );

        let err = client.fetch_url("http://server/x").await.unwrap_err();
        assert!(matches!(err, JellyfinError::Unauthorized(_)), "got {err:?}");
        assert!(
            net.seen.lock().unwrap().is_empty(),
            "no request must be sent without a token"
        );
    }

    /// A resumed client must expose the token and user id it was constructed
    /// with — the worker rebuilds the client from stored credentials exactly
    /// this way (`with_token` + optional `with_user_id`).
    #[test]
    fn resumed_client_exposes_token_and_user_id() {
        let net = Arc::new(FakeNet::new(vec![]));
        let client = JellyfinClient::new(
            "http://server",
            SourceId::jellyfin(String::from("test")),
            net,
            ClientInfo::default(),
        )
        .with_token("tok")
        .with_user_id("uid");

        assert_eq!(client.token(), Some("tok"));
        assert_eq!(client.user_id(), Some("uid"));
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::net::FakeNet;
    use futures_util::StreamExt as _;

    fn ok_body(body: &[u8]) -> Reply {
        Reply {
            status: 200,
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    fn client_with(net: Arc<FakeNet>) -> JellyfinClient {
        JellyfinClient::new(
            "http://server",
            SourceId::jellyfin(String::from("test")),
            net,
            ClientInfo::default(),
        )
        .with_token("tok")
    }

    /// The streamed request must be a GET carrying the auth header, and the
    /// chunks must reassemble to the exact body (regression for the audio
    /// path: whole-file buffering replaced by bounded streaming).
    #[tokio::test]
    async fn stream_chunks_reassembles_body_and_builds_request() {
        let payload: Vec<u8> = (0..50u8).cycle().take(50).collect();
        let net = Arc::new(FakeNet::new(vec![ok_body(&payload)]));
        let client = client_with(net.clone());

        let mut stream = client
            .stream_chunks("http://server/audio/x/stream")
            .await
            .unwrap();
        let mut received = Vec::new();
        while let Some(chunk) = stream.next().await {
            received.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(received, payload);

        let seen = net.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, crate::net::Method::Get);
        assert!(
            seen[0]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v.contains("tok")),
            "auth header missing: {:?}",
            seen[0].headers
        );
    }

    /// A non-success status must surface as `Err` before any chunk is yielded.
    #[tokio::test]
    async fn stream_chunks_errors_on_bad_status() {
        let net = Arc::new(FakeNet::new(vec![Reply {
            status: 404,
            headers: Vec::new(),
            body: b"nope".to_vec(),
        }]));
        let client = client_with(net);
        let err = client.stream_chunks("http://server/audio/x/stream").await;
        assert!(err.is_err());
    }

    /// A resumed stream must carry the byte offset as an HTTP Range header —
    /// Jellyfin's direct-play endpoint answers it with 206 Partial Content,
    /// which is how the audio feeder recovers from a mid-track network drop.
    /// The initial (non-resumed) stream must *not* send Range.
    #[tokio::test]
    async fn stream_chunks_from_sends_range_header() {
        let payload: Vec<u8> = (0..50u8).cycle().take(50).collect();
        let net = Arc::new(FakeNet::new(vec![ok_body(&payload)]));
        let client = client_with(net.clone());

        let mut stream = client
            .stream_chunks_from("http://server/audio/x/stream", 4096)
            .await
            .unwrap();
        let mut received = Vec::new();
        while let Some(chunk) = stream.next().await {
            received.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(received, payload);

        let seen = net.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0]
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("range") && v == "bytes=4096-"),
            "Range header missing: {:?}",
            seen[0].headers
        );
    }

    #[tokio::test]
    async fn stream_chunks_initial_request_has_no_range_header() {
        let payload: Vec<u8> = vec![7u8; 10];
        let net = Arc::new(FakeNet::new(vec![ok_body(&payload)]));
        let client = client_with(net.clone());

        let mut stream = client
            .stream_chunks("http://server/audio/x/stream")
            .await
            .unwrap();
        while let Some(chunk) = stream.next().await {
            chunk.unwrap();
        }

        let seen = net.seen.lock().unwrap();
        assert!(
            !seen[0]
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("range")),
            "initial stream must not send Range: {:?}",
            seen[0].headers
        );
    }
}
