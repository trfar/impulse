//! Launch/Generation race guard.
//!
//! Each play gets a monotonic [`LaunchId`]; events carry the generation so
//! stale events from superseded plays are dropped. This prevents the race
//! where a user clicks track B while track A is still loading — A's late
//! events must never touch B's state.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LaunchId(pub u64);

impl LaunchId {
    pub fn initial() -> Self {
        Self(0)
    }

    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

#[derive(Debug, Default)]
pub struct LaunchTracker {
    current: Option<LaunchId>,
    counter: u64,
}

impl LaunchTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Begin a new play. Returns the new [`LaunchId`]; any prior launch is now
    /// stale.
    pub fn launch(&mut self) -> LaunchId {
        self.counter += 1;
        let id = LaunchId(self.counter);
        self.current = Some(id);
        id
    }

    /// Is this launch still the current one? Stale launches return false.
    pub fn is_current(&self, id: LaunchId) -> bool {
        self.current == Some(id)
    }

    pub fn current(&self) -> Option<LaunchId> {
        self.current
    }

    /// Mark the current launch as finished (no longer current).
    pub fn finish(&mut self) {
        self.current = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_generation_staleness() {
        let mut tracker = LaunchTracker::new();

        // Launch first track.
        let launch1 = tracker.launch();
        assert!(tracker.is_current(launch1));

        // Launch second track — first should be stale.
        let launch2 = tracker.launch();
        assert!(!tracker.is_current(launch1));
        assert!(tracker.is_current(launch2));

        // Finish second track.
        tracker.finish();
        assert!(!tracker.is_current(launch2));

        // Launch third track.
        let launch3 = tracker.launch();
        assert!(tracker.is_current(launch3));
        assert!(!tracker.is_current(launch1));
        assert!(!tracker.is_current(launch2));
    }
}
