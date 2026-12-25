//! Native rate-preserving audio backend.
//!
//! Unlike [`crate::backend::RodioBackend`], this backend decodes with
//! Symphonia directly into native integer PCM and opens a cpal stream at
//! the source's exact sample rate, channel count, and sample format — no
//! resampling, no float mixing, no device-default format. Normalization
//! gain is applied in the integer domain (fixed-point, saturating), so
//! sample rate and bit depth are preserved; the gain itself is the only
//! intentional alteration, and only when the server reported one.
//!
//! Architecture: [`AudioBackend::append`] enqueues a source; a dedicated
//! producer thread probes it, ensures a stream for its format (rebuilding
//! on format change, draining the ring first so the tail is not cut), and
//! decodes packets into a bounded PCM ring. The cpal callback pulls from
//! the ring and applies the global volume as a fixed-point gain. Same-format
//! sources queue seamlessly; a format change costs a stream rebuild gap.
//!
//! Platform notes:
//! * Linux: cpal's PipeWire backend (enabled via the `pipewire` feature).
//!   The vendored cpal 0.18.2 patch sets `node.rate` to the requested stream
//!   rate so PipeWire can select the requested graph rate; a mismatch surfaces
//!   as an output error rather than silent resampling. Verify with `pw-top`.
//! * macOS: cpal sets the AudioUnit stream format but not the device's
//!   nominal sample rate, so [`macos_rate`] sets/restores it around stream
//!   builds (best-effort; failure is logged, the build proceeds).

use std::collections::VecDeque;
use std::io::{Read, Seek};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, StreamConfig, SupportedStreamConfig};
use symphonia::core::audio::AudioBufferRef;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::sample::SampleFormat as SymphoniaSampleFormat;

use crate::backend::AudioBackend;
use crate::stream::AudioReader;

/// Output format for one decoded source: exact rate/channels, and the cpal
/// container format the samples will be written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutputFormat {
    rate: u32,
    channels: usize,
    format: SampleFormat,
}

/// Map a Symphonia native sample format to the cpal container format.
/// 8/16-bit sources play as I16, 24/32-bit as I32 (24-bit values are
/// left-justified in the 32-bit container), float codecs as F32.
fn target_format(sf: SymphoniaSampleFormat) -> SampleFormat {
    match sf {
        SymphoniaSampleFormat::U8
        | SymphoniaSampleFormat::U16
        | SymphoniaSampleFormat::S8
        | SymphoniaSampleFormat::S16 => SampleFormat::I16,
        SymphoniaSampleFormat::U24
        | SymphoniaSampleFormat::U32
        | SymphoniaSampleFormat::S24
        | SymphoniaSampleFormat::S32 => SampleFormat::I32,
        SymphoniaSampleFormat::F32 | SymphoniaSampleFormat::F64 => SampleFormat::F32,
    }
}

/// Sample format of a decoded buffer, from its variant.
fn variant_sample_format(buf: &AudioBufferRef) -> SymphoniaSampleFormat {
    match buf {
        AudioBufferRef::U8(_) => SymphoniaSampleFormat::U8,
        AudioBufferRef::U16(_) => SymphoniaSampleFormat::U16,
        AudioBufferRef::U24(_) => SymphoniaSampleFormat::U24,
        AudioBufferRef::U32(_) => SymphoniaSampleFormat::U32,
        AudioBufferRef::S8(_) => SymphoniaSampleFormat::S8,
        AudioBufferRef::S16(_) => SymphoniaSampleFormat::S16,
        AudioBufferRef::S24(_) => SymphoniaSampleFormat::S24,
        AudioBufferRef::S32(_) => SymphoniaSampleFormat::S32,
        AudioBufferRef::F32(_) => SymphoniaSampleFormat::F32,
        AudioBufferRef::F64(_) => SymphoniaSampleFormat::F64,
    }
}

/// Convert a dB gain to a Q16 fixed-point linear factor (1.0 = 65536).
/// Clamped to a sane range so pathological server values cannot blow up
/// the integer math.
fn db_to_q16(db: f32) -> i32 {
    let factor = 10f32.powf(db / 20.0).clamp(0.0625, 16.0);
    (factor * 65536.0).round() as i32
}

/// Convert a 0.0..=1.0 volume to a Q16 fixed-point linear factor.
fn volume_to_q16(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * 65536.0).round() as i32
}

