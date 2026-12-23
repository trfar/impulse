//! rodio-backed playback engine.
//!
//! rodio 0.23 model: a [`MixerDeviceSink`] owns the audio device; a [`Player`]
//! (which owns its state via `Arc`, so it is `'static`) is connected to the
//! sink's mixer. Tracks are resolved to [`AudioSource`] by an injected
//! [`RemoteOpener`] owned by the SDK layer — credentials never reach here.

use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use impulse_core::{format_duration, Track};

use crate::backend::{self, AudioBackend, RodioBackend};
use crate::launch::LaunchTracker;
use crate::opener::{AudioSource, RemoteOpener};
use crate::queue::QueueManager;
use crate::stream::AudioReader;

/// High-level playback state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

/// What [`PlayerEngine::tick`] decided after polling the player. The engine
/// never fetches or plays on its own; it reports what *should* play next and
/// the app layer fetches it asynchronously (keeping the UI thread free).
#[derive(Debug, Clone, PartialEq)]
pub enum TickEvent {
    /// Nothing happened; playback continues.
    Nothing,
    /// The current track finished and the queue advanced to this track.
    /// The caller should fetch its audio and call [`PlayerEngine::play_source`].
    /// Boxed to keep the enum small: `Track` is ~300 bytes and this variant
    /// would otherwise inflate every `Nothing`/`Ended` event.
    Advanced(Box<Track>),
    /// The queue advanced *seamlessly*: the next track's source had already
    /// been appended (gapless prefetch via [`PlayerEngine::enqueue_next`])
    /// and the backend started it when the previous source ended. There is
    /// nothing to fetch — the event only tells the app that the queue moved
    /// on, so it can drop any prefetch bookkeeping.
    Handoff(Box<Track>),
    /// The queue reached its end (repeat off).
    Ended,
    /// An audio output error was detected (device unplugged, stream failure).
    /// The engine has cleared the playback state; the app should surface the
    /// error message to the user.
    OutputError(String),
}

pub struct PlayerEngine {
    /// Keeps the audio device + mixer alive. Must outlive the backend.
    _device_sink: Option<rodio::MixerDeviceSink>,
    /// The audio backend; `None` when no output device is available (the
    /// engine then degrades to a no-op player rather than panicking).
    backend: Option<Arc<dyn AudioBackend>>,
    queue: QueueManager,
    launches: LaunchTracker,
    opener: Option<Arc<dyn RemoteOpener>>,
    state: PlaybackState,
    volume: f32,
    /// The track whose source is appended *after* the current one (gapless
    /// prefetch). Consumed by [`Self::tick`] when the handoff happens.
    queued_next: Option<Track>,
    /// Latch: an [`TickEvent::Advanced`] was reported and the app has not
    /// appended a source since. While set, the player being empty must not
    /// advance the queue again — the fetch is in flight, and re-advancing
    /// on every tick would skip tracks.
    advance_pending: bool,
    /// Latches audio output errors (device unplug, stream failure) from rodio's
    /// error callback so [`Self::tick`] can surface them once.
    output_error: Arc<Mutex<Option<String>>>,
    /// Last known playback position (for stall detection).
    last_position: Duration,
    /// Number of consecutive ticks with no position change while playing.
    stalled_ticks: u32,
}

impl PlayerEngine {
    /// Consecutive ticks with no position change before treating playback as
    /// stalled (watchdog). ~3 seconds at 250ms tick interval.
    const STALL_TICKS: u32 = 12;

    /// Create an engine bound to the default audio output. Prefers the
    /// native rate-preserving backend (`crate::native`), falling back to
    /// rodio when it cannot be created (no device). `IMPULSE_AUDIO_BACKEND=rodio`
    /// forces the rodio backend. If no device is available at all, the
    /// backend is `None` and playback becomes a no-op rather than a panic.
    pub fn new() -> Self {
        let output_error = Arc::new(Mutex::new(None));
        let mut device_sink = None;
        let mut backend: Option<Arc<dyn AudioBackend>> = None;
        if std::env::var("IMPULSE_AUDIO_BACKEND").as_deref() != Ok("rodio") {
            if let Some(native) = crate::native::NativeBackend::new(Arc::clone(&output_error)) {
                backend = Some(Arc::new(native));
            }
        }
        if backend.is_none() {
            if let Some(sink) = backend::open_default_sink(Arc::clone(&output_error)) {
                backend = Some(Arc::new(RodioBackend::new(rodio::Player::connect_new(
                    sink.mixer(),
                ))));
                device_sink = Some(sink);
            }
        }
        Self {
            _device_sink: device_sink,
            backend,
            queue: QueueManager::new(Vec::new()),
            launches: LaunchTracker::new(),
            opener: None,
            state: PlaybackState::Stopped,
            volume: 1.0,
            queued_next: None,
            advance_pending: false,
            output_error,
            last_position: Duration::ZERO,
            stalled_ticks: 0,
        }
    }

