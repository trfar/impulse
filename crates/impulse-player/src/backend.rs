//! Audio backend seam. The engine drives playback through [`AudioBackend`]
//! instead of talking to rodio directly, so the tick state machine (advance
//! latch, gapless handoff, queue-end handling) is testable without an audio
//! device — headless CI has no sound card, and `PlayerEngine::new` degrades
//! to a no-op player there, which would leave the interesting paths
//! untested.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use rodio::Source as _;

use crate::stream::AudioReader;

/// Create an error callback that latches audio stream errors (device
/// unplugged mid-playback, etc.) into a shared slot, so the engine can
/// surface them. The returned closure is `Clone` so rodio's config-fallback
/// path can carry the same reporter.
pub fn output_error_reporter(slot: Arc<Mutex<Option<String>>>) -> impl FnMut(cpal::Error) + Clone {
    move |err: cpal::Error| {
        *slot.lock().unwrap() = Some(format!("audio output error: {err}"));
    }
}

/// Open the default output sink, reporting stream errors into `error_slot`.
/// Mirrors rodio's `open_default_sink` device fallback (other non-null
/// output devices when the default fails to open) so startup robustness is
/// unchanged; `None` when no usable device exists (headless).
pub fn open_default_sink(error_slot: Arc<Mutex<Option<String>>>) -> Option<rodio::MixerDeviceSink> {
    let reporter = output_error_reporter(Arc::clone(&error_slot));
    let result = rodio::DeviceSinkBuilder::from_default_device()
        .and_then(|b| b.with_error_callback(reporter.clone()).open_stream());

    if result.is_ok() {
        return result.ok();
    }

    // Default failed: try other non-null output devices.
    let devices = cpal::default_host().output_devices().ok()?;
    devices
        .filter(|dev| {
            dev.description()
                .map(|desc| desc.driver().is_some_and(|driver| driver != "null"))
                .unwrap_or(false)
        })
        .find_map(|d| {
            rodio::DeviceSinkBuilder::from_device(d)
                .ok()?
                .with_error_callback(reporter.clone())
                .open_sink_or_fallback()
                .ok()
        })
}

/// The slice of the audio backend the engine drives. Implementations must be
/// usable across threads (the engine hands sources over from the UI thread).
pub trait AudioBackend: Send + Sync {
    /// Append a source to the play queue. It starts as soon as everything
    /// queued before it has finished, so appending while audio is playing
    /// gives a gapless transition. Returns `false` if the source could not
    /// be decoded (the queue is left untouched in that case).
    ///
    /// `gain_db` is an optional loudness-normalization gain (dB) applied to
    /// this source only, composed with (not folded into) the player volume, so
    /// per-track normalization stays correct across a gapless handoff. Pass
    /// `None` to play the source unaltered.
    fn append(&self, source: Box<dyn AudioReader>, gain_db: Option<f32>) -> bool;

    /// Drop everything queued and stop.
    fn clear(&self);

    /// True when nothing is queued or playing.
    fn is_empty(&self) -> bool;

    /// Number of sounds in the queue, including the one playing.
    fn len(&self) -> usize;

    /// Position within the sound that is currently playing.
    fn position(&self) -> Duration;

    /// Start (or resume) playback.
    fn play(&self);

    /// Pause playback.
    fn pause(&self);

    /// Stop and empty the queue.
    fn stop(&self);

    /// Set the output volume, `0.0..=1.0`.
    fn set_volume(&self, v: f32);
}

/// [`AudioBackend`] over a rodio [`rodio::Player`].
pub struct RodioBackend {
    player: rodio::Player,
}

impl RodioBackend {
    pub fn new(player: rodio::Player) -> Self {
        Self { player }
    }
}

impl AudioBackend for RodioBackend {
    fn append(&self, source: Box<dyn AudioReader>, gain_db: Option<f32>) -> bool {
        // `Box<dyn AudioReader>` is itself `Read + Seek + Send`, which is
        // what the decoder probes and pulls from.
        match rodio::Decoder::new(source) {
            Ok(decoder) => {
                // Normalization is applied per-source in the decoded f32
                // domain (one multiply per sample) so it composes with the
                // player's global volume and survives gapless handoffs.
                match gain_db {
                    Some(gain) => self.player.append(decoder.amplify_decibel(gain)),
                    None => self.player.append(decoder),
                }
                true
            }
            Err(_) => false,
        }
    }

    fn clear(&self) {
        self.player.clear();
    }

    fn is_empty(&self) -> bool {
        self.player.empty()
    }

    fn len(&self) -> usize {
        self.player.len()
    }

    fn position(&self) -> Duration {
        self.player.get_pos()
    }

    fn play(&self) {
        self.player.play();
    }

    fn pause(&self) {
        self.player.pause();
    }

    fn stop(&self) {
        self.player.stop();
    }

    fn set_volume(&self, v: f32) {
        self.player.set_volume(v);
    }
}
