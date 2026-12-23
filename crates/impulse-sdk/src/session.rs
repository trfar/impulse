//! Browse session: stateful library navigation on top of [`JellyfinClient`].
//!
//! Holds the loaded libraries, the active library's albums/artists (paged),
//! a track cache keyed by album id, and the fuzzy search index. The GPUI app
//! drives it through commands and renders from its accessors.

use std::collections::HashMap;

use impulse_core::{Album, Artist, ItemId, Library, Track};
use impulse_server::JellyfinClient;

use crate::error::{Result, SdkError};

use crate::search::{SearchHit, SearchIndex};

/// Page size for album/artist loading.
const PAGE_SIZE: u32 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowsePhase {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

pub struct BrowseSession {
    client: JellyfinClient,
    phase: BrowsePhase,
    libraries: Vec<Library>,
    active_library: Option<Library>,
    albums: Vec<Album>,
    artists: Vec<Artist>,
    /// True when the last album page came back short (no more pages).
    albums_exhausted: bool,
    tracks_cache: HashMap<ItemId, Vec<Track>>,
    index: SearchIndex,
}

impl BrowseSession {
    pub fn new(client: JellyfinClient) -> Self {
        Self {
            client,
            phase: BrowsePhase::Idle,
            libraries: Vec::new(),
            active_library: None,
            albums: Vec::new(),
            artists: Vec::new(),
            albums_exhausted: false,
            tracks_cache: HashMap::new(),
            index: SearchIndex::new(),
        }
    }

    pub fn client(&self) -> &JellyfinClient {
        &self.client
    }

    pub fn phase(&self) -> BrowsePhase {
        self.phase
    }

    pub fn libraries(&self) -> &[Library] {
        &self.libraries
    }

    pub fn active_library(&self) -> Option<&Library> {
        self.active_library.as_ref()
    }

    pub fn albums(&self) -> &[Album] {
        &self.albums
    }

    pub fn artists(&self) -> &[Artist] {
        &self.artists
    }

    pub fn albums_exhausted(&self) -> bool {
        self.albums_exhausted
    }

    /// Sign in and load the music libraries.
    pub async fn authenticate(&mut self, username: &str, password: &str) -> Result<()> {
        self.phase = BrowsePhase::Loading;
        self.client.authenticate(username, password).await?;
        self.libraries = self.client.libraries().await?;
        self.phase = BrowsePhase::Ready;
        Ok(())
    }

    /// Select a library and load its first page of albums and artists.
    pub async fn select_library(&mut self, library_id: &ItemId) -> Result<()> {
        let library = self
            .libraries
            .iter()
            .find(|l| &l.id == library_id)
            .cloned()
            .ok_or_else(|| SdkError::LibraryNotFound(library_id.to_string()))?;
        self.phase = BrowsePhase::Loading;
        self.active_library = Some(library);
        self.albums.clear();
        self.artists.clear();
        self.albums_exhausted = false;
        self.tracks_cache.clear();
        self.index.clear();

        let mut offset = 0;
        loop {
            let page = self
                .client
                .albums(
                    self.active_library.as_ref().unwrap().id.as_str(),
                    offset,
                    PAGE_SIZE,
                )
                .await?;
            let short = (page.len() as u32) < PAGE_SIZE;
            for album in &page {
                self.index.add_album(album);
            }
            self.albums.extend(page);
            if short {
                self.albums_exhausted = true;
                break;
            }
            offset += PAGE_SIZE;
        }

        let artists = self.client.artists(0, PAGE_SIZE).await?;
        for artist in &artists {
            self.index.add_artist(artist);
        }
        self.artists = artists;

        self.phase = BrowsePhase::Ready;
        Ok(())
    }

    /// Load the next album page. Returns false when already exhausted.
    pub async fn load_more_albums(&mut self) -> Result<bool> {
        let Some(library) = self.active_library.clone() else {
            return Ok(false);
        };
        if self.albums_exhausted {
            return Ok(false);
        }
        let offset = self.albums.len() as u32;
        let page = self
            .client
            .albums(library.id.as_str(), offset, PAGE_SIZE)
            .await?;
        let short = (page.len() as u32) < PAGE_SIZE;
        for album in &page {
            self.index.add_album(album);
        }
        self.albums.extend(page);
        if short {
            self.albums_exhausted = true;
        }
        Ok(!short)
    }

    /// Tracks for an album, served from cache when possible.
    pub async fn album_tracks(&mut self, album_id: &ItemId) -> Result<Vec<Track>> {
        if let Some(cached) = self.tracks_cache.get(album_id) {
            return Ok(cached.clone());
        }
        let tracks = self.client.album_tracks(album_id.as_str()).await?;
        for track in &tracks {
            self.index.add_track(track);
        }
        self.tracks_cache.insert(album_id.clone(), tracks.clone());
        Ok(tracks)
    }

    /// Fuzzy search across everything loaded so far.
    pub fn search(&mut self, query: &str, limit: usize) -> Vec<SearchHit> {
        self.index.search(query, limit)
    }

    /// Record a playback failure reason on the session (surfaced by the UI).
    pub fn mark_failed(&mut self) {
        self.phase = BrowsePhase::Failed;
    }
}