    /// Create an engine over an injected backend — the seam used to test the
    /// tick state machine (advance latch, gapless handoff) without an audio
    /// device.
    pub fn with_backend(backend: Arc<dyn AudioBackend>) -> Self {
        Self {
            _device_sink: None,
            backend: Some(backend),
            queue: QueueManager::new(Vec::new()),
            launches: LaunchTracker::new(),
            opener: None,
            state: PlaybackState::Stopped,
            volume: 1.0,
            queued_next: None,
            advance_pending: false,
            output_error: Arc::new(Mutex::new(None)),
            last_position: Duration::ZERO,
            stalled_ticks: 0,
        }
    }

    pub fn set_queue(&mut self, tracks: Vec<Track>) {
        self.queue = QueueManager::new(tracks);
        // A fresh queue invalidates any gapless handoff in flight.
        self.queued_next = None;
        self.advance_pending = false;
    }

    pub fn queue(&self) -> &QueueManager {
        &self.queue
    }

    pub fn queue_mut(&mut self) -> &mut QueueManager {
        &mut self.queue
    }

    pub fn set_opener(&mut self, opener: Arc<dyn RemoteOpener>) {
        self.opener = Some(opener);
    }

    pub fn state(&self) -> PlaybackState {
        self.state
    }

    pub fn has_output(&self) -> bool {
        self.backend.is_some()
    }

