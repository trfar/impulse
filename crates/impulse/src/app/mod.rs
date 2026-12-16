//! App module — controller pattern for UI ↔ tokio thread communication.

pub mod controller;
pub mod engine;
pub mod events;
pub mod handler;
pub mod image_cache;
pub mod index_route;
pub mod scan;
pub mod state;
pub mod worker;

pub use controller::Controller;
pub use handler::ResHandler;
