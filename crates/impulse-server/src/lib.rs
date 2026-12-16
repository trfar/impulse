//! Jellyfin 12.x client.
//!
//! Hand-rolled and music-focused. All HTTP goes through an injectable
//! [`net::Net`] so the crate is testable with canned responses and no network
//! (chilpa's pattern). Auth uses the Jellyfin 12.x `MediaBrowser` scheme only.

pub mod artwork;
pub mod auth;
pub mod cache;
pub mod client;
pub mod credentials;
pub mod dto;
pub mod error;
pub mod net;

pub use artwork::ArtworkFetcher;
pub use auth::{media_browser_header, ClientInfo};
pub use cache::ImageCache;
pub use client::{hi_res_variant, normalize_server_url, JellyfinClient, HI_RES_MAX_SIDE};
pub use credentials::{
    CredentialStore, FallbackCredentialStore, FileCredentialStore, KeyringCredentialStore,
    MemoryCredentialStore, StoredCredentials,
};
pub use dto::{BaseItemDto, ItemsResult};
pub use error::{JellyfinError, NetError};
pub use net::{ChunkStream, Method, Net, Reply, Request, ReqwestNet};