    pub fn current_track(&self) -> Option<&Track> {
        self.queue.current()
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Current playback position within the current track.
    pub fn position(&self) -> Duration {
        self.backend
            .as_ref()
            .map(|b| b.position())
            .unwrap_or(Duration::ZERO)
    }

    /// Play the queue's current track.
    pub fn play_current(&mut self) {
        if let Some(track) = self.queue.current().cloned() {
            self.play_track(&track);
        }
    }

    /// Resolve a track through the opener and start playback.
    pub fn play_track(&mut self, track: &Track) {
        let source = self.opener.as_ref().and_then(|op| op.locate(track).ok());
        match source {
            Some(source) => self.play_source(source),
            None => self.state = PlaybackState::Stopped,
        }
    }

    /// Decode and play an already-resolved [`AudioSource`]. Clears anything
    /// queued (including a gapless handoff) and resets the advance latch.
    pub fn play_source(&mut self, source: AudioSource) {
        self.launches.launch();

        // Both variants reduce to a `Read + Seek` for the backend. The
        // streamed path reads lazily from a bounded buffer, so the whole
        // file is never held.
        let reader: Box<dyn AudioReader> = match source {
            AudioSource::Bytes(b) => Box::new(Cursor::new(b)),
            AudioSource::Stream(r) => r,
        };

        let played = if let Some(backend) = self.backend.as_ref() {
            backend.clear();
            // Normalization gain for the track this source belongs to. The
            // queue index is set (play_at) before playback starts, so the
            // current track is authoritative here; `None` plays unaltered.
            let gain_db = self.queue.current().and_then(|t| t.normalization_gain_db());
            let ok = backend.append(reader, gain_db);
            if ok {
                backend.play();
                backend.set_volume(self.volume);
            }
            ok
        } else {
            false
        };

        self.queued_next = None;
        self.advance_pending = false;
        // A fresh source starts from a clean error state: drop any error a
        // previous track's feeder may have latched (e.g. one reported after
        // the engine had already stopped) so it cannot surface against — and
        // stop — the new playback.
        *self.output_error.lock().unwrap() = None;
        self.state = if played {
            PlaybackState::Playing
        } else {
            PlaybackState::Stopped
        };
    }

    /// The track after the current one *without* advancing the queue — the
    /// gapless-prefetch target. `None` when the queue is exhausted (repeat
    /// off) or playback is stopped.
    pub fn peek_next_track(&self) -> Option<&Track> {
        if self.state == PlaybackState::Stopped {
            return None;
        }
        self.queue.peek_next()
    }

    /// The track whose source is already appended after the current one, if
    /// a gapless prefetch has been committed via [`Self::enqueue_next`].
    pub fn queued_next(&self) -> Option<&Track> {
        self.queued_next.as_ref()
    }

    /// Append `track`'s source so it starts the moment the current source
    /// ends (gapless handoff). `track` must be what [`Self::peek_next_track`]
    /// selects — the check is enforced here. Allowed while paused (the
    /// handoff then fires on resume). Returns `false`, without touching the
    /// backend, when playback is stopped, a source is already queued, the
    /// track does not match, or decoding fails; the caller should then drop
    /// the reader (its feeder task exits on its own).
    pub fn enqueue_next(&mut self, track: &Track, reader: Box<dyn AudioReader>) -> bool {
        let Some(backend) = self.backend.as_ref() else {
            return false;
        };
        if self.state == PlaybackState::Stopped {
            return false;
        }
        if self.queued_next.is_some() {
            return false;
        }
        if self.queue.peek_next().map(|t| &t.id) != Some(&track.id) {
            return false;
        }
        if !backend.append(reader, track.normalization_gain_db()) {
            return false;
        }
        self.queued_next = Some(track.clone());
        true
    }

    pub fn pause(&mut self) {
        if let Some(backend) = self.backend.as_ref() {
            backend.pause();
        }
        self.state = PlaybackState::Paused;
    }

    pub fn resume(&mut self) {
        if let Some(backend) = self.backend.as_ref() {
            backend.play();
        }
        self.state = PlaybackState::Playing;
    }

    pub fn stop(&mut self) {
        if let Some(backend) = self.backend.as_ref() {
            backend.stop();
        }
        self.launches.finish();
        self.queued_next = None;
        self.advance_pending = false;
        self.state = PlaybackState::Stopped;
    }

    /// Skip to the next track in the queue. Returns the track the caller
    /// should fetch and play; `None` means the queue is exhausted. Any
    /// gapless handoff in flight is invalidated (the caller's subsequent
    /// [`Self::play_source`] clears the backend queue).
    pub fn next_track(&mut self) -> Option<Track> {
        self.queued_next = None;
        self.advance_pending = false;
        self.queue.next_track().cloned()
    }

    /// Go back to the previous track. Returns the track to fetch and play.
    /// Invalidates any gapless handoff in flight, like [`Self::next_track`].
    pub fn previous(&mut self) -> Option<Track> {
        self.queued_next = None;
        self.advance_pending = false;
        self.queue.previous().cloned()
    }

    /// Poll for playback transitions. Call periodically (e.g. from the UI
    /// drainer in `main.rs`). The engine stays synchronous and non-blocking: it only
    /// *reports* what should happen next and the app layer acts on it.
    ///
    /// Five things can happen:
    ///
    /// * an audio output error was latched (device unplugged, stream failure)
    ///   → [`TickEvent::OutputError`], engine stops;
    /// * a gapless handoff is pending (the next source was appended early)
    ///   → [`TickEvent::Handoff`], queue moves on, nothing to fetch;
    /// * nothing is queued and no advance is in flight →
    ///   [`TickEvent::Advanced`], the app must fetch the next track. The
    ///   advance is latched until a source is appended again, so a slow
    ///   fetch cannot make the queue skip tracks on successive ticks;
    /// * the queue is exhausted → [`TickEvent::Ended`];
    /// * playback is stalled (position not advancing for ~3s) → treated as an
    ///   output error (device went away silently without an error callback).
    pub fn tick(&mut self) -> TickEvent {
        if self.state != PlaybackState::Playing {
            return TickEvent::Nothing;
        }

        // Check for latched output errors first.
        if let Some(err) = self.take_output_error() {
            self.state = PlaybackState::Stopped;
            self.queued_next = None;
            self.advance_pending = false;
            self.stalled_ticks = 0;
            return TickEvent::OutputError(err);
        }

        let Some(backend) = self.backend.as_ref() else {
            return TickEvent::Nothing;
        };
        let len = backend.len();

        if len == 0 {
            // An advance was already reported and no source has been
            // appended since: the fetch is in flight. Wait instead of
            // skipping further tracks.
            if self.advance_pending {
                return TickEvent::Nothing;
            }
            self.launches.finish();
            return match self.queue.next_track().cloned() {
                Some(track) => {
                    self.advance_pending = true;
                    TickEvent::Advanced(Box::new(track))
                }
                None => {
                    self.state = PlaybackState::Stopped;
                    TickEvent::Ended
                }
            };
        }

        // Something is playing or queued: a previously reported advance has
        // been served by an appended source.
        self.advance_pending = false;

        if len == 1 {
            if let Some(track) = self.queued_next.take() {
                // The prefetched source is now the only one left: the
                // previous source ended and the backend started ours
                // seamlessly. Move the queue onto it — `next_track` selects
                // exactly what `peek_next` would have, for every repeat mode
                // (repeat-one keeps the index on the same track).
                self.launches.finish();
                let advanced = self.queue.next_track();
                debug_assert_eq!(
                    advanced.map(|t| &t.id),
                    Some(&track.id),
                    "queue advanced to a different track than the handoff"
                );
                return TickEvent::Handoff(Box::new(track));
            }
        }

        // Stall detection: if the position hasn't changed for STALL_TICKS
        // consecutive ticks while something is playing, the output device
        // has likely gone away silently (no error callback fired). Treat it
        // as an output error so the app can surface it.
        let pos = backend.position();
        if pos == self.last_position {
            self.stalled_ticks += 1;
            if self.stalled_ticks >= Self::STALL_TICKS {
                let msg = format!(
                    "playback stalled at {} (output device may be unavailable)",
                    format_duration(pos)
                );
                self.state = PlaybackState::Stopped;
                self.queued_next = None;
                self.advance_pending = false;
                self.stalled_ticks = 0;
                return TickEvent::OutputError(msg);
            }
        } else {
            self.stalled_ticks = 0;
            self.last_position = pos;
        }

        TickEvent::Nothing
    }

    pub fn set_volume(&mut self, v: f32) {
        self.volume = v.clamp(0.0, 1.0);
        if let Some(backend) = self.backend.as_ref() {
            backend.set_volume(self.volume);
        }
    }

    /// Take (and clear) any latched audio output error. Returns `None` if no
    /// error has been reported. Call this from the app layer to surface the
    /// error to the user and clear it for the next occurrence.
    pub fn take_output_error(&self) -> Option<String> {
        self.output_error.lock().unwrap().take()
    }

    /// Latch a fatal error reported from outside the engine — e.g. the
    /// worker's audio feeder when a network stream died and resume attempts
    /// were exhausted. The next [`Self::tick`] surfaces it as
    /// [`TickEvent::OutputError`] and stops playback, *before* the
    /// empty-player queue-advance logic runs: a dead stream is reported to
    /// the user instead of being mistaken for end-of-track (which would
    /// silently skip to the next track).
    pub fn report_stream_error(&self, msg: String) {
        *self.output_error.lock().unwrap() = Some(msg);
    }
}

impl Default for PlayerEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Repeat;
    use impulse_core::{ItemId, SourceId};
    use std::sync::Mutex;

