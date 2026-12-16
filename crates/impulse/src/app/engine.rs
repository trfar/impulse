//! The player engine lives outside gpui's notify machinery.
//!
//! The old design held the engine as a gpui global `Entity`, so every 16 ms
//! drainer tick took a `try_mut_global` borrow, which auto-notifies — and in
//! gpui-ce a notify schedules a window frame that re-runs the root view's
//! render. That rebuilt the entire UI ~60x/s during playback even when nothing
//! had changed. A plain `Arc<Mutex<PlayerEngine>>` keeps the hot path notify-
//! free; the UI reads and commands it through the lock.

use impulse_player::PlayerEngine;
use std::sync::{Mutex, MutexGuard, OnceLock};

static ENGINE: OnceLock<Mutex<PlayerEngine>> = OnceLock::new();

pub fn install(engine: PlayerEngine) {
    let _ = ENGINE.set(Mutex::new(engine));
}

/// Locks the engine. Recovers from a poisoned lock (a panic in the engine
/// must not wedge playback).
pub fn guard() -> Option<MutexGuard<'static, PlayerEngine>> {
    ENGINE
        .get()
        .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn with<R>(f: impl FnOnce(&mut PlayerEngine) -> R) -> Option<R> {
    guard().map(|mut engine| f(&mut engine))
}
