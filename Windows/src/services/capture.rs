//! Live-stream audio capture: CPAL input → 44.1 kHz stereo f32 → AAC-LC (ADTS)
//! frames for the ingest WebSocket, plus a live level meter and local monitoring.
//!
//! P5 threading model (see docs/improvement-plan.md §P5):
//! * the CPAL **input callback** only converts interleaved f32 samples and
//!   pushes them into a lock-free SPSC ring — no locks, no allocation, no
//!   resampling and no encoding in the real-time path; the callback also
//!   publishes the instantaneous input level as one atomic f32;
//! * a dedicated **encoder thread** (one per session) drains the ring,
//!   resamples to 44.1 kHz with the shared anti-aliased resampler
//!   (`crate::util::resample`), encodes ADTS AAC with ferrite-aac and pushes
//!   frames straight into the bounded 512 ingest queue via
//!   [`crate::streams::IngestSink`] — the UI thread no longer ferries audio
//!   bytes (`CaptureEvent::Data` was removed); the same thread pumps the
//!   throttled ≤20 Hz [`CaptureEvent::Level`] and feeds the monitoring ring;
//! * **session exit**: the capture thread owns all sessions. Any new `Start`
//!   command or `Stop` drops the current `Session`, whose `Drop` sets the stop
//!   flag and *joins* the encoder thread (it wakes within its ≤10 ms poll), so
//!   a stale encoder can never outlive a session or double-serve the SPSC
//!   ring. The ingest gate (broadcasting/muted) and the socket hand-off live
//!   in `IngestSink`, so even a racing final frame is either queued or
//!   counted as a drop — never sent behind a dead socket.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ferrite_aac::aac_enc::config::{EncoderConfig, TransportType};
use ferrite_aac::aac_enc::encoder::{AdtsBuffer, Encoder};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::streams::IngestSink;
use crate::util::resample::Resampler;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioInputSource {
    pub id: String,
    pub name: String,
}

/// Enumerates capture devices. CPAL has no separate stable identifier, so the
/// device name doubles as the id (duplicates get a numeric suffix).
pub fn available_sources() -> Vec<AudioInputSource> {
    let host = cpal::default_host();
    let mut sources = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for device in devices {
            let Ok(name) = device.name() else { continue };
            let base = name.trim().to_string();
            if base.is_empty() {
                continue;
            }
            let mut id = base.clone();
            let mut counter = 2;
            while sources.iter().any(|s: &AudioInputSource| s.id == id) {
                id = format!("{base} #{counter}");
                counter += 1;
            }
            sources.push(AudioInputSource { id, name: base });
        }
    }
    sources.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    sources
}

#[derive(Debug)]
pub enum CaptureEvent {
    Started,
    Level(f32),
    Error(String),
    Stopped,
}

pub enum CaptureCommand {
    Start {
        source_id: Option<String>,
        monitor: bool,
    },
    Stop,
    SetMonitoring(bool),
}

pub struct CaptureHandle {
    tx: mpsc::UnboundedSender<CaptureCommand>,
    running: Arc<AtomicBool>,
}

impl CaptureHandle {
    pub fn spawn(events: mpsc::UnboundedSender<CaptureEvent>, ingest: Arc<IngestSink>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let running = Arc::new(AtomicBool::new(false));
        let thread_running = running.clone();
        std::thread::Builder::new()
            .name("soundlink-capture".into())
            .spawn(move || capture_thread(rx, events, ingest, thread_running))
            .expect("capture thread");
        Self { tx, running }
    }

    pub fn start(&self, source_id: Option<String>, monitor: bool) {
        let _ = self.tx.send(CaptureCommand::Start { source_id, monitor });
    }

    pub fn stop(&self) {
        let _ = self.tx.send(CaptureCommand::Stop);
    }

