//! Jellyfin music library (a UserView of collection type `music`).

use crate::id::ItemId;

/// A music library on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub id: ItemId,
    pub name: String,
}
