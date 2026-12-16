//! Playback queue. Pure logic — ordering, next/prev, wrap, remove, shuffle.
//! No I/O, no rodio; fully unit-testable.

use impulse_core::Track;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Off,
    One,
    All,
}

#[derive(Debug, Clone)]
pub struct QueueManager {
    tracks: Vec<Track>,
    index: Option<usize>,
    repeat: Repeat,
}

impl QueueManager {
    pub fn new(tracks: Vec<Track>) -> Self {
        Self {
            tracks,
            index: None,
            repeat: Repeat::Off,
        }
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn current(&self) -> Option<&Track> {
        self.index.and_then(|i| self.tracks.get(i))
    }

    pub fn current_index(&self) -> Option<usize> {
        self.index
    }

    /// Start playing the track at `index`.
    pub fn play_at(&mut self, index: usize) -> Option<&Track> {
        if index < self.tracks.len() {
            self.index = Some(index);
            self.tracks.get(index)
        } else {
            None
        }
    }

    /// Advance to the next track. Returns `None` when the queue is exhausted
    /// and repeat is off (the engine interprets this as "queue ended").
    pub fn next_track(&mut self) -> Option<&Track> {
        let i = match self.index {
            None => {
                if self.tracks.is_empty() {
                    return None;
                }
                0
            }
            Some(i) => {
                if self.repeat == Repeat::One {
                    return self.tracks.get(i);
                }
                i + 1
            }
        };
        if i < self.tracks.len() {
            self.index = Some(i);
            self.tracks.get(i)
        } else if self.repeat == Repeat::All && !self.tracks.is_empty() {
            self.index = Some(0);
            self.tracks.first()
        } else {
            None
        }
    }

    /// The track [`Self::next_track`] would select, *without* advancing.
    /// Mirrors `next_track` exactly (including repeat handling); used to
    /// pick the gapless-prefetch target. Keep the two in lockstep — the
    /// parity test below catches drift.
    pub fn peek_next(&self) -> Option<&Track> {
        if self.tracks.is_empty() {
            return None;
        }
        let i = match self.index {
            None => 0,
            Some(i) => {
                if self.repeat == Repeat::One {
                    return self.tracks.get(i);
                }
                i + 1
            }
        };
        if i < self.tracks.len() {
            self.tracks.get(i)
        } else if self.repeat == Repeat::All {
            self.tracks.first()
        } else {
            None
        }
    }

    /// Go back to the previous track. Wraps to the end when repeat is all.
    pub fn previous(&mut self) -> Option<&Track> {
        let i = match self.index {
            None => return None,
            Some(0) => {
                if self.repeat == Repeat::All && !self.tracks.is_empty() {
                    self.tracks.len() - 1
                } else {
                    return None;
                }
            }
            Some(i) => i - 1,
        };
        self.index = Some(i);
        self.tracks.get(i)
    }

    /// Remove the track at `index`, adjusting the current index so it keeps
    /// pointing at a sensible track.
    pub fn remove(&mut self, index: usize) -> Option<Track> {
        if index >= self.tracks.len() {
            return None;
        }
        let removed = self.tracks.remove(index);
        if let Some(cur) = self.index {
            if index < cur {
                self.index = Some(cur - 1);
            } else if cur == index {
                self.index = if self.tracks.is_empty() {
                    None
                } else {
                    Some(index.min(self.tracks.len() - 1))
                };
            }
        }
        Some(removed)
    }

    /// Insert `track` at `index`, clamped to the end of the queue.
    ///
    /// When the insert lands at or before the playback cursor the cursor
    /// shifts by one, so the track that is playing keeps playing — an
    /// "add next" must not steal the current track's slot. Duplicates are
    /// allowed by design: the row queue buttons stack a copy per click.
    pub fn insert_at(&mut self, index: usize, track: Track) {
        let index = index.min(self.tracks.len());
        self.tracks.insert(index, track);
        if let Some(cur) = self.index {
            if index <= cur {
                self.index = Some(cur + 1);
            }
        }
    }

    /// Fisher-Yates shuffle in place, seeded from the system clock.
    pub fn shuffle(&mut self) {
        let n = self.tracks.len();
        if n <= 1 {
            return;
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x2545F491_4F6CDD1D);
        let mut state = seed | 1;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for i in (1..n).rev() {
            let j = (next_u64() % (i as u64 + 1)) as usize;
            self.tracks.swap(i, j);
        }
        self.index = None;
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
        self.index = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use impulse_core::{ItemId, SourceId, Track};
    use std::time::Duration;

    fn sample_track(id: &str) -> Track {
        Track {
            id: ItemId::new(id),
            source: SourceId::jellyfin("test"),
            title: format!("Track {id}"),
            track_number: None,
            disc_number: None,
            duration: Duration::from_secs(180),
            album: "Test Album".into(),
            album_id: None,
            artist: "Test Artist".into(),
            artist_id: None,
            year: None,
            genre: None,
            format: None,
            image_url: None,
            normalization_gain: None,
            album_normalization_gain: None,
        }
    }

    #[test]
    fn queue_next_prev_wrap() {
        let tracks = vec![sample_track("t1"), sample_track("t2"), sample_track("t3")];
        let mut queue = QueueManager::new(tracks);

        // Initially no current track.
        assert!(queue.current().is_none());
        assert_eq!(queue.current_index(), None);

        // Play first track.
        queue.play_at(0);
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");
        assert_eq!(queue.current_index(), Some(0));

        // Next → t2.
        queue.next_track();
        assert_eq!(queue.current().unwrap().id.as_str(), "t2");

        // Next → t3.
        queue.next_track();
        assert_eq!(queue.current().unwrap().id.as_str(), "t3");

        // Next → exhausted (None).
        assert!(queue.next_track().is_none());

        // Previous → t2.
        queue.previous();
        assert_eq!(queue.current().unwrap().id.as_str(), "t2");

        // Previous → t1.
        queue.previous();
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");

        // Previous → None (no wrap when repeat is off).
        assert!(queue.previous().is_none());
    }

    #[test]
    fn queue_repeat_all_wraps() {
        let tracks = vec![sample_track("t1"), sample_track("t2")];
        let mut queue = QueueManager::new(tracks);
        queue.set_repeat(Repeat::All);

        queue.play_at(0);
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");

        queue.next_track();
        assert_eq!(queue.current().unwrap().id.as_str(), "t2");

        // Next wraps to first.
        queue.next_track();
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");

        // Previous from first wraps to last.
        queue.previous();
        assert_eq!(queue.current().unwrap().id.as_str(), "t2");
    }

    #[test]
    fn queue_repeat_one_stays() {
        let tracks = vec![sample_track("t1"), sample_track("t2")];
        let mut queue = QueueManager::new(tracks);
        queue.set_repeat(Repeat::One);

        queue.play_at(0);
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");

        // Next stays on t1.
        queue.next_track();
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");

        // Previous stays on t1.
        queue.previous();
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");
    }

    /// `peek_next` must agree with what `next_track` would select, at every
    /// queue position and under every repeat mode. Gapless prefetch trusts
    /// `peek_next`; if the two drift, the engine would enqueue the wrong
    /// track and the handoff would play the wrong audio.
    #[test]
    fn peek_next_matches_next_track_at_every_position() {
        for repeat in [Repeat::Off, Repeat::One, Repeat::All] {
            let make = || {
                QueueManager::new(vec![
                    sample_track("t1"),
                    sample_track("t2"),
                    sample_track("t3"),
                ])
            };
            let mut a = make();
            let mut b = make();
            a.set_repeat(repeat);
            b.set_repeat(repeat);

            // Walk the queue forward; at each step the peeked track must be
            // exactly the one `next_track` returns, without mutating `b`.
            for _ in 0..6 {
                let peeked = b.peek_next().map(|t| t.id.as_str().to_string());
                let actual = a.next_track().map(|t| t.id.as_str().to_string());
                assert_eq!(peeked, actual, "repeat={repeat:?}");
                // Advance the peeked queue too, then re-assert from the new
                // position (peek is pure, so re-running it is safe).
                b.next_track();
            }
        }
    }

    /// `peek_next` must not disturb the queue: the current track and index
    /// are unchanged after peeking, and a later `next_track` still agrees.
    #[test]
    fn peek_next_does_not_mutate() {
        let mut queue = QueueManager::new(vec![sample_track("t1"), sample_track("t2")]);
        queue.play_at(0);
        assert!(queue.peek_next().is_some());
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");
        assert_eq!(queue.current_index(), Some(0));
        // Still advances to t2 afterwards.
        assert_eq!(queue.next_track().unwrap().id.as_str(), "t2");
    }

    #[test]
    fn insert_at_positions_and_cursor_shift() {
        let mut queue = QueueManager::new(vec![sample_track("t1"), sample_track("t2")]);
        queue.play_at(0);

        // Insert before the cursor: current track shifts to index 1.
        queue.insert_at(0, sample_track("new"));
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.current().unwrap().id.as_str(), "t1");
        assert_eq!(queue.tracks()[0].id.as_str(), "new");

        // Insert after the cursor: current track is untouched.
        queue.insert_at(2, sample_track("next"));
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.tracks()[2].id.as_str(), "next");
        assert_eq!(queue.next_track().unwrap().id.as_str(), "next");

        // Append past the end clamps to the tail.
        queue.insert_at(99, sample_track("tail"));
        assert_eq!(queue.len(), 5);
        assert_eq!(queue.tracks()[4].id.as_str(), "tail");

        // Duplicates stack: same id twice, in order. The insertion lands at
        // or before the cursor, so the cursor shifts and the current track
        // ("next", now at index 3) keeps playing.
        queue.insert_at(1, sample_track("new"));
        assert_eq!(queue.len(), 6);
        assert_eq!(queue.tracks()[0].id.as_str(), "new");
        assert_eq!(queue.tracks()[1].id.as_str(), "new");
        assert_eq!(queue.tracks()[2].id.as_str(), "t1");
        assert_eq!(queue.current_index(), Some(3));
        assert_eq!(queue.current().unwrap().id.as_str(), "next");
    }

    #[test]
    fn insert_at_with_idle_queue_keeps_cursor_unset() {
        let mut queue = QueueManager::new(vec![]);
        queue.insert_at(0, sample_track("t1"));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.current_index(), None);
    }
}
