//! Typed playback outcome.
//!
//! A failed write is never conflated with a natural end. This is chilpa's QBZ
//! bug: an unplugged DAC looked like "track finished" and the queue skipped
//! everything in silence. `Finished`, `Stopped`, `Failed`, and `Unreadable`
//! are distinct and never overlap.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The track reached its natural end.
    Finished,
    /// Playback was stopped by the user or system.
    Stopped,
    /// Playback failed (decode error, I/O error, device error).
    Failed { reason: String },
    /// The audio source became unreadable mid-play (e.g. device unplugged).
    Unreadable,
}

impl Outcome {
    /// True only for a natural end. Never true for a failure.
    pub fn is_finished(&self) -> bool {
        matches!(self, Outcome::Finished)
    }

    /// True for any failure mode.
    pub fn is_failure(&self) -> bool {
        matches!(self, Outcome::Failed { .. } | Outcome::Unreadable)
    }

    /// True only if playback should advance to the next track. A failure must
    /// never silently advance the queue.
    pub fn should_advance(&self) -> bool {
        matches!(self, Outcome::Finished)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_typed_distinctness() {
        let finished = Outcome::Finished;
        let stopped = Outcome::Stopped;
        let failed = Outcome::Failed {
            reason: "decode error".into(),
        };
        let unreadable = Outcome::Unreadable;

        // is_finished is only true for Finished.
        assert!(finished.is_finished());
        assert!(!stopped.is_finished());
        assert!(!failed.is_finished());
        assert!(!unreadable.is_finished());

        // is_failure is true for Failed and Unreadable, never for Finished or Stopped.
        assert!(!finished.is_failure());
        assert!(!stopped.is_failure());
        assert!(failed.is_failure());
        assert!(unreadable.is_failure());

        // should_advance is only true for Finished (natural end).
        assert!(finished.should_advance());
        assert!(!stopped.should_advance());
        assert!(!failed.should_advance());
        assert!(!unreadable.should_advance());
    }
}