    pub fn set_monitoring(&self, enabled: bool) {
        let _ = self.tx.send(CaptureCommand::SetMonitoring(enabled));
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// SPSC PCM ring (real-time producer side)
// ---------------------------------------------------------------------------

/// Lock-free single-producer/single-consumer ring of interleaved f32 PCM.
/// Producer: the CPAL input callback. Consumer: the encoder thread. Capacity
/// is a fixed power of two chosen at session start, so the callback never
/// allocates; `head`/`tail` grow monotonically and index through the mask.
/// On overflow the callback drops the *new* samples (the encoder is
/// demonstrably not keeping up; replaying the tail would only add latency)
/// and counts the overrun.
struct PcmRing {
    buffer: UnsafeCell<Vec<f32>>,
    capacity: usize, // power of two
    mask: usize,
    head: AtomicUsize, // producer-private cursor, published on Release
    tail: AtomicUsize, // consumer-private cursor, published on Release
    overruns: AtomicUsize,
}

// The discipline that makes the `UnsafeCell` data race-free is the one-writer-
// per-slot SPSC contract documented above; these impls only tell the compiler.
unsafe impl Send for PcmRing {}
unsafe impl Sync for PcmRing {}

impl PcmRing {
    fn new(samples: usize) -> Arc<Self> {
        let capacity = samples.max(1).next_power_of_two();
        Arc::new(Self {
            buffer: UnsafeCell::new(vec![0.0f32; capacity]),
            capacity,
            mask: capacity - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            overruns: AtomicUsize::new(0),
        })
    }

    /// Producer side (CPAL callback). Returns the number of samples written;
    /// the surplus of a full ring is counted in `overruns`.
    fn push(&self, data: &[f32]) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let free = self.capacity - (head - tail);
        let count = data.len().min(free);
        if count == 0 {
            self.overruns.fetch_add(data.len(), Ordering::Relaxed);
            return 0;
        }
        if count < data.len() {
            // Keep the newest samples that still fit: dropping the head of
            // `data` biases the loss toward the oldest of this buffer.
            self.overruns
                .fetch_add(data.len() - count, Ordering::Relaxed);
        }
        let offset = data.len() - count;
        let data = &data[offset..];
        let buffer = unsafe { &mut *self.buffer.get() };
        let start = head & self.mask;
        let first = count.min(self.capacity - start);
        buffer[start..start + first].copy_from_slice(&data[..first]);
        if count > first {
            buffer[..count - first].copy_from_slice(&data[first..count]);
        }
        self.head.store(head + count, Ordering::Release);
        count
    }

    /// Consumer side (encoder thread): appends up to `max` samples to `out`.
    fn drain_into(&self, max: usize, out: &mut Vec<f32>) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let available = head - tail;
        let count = available.min(max);
        if count == 0 {
            return 0;
        }
        let buffer = unsafe { &*self.buffer.get() };
        let start = tail & self.mask;
        let first = count.min(self.capacity - start);
        out.extend_from_slice(&buffer[start..start + first]);
        if count > first {
            out.extend_from_slice(&buffer[..count - first]);
        }
        self.tail.store(tail + count, Ordering::Release);
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_ring_roundtrips_across_wrap() {
        // Capacity rounds to a power of two (here 16).
        let ring = PcmRing::new(10);
        let a: Vec<f32> = (0..12).map(|i| i as f32).collect();
        assert_eq!(ring.push(&a), 12);
        let mut out = Vec::new();
        assert_eq!(ring.drain_into(9, &mut out), 9);
        assert_eq!(out, (0..9).map(|i| i as f32).collect::<Vec<_>>());
        out.clear();
        // Force the producer across the wrap boundary.
        let b: Vec<f32> = (100..103).map(|i| i as f32).collect();
        assert_eq!(ring.push(&b), 3);
        out.clear();
        assert_eq!(ring.drain_into(16, &mut out), 6);
        assert_eq!(out, vec![9.0, 10.0, 11.0, 100.0, 101.0, 102.0]);
    }

    #[test]
    fn pcm_ring_overflow_drops_and_counts() {
        let ring = PcmRing::new(8); // capacity 8
        let flood: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let written = ring.push(&flood);
        assert_eq!(written, 8);
        assert_eq!(ring.overruns.load(Ordering::Relaxed), 12);
        let mut out = Vec::new();
        ring.drain_into(32, &mut out);
        // The newest samples survive (the ring was empty before the flood).
        assert_eq!(out, (12..20).map(|i| i as f32).collect::<Vec<_>>());
    }
}

// ---------------------------------------------------------------------------
// Session plumbing
// ---------------------------------------------------------------------------

struct Session {
    _stream: cpal::Stream,
    _monitor: Option<MonitorSession>,
    /// Mirrors the `monitoring` flag of the live session so `SetMonitoring`
    /// can toggle without rebuilding the stream (the encoder thread reads it
    /// per chunk, exactly as the old in-callback branch did).
    monitoring: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    encoder: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Session {
    /// P5: a session's encoder thread must not outlive the session. The
    /// capture thread drops `Session` on `Stop`, on a new `Start` (a source
    /// switch restarts the session) and on teardown; the loop observes the
    /// flag within its ≤10 ms wait and is joined here, so at most one encoder
    /// thread — and one SPSC consumer — ever exists per session.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.encoder.take() {
            let _ = handle.join();
        }
    }
}