/// Multiply a full-scale i32 sample by a Q16 factor with rounding and
/// saturation. Identity at q == 65536.
fn apply_gain_i32(v: i32, q: i32) -> i32 {
    if q == 65536 {
        return v;
    }
    if q == 0 {
        return 0;
    }
    let scaled = (v as i64 * q as i64 + 32768) >> 16;
    scaled.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Convert one decoded packet into interleaved full-scale i32 frames,
/// applying the per-source normalization gain. 16-bit sources are shifted
/// left 16, 24-bit left 8, so the ring always holds full-scale values and
/// the callback can shift back down losslessly when gain is unity.
fn convert_packet(buf: &AudioBufferRef, gain_q: i32, out: &mut Vec<i32>) {
    macro_rules! planar {
        ($buf:expr, $map:expr) => {{
            let planes_obj = $buf.planes();
            let planes = planes_obj.planes();
            let frames = buf.frames();
            for plane in planes {
                for &v in plane.iter().take(frames) {
                    out.push(apply_gain_i32($map(v), gain_q));
                }
            }
            interleave_planes(out, planes.len(), frames);
        }};
    }
    match buf {
        AudioBufferRef::U8(b) => planar!(b, |v: u8| (v as i32 - 128) << 24),
        AudioBufferRef::U16(b) => planar!(b, |v: u16| (v as i32 - 32768) << 16),
        AudioBufferRef::U24(b) => planar!(b, |v: symphonia::core::sample::u24| (v.0 as i32
            - 8388608)
            << 8),
        AudioBufferRef::U32(b) => planar!(b, |v: u32| (v as i64 - (1i64 << 31)) as i32),
        AudioBufferRef::S8(b) => planar!(b, |v: i8| (v as i32) << 24),
        AudioBufferRef::S16(b) => planar!(b, |v: i16| (v as i32) << 16),
        AudioBufferRef::S24(b) => planar!(b, |v: symphonia::core::sample::i24| v.0 << 8),
        AudioBufferRef::S32(b) => planar!(b, |v: i32| v),
        AudioBufferRef::F32(b) => {
            planar!(b, |v: f32| (v.clamp(-1.0, 1.0) * i32::MAX as f32) as i32)
        }
        AudioBufferRef::F64(b) => {
            planar!(b, |v: f64| (v.clamp(-1.0, 1.0) * i32::MAX as f64) as i32)
        }
    }
}

/// The conversion above appends plane by plane; this reorders the
/// just-appended `channels * frames` values into frame-major order.
fn interleave_planes(out: &mut Vec<i32>, channels: usize, frames: usize) {
    if channels <= 1 || frames == 0 {
        return;
    }
    let start = out.len() - channels * frames;
    let planar: Vec<i32> = out.drain(start..).collect();
    out.reserve(channels * frames);
    for f in 0..frames {
        for c in 0..channels {
            out.push(planar[c * frames + f]);
        }
    }
}

/// Find a supported config for exactly `rate` Hz / `channels` / `format`.
fn find_config(
    ranges: &[cpal::SupportedStreamConfigRange],
    rate: u32,
    channels: usize,
    format: SampleFormat,
) -> Option<SupportedStreamConfig> {
    ranges.iter().find_map(|range| {
        if range.channels() as usize != channels || range.sample_format() != format {
            return None;
        }
        (*range).try_with_sample_rate(rate)
    })
}

/// Container to retry with when the device reports no stream for `format`.
/// F32 is the universal fallback: every cpal host reports it (cpal's macOS
/// backend reports *only* F32), and the ring always holds full-scale i32,
/// so an F32 stream serves any integer source at its exact rate — no
/// resampling, just the `pull` conversion that already existed. Integer
/// sources prefer the integer container when the device offers one (the
/// PipeWire/FiiO path); this only fires when it does not.
fn fallback_format(format: SampleFormat) -> Option<SampleFormat> {
    (format != SampleFormat::F32).then_some(SampleFormat::F32)
}

/// Whether an existing stream can serve `wanted` without rebuilding: same
/// rate and channels, and either the same container or an F32 container
/// (which serves any integer source, see [`fallback_format`]). Without the
/// F32 clause, a device that only reports F32 would rebuild the stream on
/// every bit-depth change even though one F32 stream covers all of them.
fn stream_reusable(existing: OutputFormat, wanted: OutputFormat) -> bool {
    existing.rate == wanted.rate
        && existing.channels == wanted.channels
        && (existing.format == wanted.format || existing.format == SampleFormat::F32)
}

/// `MediaSource` adapter over an `AudioReader`. Seekability is probed once
/// by `decode_source` (a seek to `End(0)` succeeds for in-memory readers and
/// fails for forward-only network readers) so container formats with a
/// trailing index — MP4/ALAC `moov` — can locate their metadata when the
/// source allows it.
struct ReaderSource {
    inner: Box<dyn AudioReader>,
    seekable: bool,
    byte_len: Option<u64>,
}

impl Read for ReaderSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for ReaderSource {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl MediaSource for ReaderSource {
    fn is_seekable(&self) -> bool {
        self.seekable
    }
    fn byte_len(&self) -> Option<u64> {
        self.byte_len
    }
}

struct QueuedSource {
    reader: Box<dyn AudioReader>,
    gain_db: Option<f32>,
}

struct BackendState {
    queue: VecDeque<QueuedSource>,
    /// True while the producer is probing or decoding a source (even
    /// before the first packet lands), so `len()` never reports 0
    /// mid-handoff and the engine tick does not advance early.
    active: bool,
    stream: Option<cpal::Stream>,
    stream_format: Option<OutputFormat>,
    position_rate: u32,
    playing: bool,
    generation: u64,
    shutdown: bool,
    /// macOS: (previous nominal rate, rate we set) for the open stream.
    #[cfg(target_os = "macos")]
    owned_rate: Option<(f64, f64)>,
}

struct Ring {
    buf: VecDeque<i32>,
    capacity: usize,
}

struct Shared {
    state: Mutex<BackendState>,
    state_cv: Condvar,
    ring: Mutex<Ring>,
    ring_cv: Condvar,
    volume_q: AtomicI32,
    frames_delivered: AtomicU64,
    error_slot: Arc<Mutex<Option<String>>>,
}

impl Shared {
    fn latch_error(&self, msg: String) {
        *self.error_slot.lock().unwrap() = Some(msg);
    }
}

/// Native rate-preserving backend. See module docs.
pub struct NativeBackend {
    shared: Arc<Shared>,
}

impl NativeBackend {
    /// Create a backend over the default output device. No stream is
    /// opened yet — the format is unknown until the first source is
    /// probed. Returns `None` when no output device is available.
    pub fn new(error_slot: Arc<Mutex<Option<String>>>) -> Option<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device()?;
        let shared = Arc::new(Shared {
            state: Mutex::new(BackendState {
                queue: VecDeque::new(),
                active: false,
                stream: None,
                stream_format: None,
                position_rate: 0,
                playing: false,
                generation: 0,
                shutdown: false,
                #[cfg(target_os = "macos")]
                owned_rate: None,
            }),
            state_cv: Condvar::new(),
            ring: Mutex::new(Ring {
                buf: VecDeque::new(),
                capacity: 44100 * 2 * 2, // ~2 s at 44.1 kHz stereo
            }),
            ring_cv: Condvar::new(),
            volume_q: AtomicI32::new(65536),
            frames_delivered: AtomicU64::new(0),
            error_slot,
        });
        let producer_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("impulse-native-decode".into())
            .spawn(move || producer_loop(producer_shared, device))
            .ok()?;
        Some(Self { shared })
    }
}

impl Drop for NativeBackend {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        state.shutdown = true;
        self.shared.state_cv.notify_all();
    }
}