    /// A [`AudioBackend`] that records queue operations without an audio
    /// device. Tests drive source lifetimes explicitly (`finish_one`).
    #[derive(Default)]
    struct FakeBackend {
        state: Mutex<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        /// Sounds in the queue, including the one playing.
        len: usize,
        position: Duration,
    }

    impl FakeBackend {
        /// Simulate the playing source finishing: one sound leaves the queue
        /// and the next one (if any) starts automatically — exactly what the
        /// rodio backend does when a `Done` wrapper fires.
        fn finish_one(&self) {
            let mut s = self.state.lock().unwrap();
            s.len = s.len.saturating_sub(1);
        }
    }

    impl AudioBackend for FakeBackend {
        fn append(&self, _source: Box<dyn AudioReader>, _gain_db: Option<f32>) -> bool {
            self.state.lock().unwrap().len += 1;
            true
        }
        fn clear(&self) {
            self.state.lock().unwrap().len = 0;
        }
        fn is_empty(&self) -> bool {
            self.state.lock().unwrap().len == 0
        }
        fn len(&self) -> usize {
            self.state.lock().unwrap().len
        }
        fn position(&self) -> Duration {
            self.state.lock().unwrap().position
        }
        fn play(&self) {}
        fn pause(&self) {}
        fn stop(&self) {
            self.state.lock().unwrap().len = 0;
        }
        fn set_volume(&self, _v: f32) {}
    }