struct MonitorSession {
    _stream: cpal::Stream,
}

/// Shared between the CPAL input callback (producer) and the encoder thread
/// (consumer + pumps). Only atomics and the SPSC ring cross the real-time
/// boundary — no mutexes in the callback.
struct CallbackShared {
    ring: Arc<PcmRing>,
    /// Instantaneous input level (RMS/peak mix) as f32 bits, overwritten by
    /// every callback; the encoder thread smooths and pumps it at ≤20 Hz.
    level_bits: Arc<AtomicU32>,
}

fn capture_thread(
    mut rx: mpsc::UnboundedReceiver<CaptureCommand>,
    events: mpsc::UnboundedSender<CaptureEvent>,
    ingest: Arc<IngestSink>,
    running: Arc<AtomicBool>,
) {
    let mut _session: Option<Session> = None;
    while let Some(command) = rx.blocking_recv() {
        match command {
            CaptureCommand::Start { source_id, monitor } => {
                // Dropping the old session joins its encoder thread first. A
                // fresh session means a fresh ring, a fresh FIR/resampler
                // state and fresh encoder — the "reset tail" behaviour a
                // source switch relied on (the ingest-side `{"type":"reset"}`
                // marker is still sent by `App::change_capture_source`).
                _session = None;
                running.store(false, Ordering::SeqCst);
                match start_session(source_id, monitor, &events, &ingest) {
                    Ok(session) => {
                        _session = Some(session);
                        running.store(true, Ordering::SeqCst);
                        let _ = events.send(CaptureEvent::Started);
                    }
                    Err(message) => {
                        let _ = events.send(CaptureEvent::Error(message));
                    }
                }
            }
            CaptureCommand::Stop => {
                _session = None;
                running.store(false, Ordering::SeqCst);
                let _ = events.send(CaptureEvent::Stopped);
            }
            CaptureCommand::SetMonitoring(enabled) => {
                if let Some(session) = _session.as_ref() {
                    session.monitoring.store(enabled, Ordering::SeqCst);
                }
            }
        }
    }
    // Receiver closed (process teardown): `Session::drop` joins the encoder.
    _session = None;
}