impl AudioBackend for NativeBackend {
    fn append(&self, source: Box<dyn AudioReader>, gain_db: Option<f32>) -> bool {
        let mut state = self.shared.state.lock().unwrap();
        state.queue.push_back(QueuedSource {
            reader: source,
            gain_db,
        });
        self.shared.state_cv.notify_one();
        true
    }

    fn clear(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.generation += 1;
        state.queue.clear();
        state.active = false;
        if let Some(stream) = &state.stream {
            let _ = stream.pause();
        }
        drop(state);
        self.shared.ring.lock().unwrap().buf.clear();
        self.shared.frames_delivered.store(0, Ordering::Relaxed);
        self.shared.ring_cv.notify_all();
        self.shared.state_cv.notify_all();
    }

    fn is_empty(&self) -> bool {
        // Ring first, then state: `ensure_stream`'s drain loop holds the ring
        // lock while checking state, so the reverse order could deadlock.
        // Decoding finishing does not mean playback finished — the ring may
        // still hold seconds of audio, and reporting empty then makes the
        // engine advance (and cut the tail) ~2 s early on every track.
        let ring_empty = self.shared.ring.lock().unwrap().buf.is_empty();
        let state = self.shared.state.lock().unwrap();
        ring_empty && !state.active && state.queue.is_empty()
    }