    fn track(id: &str) -> Track {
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

    fn reader() -> Box<dyn AudioReader> {
        Box::new(Cursor::new(Vec::new()))
    }

    fn bytes() -> AudioSource {
        AudioSource::Bytes(Vec::new())
    }

    /// Engine over a fake backend with `tracks` queued and `repeat` set;
    /// nothing is playing yet.
    fn engine_with(tracks: Vec<Track>, repeat: Repeat) -> (PlayerEngine, Arc<FakeBackend>) {
        let fake = Arc::new(FakeBackend::default());
        let mut engine = PlayerEngine::with_backend(Arc::clone(&fake) as Arc<dyn AudioBackend>);
        engine.set_queue(tracks);
        engine.queue_mut().set_repeat(repeat);
        (engine, fake)
    }

    /// The advance latch: after `Advanced` is reported, an empty player must
    /// not advance the queue again until a source is appended. Without the
    /// latch, a fetch slower than the tick interval skips tracks.
    #[test]
    fn advance_latch_prevents_track_skipping() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b"), track("c")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes()); // "a" playing
        fake.finish_one();

        assert_eq!(engine.tick(), TickEvent::Advanced(Box::new(track("b"))));
        // The fetch is in flight: further ticks must stay quiet.
        assert_eq!(engine.tick(), TickEvent::Nothing);
        assert_eq!(engine.tick(), TickEvent::Nothing);

        // StreamReady("b") lands: append, latch clears.
        engine.play_source(bytes());
        fake.finish_one();
        assert_eq!(engine.tick(), TickEvent::Advanced(Box::new(track("c"))));
    }