fn start_session(
    source_id: Option<String>,
    monitor: bool,
    events: &mpsc::UnboundedSender<CaptureEvent>,
    ingest: &Arc<IngestSink>,
) -> Result<Session, String> {
    let host = cpal::default_host();
    let mut devices: Vec<cpal::Device> = host
        .input_devices()
        .map_err(|e| format!("Не удалось перечислить аудиовходы: {e}"))?
        .collect();
    if devices.is_empty() {
        return Err("Не найден аудиовход. Подключите микрофон или виртуальное устройство".into());
    }
    let mut chosen = None;
    if let Some(id) = &source_id {
        for device in devices.drain(..) {
            if let Ok(name) = device.name() {
                if &name == id || format!("{name} #2") == *id || id.starts_with(&name) {
                    chosen = Some(device);
                    break;
                }
            }
        }
    }
    let device = match chosen {
        Some(device) => device,
        None => host.default_input_device().ok_or_else(|| {
            "Не найден аудиовход. Подключите микрофон или виртуальное устройство".to_string()
        })?,
    };
    let config = device
        .default_input_config()
        .map_err(|e| format!("Не удалось открыть аудиовход: {e}"))?;
    let sample_format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.into();
    let input_rate = stream_config.sample_rate.0.max(1);
    let input_channels = (stream_config.channels as usize).max(1);

    // The encoder is validated on this thread so a broken codec surfaces as a
    // session error (as before P5); the instance then moves into the encoder
    // thread, which owns it exclusively — no more `Mutex<Encoder>` in the
    // real-time callback.
    let encoder_config = EncoderConfig::new_cbr(44_100, 2, 1024, TransportType::Adts, 128_000)
        .map_err(|e| format!("Не удалось включить AAC-кодирование: {e:?}"))?;
    let encoder = Encoder::new(encoder_config)
        .map_err(|e| format!("Не удалось включить AAC-кодирование: {e:?}"))?;

    // Monitoring output shares a ring with the encoder thread's pump.
    let monitor_ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let monitor_rate = Arc::new(AtomicU32::new(44_100));
    let monitor_channels = Arc::new(AtomicU32::new(2));
    let monitoring = Arc::new(AtomicBool::new(monitor));
    let monitor = if monitor {
        build_monitor(
            monitor_ring.clone(),
            monitor_rate.clone(),
            monitor_channels.clone(),
        )
    } else {
        None
    };

    // ~2 s of interleaved input: enough headroom that a briefly descheduled
    // encoder thread never overruns the ring on a healthy machine.
    let ring = PcmRing::new(input_rate as usize * input_channels * 2);
    let level_bits = Arc::new(AtomicU32::new(0));
    let shared = Arc::new(CallbackShared {
        ring: ring.clone(),
        level_bits: level_bits.clone(),
    });

    let error_events = events.clone();
    let error_callback = move |error: cpal::StreamError| {
        let _ = error_events.send(CaptureEvent::Error(format!("Ошибка аудиовхода: {error}")));
    };

    let stream = match sample_format {
        cpal::SampleFormat::F32 => {
            build_input::<f32>(&device, &stream_config, shared, error_callback)
        }
        cpal::SampleFormat::I16 => {
            build_input::<i16>(&device, &stream_config, shared, error_callback)
        }
        cpal::SampleFormat::U16 => {
            build_input::<u16>(&device, &stream_config, shared, error_callback)
        }
        cpal::SampleFormat::I32 => {
            build_input::<i32>(&device, &stream_config, shared, error_callback)
        }
        other => Err(format!("Формат аудиовхода {other:?} не поддерживается")),
    }?;
    stream
        .play()
        .map_err(|e| format!("Захват звука не запустился: {e}"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let encoder_ring = ring;
    let encoder_level = level_bits;
    let encoder_events = events.clone();
    let encoder_ingest = ingest.clone();
    let encoder_monitoring = monitoring.clone();
    let encoder_monitor_ring = monitor_ring;
    let encoder_monitor_rate = monitor_rate;
    let encoder_monitor_channels = monitor_channels;
    let encoder_stop = stop.clone();
    let encoder_thread = std::thread::Builder::new()
        .name("soundlink-capture-encoder".into())
        .spawn(move || {
            encoder_loop(
                encoder_ring,
                encoder_level,
                encoder_events,
                encoder_ingest,
                encoder_monitoring,
                encoder_monitor_ring,
                encoder_monitor_rate,
                encoder_monitor_channels,
                encoder,
                input_rate,
                input_channels,
                encoder_stop,
            );
        })
        .map_err(|e| format!("Не удалось запустить поток кодирования: {e}"))?;

    Ok(Session {
        _stream: stream,
        _monitor: monitor,
        monitoring,
        stop,
        encoder: Some(encoder_thread),
    })
}

/// CPAL input callback: sample conversion → SPSC ring + one atomic level
/// write. Everything else moved to the encoder thread (P5).
fn build_input<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<CallbackShared>,
    error_callback: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = (config.channels as usize).max(1);
    // Pre-sized scratch: typical callback periods are a few ms; grown
    // defensively so the callback does not allocate in practice.
    let mut scratch = Vec::with_capacity(4096 * channels);
    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                if data.is_empty() {
                    return;
                }
                scratch.clear();
                let mut sum_sq = 0.0f32;
                let mut peak = 0.0f32;
                let mut frames = 0usize;
                for (index, sample) in data.iter().enumerate() {
                    let value: f32 = <f32 as cpal::FromSample<T>>::from_sample_(*sample);
                    if index % channels == 0 {
                        let abs = value.abs();
                        sum_sq += abs * abs;
                        peak = peak.max(abs);
                        frames += 1;
                    }
                    scratch.push(value);
                }
                // Instant level (RMS/peak mix), same shaping as before P5;
                // smoothing and throttled pumping happen on the encoder
                // thread. A single relaxed atomic store — no lock, no clock,
                // no allocation.
                let rms = if frames > 0 {
                    (sum_sq / frames as f32).sqrt()
                } else {
                    0.0
                };
                let instant = (rms * 4.5).max(peak * 0.9).clamp(0.0, 1.0);
                shared
                    .level_bits
                    .store(instant.to_bits(), Ordering::Relaxed);
                // SPSC hand-off only. Overflow of a 2 s ring would mean the
                // encoder thread is wedged; `PcmRing::push` counts it and the
                // encoder logs — the callback itself stays silent.
                shared.ring.push(&scratch);
            },
            error_callback,
            None,
        )
        .map_err(|e| format!("Захват звука не запустился: {e}"))
}