    fn len(&self) -> usize {
        let ring_non_empty = !self.shared.ring.lock().unwrap().buf.is_empty();
        let state = self.shared.state.lock().unwrap();
        state.queue.len() + usize::from(state.active || ring_non_empty)
    }

    fn position(&self) -> Duration {
        let state = self.shared.state.lock().unwrap();
        if state.position_rate == 0 {
            return Duration::ZERO;
        }
        Duration::from_secs_f64(
            self.shared.frames_delivered.load(Ordering::Relaxed) as f64
                / state.position_rate as f64,
        )
    }

    fn play(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.playing = true;
        if let Some(stream) = &state.stream {
            let _ = stream.play();
        }
    }

    fn pause(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.playing = false;
        if let Some(stream) = &state.stream {
            let _ = stream.pause();
        }
    }

    fn stop(&self) {
        self.clear();
        let mut state = self.shared.state.lock().unwrap();
        state.playing = false;
    }

    fn set_volume(&self, v: f32) {
        self.shared
            .volume_q
            .store(volume_to_q16(v), Ordering::Relaxed);
    }
}

fn producer_loop(shared: Arc<Shared>, device: Device) {
    loop {
        // Wait for work.
        let (source, generation) = {
            let mut state = shared.state.lock().unwrap();
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(src) = state.queue.pop_front() {
                    state.active = true;
                    break (src, state.generation);
                }
                state = shared.state_cv.wait(state).unwrap();
            }
        };
        if generation != shared.state.lock().unwrap().generation {
            // Superseded by clear() while waiting; drop it.
            finish_active(&shared);
            continue;
        }
        decode_source(&shared, &device, source, generation);
        finish_active(&shared);
    }
}

fn finish_active(shared: &Arc<Shared>) {
    let mut state = shared.state.lock().unwrap();
    state.active = false;
    shared.state_cv.notify_all();
}

