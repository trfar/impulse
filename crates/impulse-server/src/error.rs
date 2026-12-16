//! Errors for the Jellyfin client.

use thiserror::Error;

/// Errors from the HTTP layer.
#[derive(Debug, Error)]
pub enum NetError {
    #[error("transport: {0}")]
    Transport(String),
    #[error("decode: {0}")]
    Decode(String),
}

/// Errors from Jellyfin API interaction.
#[derive(Debug, Error)]
pub enum JellyfinError {
    #[error("network: {0}")]
    Net(#[from] NetError),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("unexpected status {status}: {body}")]
    Status { status: u16, body: String },
    #[error("not found: {0}")]
    NotFound(String),
    #[error("decode: {0}")]
    Decode(String),
}
