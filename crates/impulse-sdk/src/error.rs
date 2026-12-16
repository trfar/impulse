//! SDK errors.

use impulse_player::OpenerError;
use impulse_server::JellyfinError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SdkError {
    #[error("server: {0}")]
    Server(#[from] JellyfinError),
    #[error("opener: {0}")]
    Opener(#[from] OpenerError),
    #[error("not authenticated")]
    NotAuthenticated,
    #[error("library not found: {0}")]
    LibraryNotFound(String),
}

pub type Result<T> = std::result::Result<T, SdkError>;