    /// The gapless handoff: a prefetched source is appended, the previous
    /// source ends, the backend starts the prefetched one seamlessly, and
    /// the queue moves onto it without any fetch.
    #[test]
    fn gapless_handoff_advances_queue() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes()); // "a" playing, len 1

        let next = engine.peek_next_track().unwrap().id.clone();
        assert_eq!(next.as_str(), "b");
        assert!(engine.enqueue_next(&track("b"), reader()));
        assert_eq!(engine.queued_next().unwrap().id.as_str(), "b");
        assert_eq!(fake.len(), 2);

        fake.finish_one(); // "a" ends; "b" starts automatically
        assert_eq!(engine.tick(), TickEvent::Handoff(Box::new(track("b"))));
        assert_eq!(engine.current_track().unwrap().id.as_str(), "b");
        assert!(engine.queued_next().is_none());

        // "b" is the only source now: ticks are quiet, no re-handoff.
        assert_eq!(engine.tick(), TickEvent::Nothing);
    }

    /// Repeat-one: the prefetch target is the current track itself and the
    /// handoff keeps the queue index put.
    #[test]
    fn handoff_repeat_one_keeps_index() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::One);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());

        assert_eq!(engine.peek_next_track().unwrap().id.as_str(), "a");
        assert!(engine.enqueue_next(&track("a"), reader()));

        fake.finish_one();
        assert_eq!(engine.tick(), TickEvent::Handoff(Box::new(track("a"))));
        assert_eq!(engine.queue().current_index(), Some(0));
    }

    /// Repeat-all: the handoff wraps from the last track to the first.
    #[test]
    fn handoff_repeat_all_wraps() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::All);
        engine.queue_mut().play_at(1); // "b" is last
        engine.play_source(bytes());

        assert_eq!(engine.peek_next_track().unwrap().id.as_str(), "a");
        assert!(engine.enqueue_next(&track("a"), reader()));

        fake.finish_one();
        assert_eq!(engine.tick(), TickEvent::Handoff(Box::new(track("a"))));
        assert_eq!(engine.current_track().unwrap().id.as_str(), "a");
    }

    /// `enqueue_next` refuses when the engine is not playing, the track is
    /// not the queue's next, or a source is already queued.
    #[test]
    fn enqueue_next_rejection_cases() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::Off);

        // Not playing.
        assert!(!engine.enqueue_next(&track("b"), reader()));

        engine.queue_mut().play_at(0);
        engine.play_source(bytes());

        // Wrong track (peek selects "b", caller offers "a").
        assert!(!engine.enqueue_next(&track("a"), reader()));

        // Correct track, then a second enqueue is refused.
        assert!(engine.enqueue_next(&track("b"), reader()));
        assert!(!engine.enqueue_next(&track("b"), reader()));
        assert_eq!(fake.len(), 2);
    }

    /// A prefetch that becomes ready while paused is still enqueued: the
    /// handoff fires when playback resumes.
    #[test]
    fn enqueue_next_allowed_while_paused() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());
        engine.pause();
        assert!(engine.enqueue_next(&track("b"), reader()));
        assert_eq!(fake.len(), 2);

        fake.finish_one();
        // Paused: tick is inactive — no handoff yet.
        assert_eq!(engine.tick(), TickEvent::Nothing);
        engine.resume();
        assert_eq!(engine.tick(), TickEvent::Handoff(Box::new(track("b"))));
    }

    /// Exhausted queue (repeat off): `Ended`, engine stops.
    #[test]
    fn ended_when_queue_exhausted() {
        let (mut engine, fake) = engine_with(vec![track("a")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());
        fake.finish_one();

        assert_eq!(engine.tick(), TickEvent::Ended);
        assert_eq!(engine.state(), PlaybackState::Stopped);
    }

    /// User navigation invalidates an in-flight handoff: no stale handoff
    /// can fire after a skip, and the queue resumes normal advancing.
    #[test]
    fn navigation_invalidates_handoff() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b"), track("c")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());
        assert!(engine.enqueue_next(&track("b"), reader()));

        engine.next_track(); // user skips
        assert!(engine.queued_next().is_none());

        // Both rodio sources end; the next tick advances normally (to "c"),
        // with no handoff of the invalidated "b" prefetch.
        fake.finish_one();
        fake.finish_one();
        assert_eq!(engine.tick(), TickEvent::Advanced(Box::new(track("c"))));
    }

    /// A stopped or paused engine never emits transitions.
    #[test]
    fn tick_noop_when_not_playing() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::Off);
        assert_eq!(engine.tick(), TickEvent::Nothing);

        engine.queue_mut().play_at(0);
        engine.play_source(bytes());
        engine.pause();
        assert_eq!(engine.tick(), TickEvent::Nothing);

        engine.resume();
        fake.finish_one();
        assert_eq!(engine.tick(), TickEvent::Advanced(Box::new(track("b"))));
    }

    /// `peek_next_track` is gated on playback state — prefetch makes no
    /// sense while stopped, but stays available while paused.
    #[test]
    fn peek_next_requires_not_stopped() {
        let (mut engine, _fake) = engine_with(vec![track("a"), track("b")], Repeat::Off);
        assert!(engine.peek_next_track().is_none());
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());
        assert!(engine.peek_next_track().is_some());
        engine.pause();
        assert!(engine.peek_next_track().is_some());
    }

    /// Latched output errors are surfaced once by `tick` and clear the engine
    /// state. This simulates a device unplugged mid-playback (rodio's error
    /// callback fires, latches the message).
    #[test]
    fn output_error_surfaces_and_stops() {
        let (mut engine, _fake) = engine_with(vec![track("a")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());

        // Simulate an output error being latched (as rodio's error callback does).
        *engine.output_error.lock().unwrap() = Some("device unplugged".to_string());

        // Next tick surfaces the error and stops the engine.
        match engine.tick() {
            TickEvent::OutputError(msg) => assert!(msg.contains("device unplugged")),
            _ => panic!("expected OutputError"),
        }
        assert_eq!(engine.state(), PlaybackState::Stopped);

        // Error is cleared after being taken; subsequent ticks are quiet.
        assert!(engine.take_output_error().is_none());
        assert_eq!(engine.tick(), TickEvent::Nothing);
    }

    /// Regression for spontaneous track skipping: when the worker's feeder
    /// latches a fatal stream error (network died, resume attempts exhausted)
    /// and the drained source leaves the backend empty, `tick` must surface
    /// the error and stop — never advance the queue to the next track. The
    /// error latch is checked before the empty-player advance logic.
    #[test]
    fn stream_error_latch_suppresses_queue_advance() {
        let (mut engine, fake) = engine_with(vec![track("a"), track("b")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());

        // The streamed source ends (buffer drained after a fatal stream
        // error), then the feeder latches the failure before closing.
        fake.finish_one();
        engine.report_stream_error("a: stream lost after 4096 bytes".to_string());

        match engine.tick() {
            TickEvent::OutputError(msg) => assert!(msg.contains("stream lost")),
            TickEvent::Advanced(t) => {
                panic!("queue advanced to {:?} instead of erroring", t.id)
            }
            other => panic!("expected OutputError, got {other:?}"),
        }
        assert_eq!(engine.state(), PlaybackState::Stopped);
    }

    /// Starting a new source clears any stale latched error — e.g. one a
    /// previous track's dead feeder reported after the engine had already
    /// stopped — so it cannot surface against and stop the new playback.
    #[test]
    fn play_source_clears_stale_latched_error() {
        let (mut engine, _fake) = engine_with(vec![track("a")], Repeat::Off);
        engine.report_stream_error("stale from a previous track".to_string());
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());
        assert_eq!(engine.tick(), TickEvent::Nothing);
        assert!(engine.take_output_error().is_none());
    }

    /// Stall detection: if the playback position stops advancing for
    /// `STALL_TICKS` consecutive ticks while something is playing, the engine
    /// treats it as an output error (device went away silently).
    #[test]
    fn stall_detection_triggers_output_error() {
        let (mut engine, _fake) = engine_with(vec![track("a")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());

        // Position starts at 0; first STALL_TICKS-1 ticks are quiet.
        for _ in 0..(PlayerEngine::STALL_TICKS - 1) {
            let event = engine.tick();
            assert!(matches!(event, TickEvent::Nothing));
        }

        // The STALL_TICKS-th tick detects the stall and emits OutputError.
        match engine.tick() {
            TickEvent::OutputError(msg) => assert!(msg.contains("stalled")),
            _ => panic!("expected OutputError from stall"),
        }
        assert_eq!(engine.state(), PlaybackState::Stopped);
    }

    /// Position changes reset the stall counter — no false positive when the
    /// device is working normally.
    #[test]
    fn position_advancement_resets_stall_counter() {
        let (mut engine, fake) = engine_with(vec![track("a")], Repeat::Off);
        engine.queue_mut().play_at(0);
        engine.play_source(bytes());

        // Accumulate STALL_TICKS-1 stall ticks (one short of triggering).
        for _ in 0..(PlayerEngine::STALL_TICKS - 1) {
            assert!(matches!(engine.tick(), TickEvent::Nothing));
        }

        // Position advances: reset the counter.
        fake.state.lock().unwrap().position = Duration::from_secs(1);
        assert!(matches!(engine.tick(), TickEvent::Nothing));

        // Back to stalled position: would take STALL_TICKS again to trigger.
        // We're now at STALL_TICKS-1 ticks since the last position change.
        for _ in 0..(PlayerEngine::STALL_TICKS - 2) {
            assert!(matches!(engine.tick(), TickEvent::Nothing));
        }
        // One more tick would trigger, but we're at STALL_TICKS-1, so still quiet.
        assert!(matches!(engine.tick(), TickEvent::Nothing));
    }

    /// `take_output_error` returns `None` when no error has been latched, and
    /// `Some(msg)` when one has (then clears it).
    #[test]
    fn take_output_error_semantics() {
        let (engine, _fake) = engine_with(vec![track("a")], Repeat::Off);

        // No error initially.
        assert!(engine.take_output_error().is_none());

        // Latch an error.
        *engine.output_error.lock().unwrap() = Some("test error".to_string());
        assert_eq!(engine.take_output_error(), Some("test error".to_string()));

        // Cleared after take.
        assert!(engine.take_output_error().is_none());
    }
}