fn decode_source(shared: &Arc<Shared>, device: &Device, source: QueuedSource, generation: u64) {
    let gain_q = source.gain_db.map(db_to_q16).unwrap_or(65536);
    // Probe seekability: a seek to the end succeeds only for in-memory
    // readers; forward-only network readers error and stay put. Restore the
    // start position either way before handing the source to Symphonia.
    let mut reader = source.reader;
    let (seekable, byte_len) = match reader.seek(std::io::SeekFrom::End(0)) {
        Ok(len) => {
            let _ = reader.seek(std::io::SeekFrom::Start(0));
            (true, Some(len))
        }
        Err(_) => (false, None),
    };
    let mss = MediaSourceStream::new(
        Box::new(ReaderSource {
            inner: reader,
            seekable,
            byte_len,
        }),
        Default::default(),
    );
    let probed = match symphonia::default::get_probe().format(
        &Hint::new(),
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) {
        Ok(p) => p,
        Err(e) => {
            shared.latch_error(format!("decode probe failed: {e}"));
            return;
        }
    };
    let mut format = probed.format;
    let Some(track) = format.default_track() else {
        shared.latch_error("no default audio track in stream".into());
        return;
    };
    let mut decoder = match symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
    {
        Ok(d) => d,
        Err(e) => {
            shared.latch_error(format!("decoder creation failed: {e}"));
            return;
        }
    };
    let track_id = track.id;
    let mut ensured = false;
    let mut frames: Vec<i32> = Vec::with_capacity(8192);
    loop {
        if generation != shared.state.lock().unwrap().generation {
            return;
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(_) => break, // EOF (or fatal read error; feeder latches its own errors)
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                if !ensured {
                    if !ensure_stream(shared, device, &buf, generation) {
                        return;
                    }
                    ensured = true;
                }
                frames.clear();
                convert_packet(&buf, gain_q, &mut frames);
                if !push_frames(shared, &frames, generation) {
                    return;
                }
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }
}

/// Ensure a cpal stream exists for `buf`'s format, rebuilding on change.
/// Returns false when the build fails or the generation was superseded.
fn ensure_stream(
    shared: &Arc<Shared>,
    device: &Device,
    buf: &AudioBufferRef,
    generation: u64,
) -> bool {
    let spec = buf.spec();
    let wanted = OutputFormat {
        rate: spec.rate,
        channels: spec.channels.count(),
        format: target_format(variant_sample_format(buf)),
    };
    {
        let state = shared.state.lock().unwrap();
        if state
            .stream_format
            .is_some_and(|existing| stream_reusable(existing, wanted))
        {
            return true;
        }
    }
    // Drain the ring before rebuilding so the previous source's tail is
    // played out on the old stream instead of being dropped.
    {
        let mut ring = shared.ring.lock().unwrap();
        while !ring.buf.is_empty() {
            if generation != shared.state.lock().unwrap().generation {
                return false;
            }
            ring = shared.ring_cv.wait(ring).unwrap();
        }
    }
    let ranges = match device.supported_output_configs() {
        Ok(r) => r.collect::<Vec<_>>(),
        Err(e) => {
            shared.latch_error(format!("output config query failed: {e}"));
            return false;
        }
    };
    let mut config = find_config(&ranges, wanted.rate, wanted.channels, wanted.format);
    let mut effective = wanted;
    if config.is_none() {
        // No stream for the integer container (cpal's macOS backend reports
        // F32 only): retry with an F32 container at the same rate/channels.
        // Still rate-preserving — the ring is integer, `pull` converts.
        if let Some(fallback) = fallback_format(wanted.format) {
            if let Some(cfg) = find_config(&ranges, wanted.rate, wanted.channels, fallback) {
                effective = OutputFormat {
                    format: fallback,
                    ..wanted
                };
                config = Some(cfg);
            }
        }
    }
    let Some(config) = config else {
        shared.latch_error(format!(
            "output device does not support {} Hz / {} channels / {:?}",
            wanted.rate, wanted.channels, wanted.format
        ));
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        // Restore any rate we owned for the previous stream, then set the
        // new one before building. Best-effort: on failure the build
        // proceeds and CoreAudio may still honor the stream format.
        let mut state = shared.state.lock().unwrap();
        if let Some((prev, _)) = state.owned_rate.take() {
            macos_rate::restore_default_device_rate(prev);
        }
        drop(state);
        if let Ok(prev) = macos_rate::set_default_device_rate(wanted.rate) {
            shared.state.lock().unwrap().owned_rate = Some((prev, wanted.rate as f64));
        }
    }
    match build_stream(shared, device, &config, effective) {
        Ok(stream) => {
            // Two seconds of headroom at the stream's own rate/channels,
            // so high-rate sources are not starved by a 44.1 kHz-sized ring.
            shared.ring.lock().unwrap().capacity = effective.rate as usize * effective.channels * 2;
            let mut state = shared.state.lock().unwrap();
            state.stream = Some(stream);
            state.stream_format = Some(effective);
            state.position_rate = effective.rate;
            shared.frames_delivered.store(0, Ordering::Relaxed);
            if state.playing {
                if let Some(s) = &state.stream {
                    let _ = s.play();
                }
            }
            true
        }
        Err(e) => {
            shared.latch_error(format!("output stream open failed: {e}"));
            false
        }
    }
}

fn push_frames(shared: &Arc<Shared>, frames: &[i32], generation: u64) -> bool {
    let mut ring = shared.ring.lock().unwrap();
    while ring.buf.len() + frames.len() > ring.capacity {
        if generation != shared.state.lock().unwrap().generation {
            return false;
        }
        ring = shared.ring_cv.wait(ring).unwrap();
    }
    ring.buf.extend(frames.iter().copied());
    true
}

fn build_stream(
    shared: &Arc<Shared>,
    device: &Device,
    config: &SupportedStreamConfig,
    wanted: OutputFormat,
) -> Result<cpal::Stream, String> {
    let stream_config: StreamConfig = config.config();
    let source_channels = wanted.channels;
    let target_channels = stream_config.channels as usize;
    let error_slot = Arc::clone(&shared.error_slot);
    let err_cb = move |err: cpal::Error| {
        *error_slot.lock().unwrap() = Some(format!("audio output error: {err}"));
    };
    match wanted.format {
        SampleFormat::I16 => {
            let shared = Arc::clone(shared);
            device
                .build_output_stream::<i16, _, _>(
                    stream_config,
                    move |data, _| {
                        pull::<i16>(&shared, data, source_channels, target_channels, |v| {
                            (v >> 16) as i16
                        });
                    },
                    err_cb,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I32 => {
            let shared = Arc::clone(shared);
            device
                .build_output_stream::<i32, _, _>(
                    stream_config,
                    move |data, _| {
                        pull::<i32>(&shared, data, source_channels, target_channels, |v| v);
                    },
                    err_cb,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::F32 => {
            let shared = Arc::clone(shared);
            device
                .build_output_stream::<f32, _, _>(
                    stream_config,
                    move |data, _| {
                        pull::<f32>(&shared, data, source_channels, target_channels, |v| {
                            v as f32 * (1.0 / i32::MAX as f32)
                        });
                    },
                    err_cb,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        other => Err(format!("unsupported output sample format {other:?}")),
    }
}

/// Pull as many frames as possible from the ring into `data`, applying
/// global volume. Missing frames are left as silence (the slice is
/// pre-filled by cpal). Mono sources are duplicated into extra channels.
fn pull<T>(
    shared: &Arc<Shared>,
    data: &mut [T],
    source_channels: usize,
    target_channels: usize,
    convert: impl Fn(i32) -> T,
) {
    let volume_q = shared.volume_q.load(Ordering::Relaxed);
    let frames_wanted = data.len() / target_channels.max(1);
    let mut ring = shared.ring.lock().unwrap();
    let mut written_frames = 0usize;
    while written_frames < frames_wanted {
        // Pop one frame's worth of source samples; stop (leaving the rest of
        // the callback as pre-filled silence) when the ring runs dry.
        if ring.buf.len() < source_channels.max(1) {
            break;
        }
        let mut last = 0i32;
        for ch in 0..target_channels {
            let v = if ch < source_channels {
                last = ring.buf.pop_front().unwrap_or(0);
                last
            } else {
                last // duplicate last source channel
            };
            data[written_frames * target_channels + ch] = convert(apply_gain_i32(v, volume_q));
        }
        written_frames += 1;
    }
    shared
        .frames_delivered
        .fetch_add(written_frames as u64, Ordering::Relaxed);
    if written_frames > 0 {
        // Wake the producer whenever space frees up. Notifying only when the
        // ring empties makes the producer idle until the whole buffer drains,
        // then decode while the callback starves — audible as crackle.
        shared.ring_cv.notify_all();
    }
}

#[cfg(target_os = "macos")]
mod macos_rate {
    //! Set/restore the default output device's nominal sample rate.
    //!
    //! cpal 0.18.2 sets the AudioUnit stream format but not the device
    //! nominal rate; without this, CoreAudio resamples when the stream
    //! rate differs from the device rate. Best-effort: callers log and
    //! proceed on error.

    use std::ffi::c_void;

    type AudioObjectID = u32;
    type OSStatus = i32;

    #[repr(C)]
    struct AudioObjectPropertyAddress {
        m_selector: u32,
        m_scope: u32,
        m_element: u32,
        m_other: u32,
    }

    #[derive(Clone, Copy)]
    #[repr(C)]
    struct AudioValueRange {
        m_minimum: f64,
        m_maximum: f64,
    }

    const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 0;
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MASTER: u32 = 0;
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = 0x676c6f62; // 'glob'
    const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = 0x64537574; // 'dOut'
    const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 = 0x6e737220; // 'nsr '
    const K_AUDIO_DEVICE_PROPERTY_AVAILABLE_NOMINAL_SAMPLE_RATES: u32 = 0x6e727320; // 'nrs '

    extern "C" {
        fn AudioObjectGetPropertyData(
            in_object: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> OSStatus;
        fn AudioObjectSetPropertyData(
            in_object: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            in_data_size: u32,
            in_data: *const c_void,
        ) -> OSStatus;
        fn AudioObjectGetPropertyDataSize(
            in_object: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> OSStatus;
    }

    fn addr(selector: u32) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress {
            m_selector: selector,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MASTER,
            m_other: 0,
        }
    }

    fn default_output_device_id() -> Result<AudioObjectID, String> {
        let address = addr(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE);
        let mut id: AudioObjectID = 0;
        let mut size = std::mem::size_of::<AudioObjectID>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                &mut id as *mut AudioObjectID as *mut c_void,
            )
        };
        if status != 0 || id == 0 {
            return Err(format!(
                "default output device query failed (status {status})"
            ));
        }
        Ok(id)
    }

    fn get_nominal_rate(device: AudioObjectID) -> Result<f64, String> {
        let address = addr(K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE);
        let mut rate: f64 = 0.0;
        let mut size = std::mem::size_of::<f64>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                device,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                &mut rate as *mut f64 as *mut c_void,
            )
        };
        if status != 0 {
            return Err(format!("nominal rate query failed (status {status})"));
        }
        Ok(rate)
    }

    /// Set the default output device's nominal rate. Returns the previous
    /// rate so the caller can restore it later.
    pub fn set_default_device_rate(rate: u32) -> Result<f64, String> {
        let device = default_output_device_id()?;
        let current = get_nominal_rate(device)?;
        if (current - rate as f64).abs() < 0.5 {
            return Ok(current);
        }
        let address = addr(K_AUDIO_DEVICE_PROPERTY_AVAILABLE_NOMINAL_SAMPLE_RATES);
        let mut size: u32 = 0;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(device, &address, 0, std::ptr::null(), &mut size)
        };
        if status != 0 {
            return Err(format!("available rates query failed (status {status})"));
        }
        let count = (size / std::mem::size_of::<AudioValueRange>() as u32) as usize;
        let mut ranges = vec![
            AudioValueRange {
                m_minimum: 0.0,
                m_maximum: 0.0
            };
            count
        ];
        let status = unsafe {
            AudioObjectGetPropertyData(
                device,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                ranges.as_mut_ptr() as *mut c_void,
            )
        };
        if status != 0 {
            return Err(format!("available rates read failed (status {status})"));
        }
        let Some(range) = ranges.into_iter().find(|r| {
            (r.m_minimum - rate as f64).abs() < 0.5 && (r.m_maximum - rate as f64).abs() < 0.5
        }) else {
            return Err(format!("device does not support {rate} Hz"));
        };
        let address = addr(K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE);
        let status = unsafe {
            AudioObjectSetPropertyData(
                device,
                &address,
                0,
                std::ptr::null(),
                std::mem::size_of::<AudioValueRange>() as u32,
                &range as *const AudioValueRange as *const c_void,
            )
        };
        if status != 0 {
            return Err(format!("nominal rate set failed (status {status})"));
        }
        // Poll briefly for the device to report the new rate.
        for _ in 0..20 {
            if let Ok(r) = get_nominal_rate(device) {
                if (r - rate as f64).abs() < 0.5 {
                    return Ok(current);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(current)
    }

    pub fn restore_default_device_rate(prev: f64) {
        if let Ok(device) = default_output_device_id() {
            let _ = set_default_device_rate(prev as u32);
            let _ = device;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_q16_identity_and_extremes() {
        assert_eq!(db_to_q16(0.0), 65536);
        assert_eq!(apply_gain_i32(12345, 65536), 12345);
        assert_eq!(apply_gain_i32(-12345, 65536), -12345);
        assert_eq!(apply_gain_i32(1000, 0), 0);
        assert_eq!(apply_gain_i32(i32::MAX, 65536 * 2), i32::MAX); // saturates
        assert_eq!(apply_gain_i32(i32::MIN, 65536 * 2), i32::MIN);
        // -6 dB ≈ 0.5x
        assert!((db_to_q16(-6.0) as f32 / 65536.0 - 0.5011).abs() < 0.001);
    }

    #[test]
    fn volume_q16_bounds() {
        assert_eq!(volume_to_q16(1.0), 65536);
        assert_eq!(volume_to_q16(0.0), 0);
        assert_eq!(volume_to_q16(2.0), 65536);
        assert_eq!(volume_to_q16(-1.0), 0);
    }

    #[test]
    fn target_format_mapping() {
        use SymphoniaSampleFormat::*;
        assert_eq!(target_format(S16), SampleFormat::I16);
        assert_eq!(target_format(U8), SampleFormat::I16);
        assert_eq!(target_format(S24), SampleFormat::I32);
        assert_eq!(target_format(S32), SampleFormat::I32);
        assert_eq!(target_format(F32), SampleFormat::F32);
        assert_eq!(target_format(F64), SampleFormat::F32);
    }

    #[test]
    fn interleave_planes_reorders_to_frame_major() {
        let mut out = vec![10, 20, 30, 40, 1, 2, 3, 4]; // L0..L3, R0..R3
        interleave_planes(&mut out, 2, 4);
        assert_eq!(out, vec![10, 1, 20, 2, 30, 3, 40, 4]);
    }

    #[test]
    fn interleave_planes_mono_is_noop() {
        let mut out = vec![5, 6, 7];
        interleave_planes(&mut out, 1, 3);
        assert_eq!(out, vec![5, 6, 7]);
    }

    #[test]
    fn fallback_format_only_retries_non_f32() {
        // Integer sources get one F32 retry; an F32 source gets none (it
        // already searched F32, so a second attempt could only fail again).
        assert_eq!(fallback_format(SampleFormat::I16), Some(SampleFormat::F32));
        assert_eq!(fallback_format(SampleFormat::I32), Some(SampleFormat::F32));
        assert_eq!(fallback_format(SampleFormat::F32), None);
    }

    #[test]
    fn stream_reusable_reuses_same_format() {
        let f = OutputFormat {
            rate: 44100,
            channels: 2,
            format: SampleFormat::I16,
        };
        assert!(stream_reusable(f, f));
        assert!(!stream_reusable(f, OutputFormat { rate: 48000, ..f }));
        assert!(!stream_reusable(f, OutputFormat { channels: 1, ..f }));
    }

    #[test]
    fn stream_reusable_f32_stream_serves_any_integer_source() {
        // A fallback F32 stream at the source rate serves S16 and S24 alike,
        // so a bit-depth change does not rebuild (and gap) the stream.
        let f32_stream = OutputFormat {
            rate: 44100,
            channels: 2,
            format: SampleFormat::F32,
        };
        assert!(stream_reusable(
            f32_stream,
            OutputFormat {
                format: SampleFormat::I16,
                ..f32_stream
            }
        ));
        assert!(stream_reusable(
            f32_stream,
            OutputFormat {
                format: SampleFormat::I32,
                ..f32_stream
            }
        ));
        // ...but an integer stream does not serve an F32 source.
        assert!(!stream_reusable(
            OutputFormat {
                format: SampleFormat::I16,
                ..f32_stream
            },
            f32_stream
        ));
        // ...and rate/channel changes still rebuild.
        assert!(!stream_reusable(
            f32_stream,
            OutputFormat {
                rate: 96000,
                ..f32_stream
            }
        ));
    }

    #[test]
    fn convert_packet_s16_stereo_interleaves_full_scale() {
        use symphonia::core::audio::{AudioBuffer, SignalSpec};
        use symphonia::core::sample::SampleFormat as SF;
        let spec = SignalSpec::new(
            44100,
            symphonia::core::audio::Channels::FRONT_LEFT
                | symphonia::core::audio::Channels::FRONT_RIGHT,
        );
        let mut buf = AudioBuffer::<i16>::new(4, spec);
        symphonia::core::audio::Signal::render_silence(&mut buf, Some(4));
        {
            let mut planes_obj = buf.planes_mut();
            let planes = planes_obj.planes();
            planes[0].copy_from_slice(&[100, 200, 300, 400]);
            planes[1].copy_from_slice(&[-100, -200, -300, -400]);
        }
        let mut out = Vec::new();
        convert_packet(
            &AudioBufferRef::S16(std::borrow::Cow::Borrowed(&buf)),
            65536,
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                100 << 16,
                -100 << 16,
                200 << 16,
                -200 << 16,
                300 << 16,
                -300 << 16,
                400 << 16,
                -400 << 16
            ]
        );
        let _ = SF::S16;
    }

    #[test]
    fn convert_packet_s24_stereo_interleaves_full_scale() {
        use symphonia::core::audio::{AudioBuffer, SignalSpec};
        use symphonia::core::sample::i24;
        let spec = SignalSpec::new(
            48000,
            symphonia::core::audio::Channels::FRONT_LEFT
                | symphonia::core::audio::Channels::FRONT_RIGHT,
        );
        let mut buf = AudioBuffer::<i24>::new(3, spec);
        symphonia::core::audio::Signal::render_silence(&mut buf, Some(3));
        {
            let mut planes_obj = buf.planes_mut();
            let planes = planes_obj.planes();
            planes[0].copy_from_slice(&[i24(1000), i24(2000), i24(3000)]);
            planes[1].copy_from_slice(&[i24(-1000), i24(-2000), i24(-3000)]);
        }
        let mut out = Vec::new();
        convert_packet(
            &AudioBufferRef::S24(std::borrow::Cow::Borrowed(&buf)),
            65536,
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                1000 << 8,
                -1000 << 8,
                2000 << 8,
                -2000 << 8,
                3000 << 8,
                -3000 << 8
            ]
        );
    }
}