/// Encoder thread body — the consumer half of the pipeline. Owns: the
/// resampler (with its anti-alias FIR state), the AAC encoder and ADTS
/// buffer, the level smoother and the monitor feed. Exit contract: the loop
/// ends as soon as `stop` is observed (checked every ≤10 ms, see
/// [`Session::drop`]), so a stale encoder can never outlive its session; the
/// sink's broadcasting/muted gate mirrors the old UI ferry conditions, and a
/// detached (dead-socket) sink silently counts frames as dropped instead of
/// sending.
#[allow(clippy::too_many_arguments)]
fn encoder_loop(
    ring: Arc<PcmRing>,
    level_bits: Arc<AtomicU32>,
    events: mpsc::UnboundedSender<CaptureEvent>,
    ingest: Arc<IngestSink>,
    monitoring: Arc<AtomicBool>,
    monitor_ring: Arc<Mutex<VecDeque<f32>>>,
    monitor_rate: Arc<AtomicU32>,
    monitor_channels: Arc<AtomicU32>,
    mut encoder: Encoder,
    input_rate: u32,
    input_channels: usize,
    stop: Arc<AtomicBool>,
) {
    let mut resampler = Resampler::new(2);
    let mut monitor_resampler = Resampler::new(2);
    let mut last_monitor_format = (0u32, 0usize);
    let mut adts = AdtsBuffer::new();
    let mut pcm = Vec::with_capacity(65536);
    let mut carry: Vec<f32> = Vec::new();
    let mut resampled = Vec::with_capacity(65536);
    let mut monitor_out = Vec::with_capacity(65536);
    let mut smoothed_level = 0.0f32;
    let mut last_level_pump = Instant::now();
    let mut last_overruns = 0usize;
    // The old in-callback decay (×0.78 per ~10 ms callback) restated for the
    // 50 ms pump period: 0.78^5 ≈ 0.29. 20 Hz = the §P5 throttle ceiling.
    const LEVEL_PUMP_INTERVAL: Duration = Duration::from_millis(50);
    const LEVEL_DECAY: f32 = 0.29;

    while !stop.load(Ordering::Relaxed) {
        let drained = ring.drain_into(pcm.capacity(), &mut pcm);
        if drained == 0 {
            // Idle: poll at 10 ms. Worst-case pipeline latency stays far
            // below one 23.2 ms AAC frame, so the uplink pacing is unchanged.
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let overruns = ring.overruns.load(Ordering::Relaxed);
        if overruns != last_overruns {
            last_overruns = overruns;
            log::warn!("capture ring overruns: {overruns} samples dropped");
        }

        // Re-assemble whole frames across wakeups: `carry` holds at most
        // `input_channels - 1` samples of a split frame.
        carry.extend_from_slice(&pcm);
        let usable = (carry.len() / input_channels) * input_channels;
        resampler.process(
            &carry[..usable],
            input_channels,
            input_rate,
            44_100,
            &mut resampled,
        );
        carry.drain(..usable);
        pcm.clear();

        if resampled.is_empty() {
            continue;
        }

        if monitoring.load(Ordering::Relaxed) {
            let rate = monitor_rate.load(Ordering::SeqCst).max(1);
            let out_channels = monitor_channels.load(Ordering::SeqCst).max(1) as usize;
            if last_monitor_format != (rate, out_channels) {
                monitor_resampler = Resampler::new(out_channels);
                last_monitor_format = (rate, out_channels);
            }
            monitor_out.clear();
            monitor_resampler.process(&resampled, 2, 44_100, rate, &mut monitor_out);
            let mut queue = monitor_ring.lock();
            let max = rate as usize * out_channels * 2;
            if queue.len() + monitor_out.len() <= max {
                queue.extend(monitor_out.iter().copied());
            }
        }

        // Level pump (≤20 Hz).
        let now = Instant::now();
        if now.duration_since(last_level_pump) >= LEVEL_PUMP_INTERVAL {
            last_level_pump = now;
            let instant = f32::from_bits(level_bits.load(Ordering::Relaxed));
            smoothed_level = instant.max(smoothed_level * LEVEL_DECAY);
            let _ = events.send(CaptureEvent::Level(smoothed_level));
        }

        // ADTS encode → bounded ingest queue. `is_ok()` gate and the clear
        // keep the exact old semantics: on a codec error the buffered bytes
        // stay for the next attempt instead of being half-written.
        if encoder.push_f32_into_buffer(&resampled, &mut adts).is_ok() {
            let bytes = adts.bytes();
            if !bytes.is_empty() {
                ingest.push_frame(bytes);
            }
            adts.clear();
        }
        resampled.clear();
    }
}

fn build_monitor(
    ring: Arc<Mutex<VecDeque<f32>>>,
    rate_slot: Arc<AtomicU32>,
    channels_slot: Arc<AtomicU32>,
) -> Option<MonitorSession> {
    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let config = device.default_output_config().ok()?;
    let format = config.sample_format();
    let rate = config.sample_rate().0;
    let channels = config.channels();
    rate_slot.store(rate, Ordering::SeqCst);
    channels_slot.store(channels as u32, Ordering::SeqCst);
    let stream_config: cpal::StreamConfig = config.into();
    let stream = match format {
        cpal::SampleFormat::F32 => build_monitor_stream::<f32>(&device, &stream_config, ring),
        cpal::SampleFormat::I16 => build_monitor_stream::<i16>(&device, &stream_config, ring),
        cpal::SampleFormat::U16 => build_monitor_stream::<u16>(&device, &stream_config, ring),
        cpal::SampleFormat::I32 => build_monitor_stream::<i32>(&device, &stream_config, ring),
        _ => None,
    }?;
    stream.play().ok()?;
    Some(MonitorSession { _stream: stream })
}

fn build_monitor_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    ring: Arc<Mutex<VecDeque<f32>>>,
) -> Option<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                let mut buffer = ring.lock();
                for frame in data.chunks_mut(channels) {
                    for sample in frame.iter_mut() {
                        let value = buffer.pop_front().unwrap_or(0.0) * 0.9;
                        *sample = T::from_sample(value);
                    }
                }
            },
            |_error| {},
            None,
        )
        .ok()
}
