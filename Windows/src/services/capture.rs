//! Live-stream audio capture: CPAL input → 44.1 kHz stereo f32 → AAC-LC (ADTS)
//! frames for the ingest WebSocket, plus a live level meter and local monitoring.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ferrite_aac::aac_enc::config::{EncoderConfig, TransportType};
use ferrite_aac::aac_enc::encoder::{AdtsBuffer, Encoder};
use parking_lot::Mutex;
use tokio::sync::mpsc;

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
    Data(Vec<u8>),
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
    pub fn spawn(events: mpsc::UnboundedSender<CaptureEvent>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let running = Arc::new(AtomicBool::new(false));
        let monitoring = Arc::new(AtomicBool::new(false));
        let thread_running = running.clone();
        std::thread::Builder::new()
            .name("soundlink-capture".into())
            .spawn(move || capture_thread(rx, events, thread_running, monitoring))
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

struct Session {
    _stream: cpal::Stream,
    _monitor: Option<MonitorSession>,
}

struct MonitorSession {
    _stream: cpal::Stream,
}

struct SharedCapture {
    events: mpsc::UnboundedSender<CaptureEvent>,
    encoder: Mutex<Encoder>,
    adts: Mutex<AdtsBuffer>,
    resampler: Mutex<CaptureResampler>,
    level: Mutex<LevelState>,
    monitor_ring: Arc<Mutex<VecDeque<f32>>>,
    monitoring: Arc<AtomicBool>,
    monitor_rate: Arc<AtomicU32>,
    monitor_channels: Arc<AtomicU32>,
    monitor_resampler: Mutex<CaptureResampler>,
}

struct LevelState {
    smoothed: f32,
    last_sent: Instant,
}

fn capture_thread(
    mut rx: mpsc::UnboundedReceiver<CaptureCommand>,
    events: mpsc::UnboundedSender<CaptureEvent>,
    running: Arc<AtomicBool>,
    monitoring: Arc<AtomicBool>,
) {
    let mut _session: Option<Session> = None;
    while let Some(command) = rx.blocking_recv() {
        match command {
            CaptureCommand::Start { source_id, monitor } => {
                _session = None;
                running.store(false, Ordering::SeqCst);
                monitoring.store(monitor, Ordering::SeqCst);
                match start_session(&source_id, &events, &monitoring) {
                    Ok(started) => {
                        _session = Some(started);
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
                monitoring.store(enabled, Ordering::SeqCst);
            }
        }
    }
}

fn start_session(
    source_id: &Option<String>,
    events: &mpsc::UnboundedSender<CaptureEvent>,
    monitoring: &Arc<AtomicBool>,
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
    if let Some(id) = source_id {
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
    let input_rate = stream_config.sample_rate.0;
    let input_channels = stream_config.channels as usize;

    let encoder_config = EncoderConfig::new_cbr(44_100, 2, 1024, TransportType::Adts, 128_000)
        .map_err(|e| format!("Не удалось включить AAC-кодирование: {e:?}"))?;
    let encoder = Encoder::new(encoder_config)
        .map_err(|e| format!("Не удалось включить AAC-кодирование: {e:?}"))?;

    // Monitoring output shares a 44.1 kHz stereo ring with the capture callback.
    let monitor_ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let monitor_rate = Arc::new(AtomicU32::new(44_100));
    let monitor_channels = Arc::new(AtomicU32::new(2));
    let monitor = if monitoring.load(Ordering::SeqCst) {
        build_monitor(
            monitor_ring.clone(),
            monitor_rate.clone(),
            monitor_channels.clone(),
        )
    } else {
        None
    };

    let shared = Arc::new(SharedCapture {
        events: events.clone(),
        encoder: Mutex::new(encoder),
        adts: Mutex::new(AdtsBuffer::new()),
        resampler: Mutex::new(CaptureResampler::new(input_rate, input_channels, 44_100, 2)),
        level: Mutex::new(LevelState {
            smoothed: 0.0,
            last_sent: Instant::now(),
        }),
        monitor_ring: monitor_ring.clone(),
        monitoring: monitoring.clone(),
        monitor_rate: monitor_rate.clone(),
        monitor_channels: monitor_channels.clone(),
        monitor_resampler: Mutex::new(CaptureResampler::new(
            44_100,
            2,
            monitor_rate.load(Ordering::SeqCst).max(1),
            monitor_channels.load(Ordering::SeqCst).max(1) as usize,
        )),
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

    Ok(Session {
        _stream: stream,
        _monitor: monitor,
    })
}

fn build_input<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<SharedCapture>,
    error_callback: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels as usize;
    device
        .build_input_stream(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                if data.is_empty() {
                    return;
                }
                let mut mono_or_stereo: Vec<f32> = Vec::with_capacity(data.len());
                for sample in data {
                    let value: f32 = <f32 as cpal::FromSample<T>>::from_sample_(*sample);
                    mono_or_stereo.push(value);
                }
                let mut resampled = Vec::with_capacity(2048);
                let mut resampler = shared.resampler.lock();
                resampler.process(&mono_or_stereo, channels, &mut resampled);

                // Level (RMS/peak mix, smoothed).
                {
                    let mut level = shared.level.lock();
                    let mut sum = 0.0f32;
                    let mut peak = 0.0f32;
                    for value in mono_or_stereo.iter().step_by((channels).max(1)) {
                        let abs = value.abs();
                        sum += abs * abs;
                        peak = peak.max(abs);
                    }
                    let sampled = mono_or_stereo.len() / channels.max(1);
                    let rms = if sampled > 0 {
                        (sum / sampled as f32).sqrt()
                    } else {
                        0.0
                    };
                    let instant = (rms * 4.5).max(peak * 0.9).clamp(0.0, 1.0);
                    level.smoothed = instant.max(level.smoothed * 0.78);
                    if level.last_sent.elapsed() > Duration::from_millis(90) {
                        level.last_sent = Instant::now();
                        let _ = shared.events.send(CaptureEvent::Level(level.smoothed));
                    }
                }

                if shared.monitoring.load(Ordering::SeqCst) {
                    let rate = shared.monitor_rate.load(Ordering::SeqCst).max(1);
                    let out_channels =
                        shared.monitor_channels.load(Ordering::SeqCst).max(1) as usize;
                    let mut monitor_samples = Vec::new();
                    {
                        let mut monitor_resampler = shared.monitor_resampler.lock();
                        monitor_resampler.process(&resampled, 2, &mut monitor_samples);
                    }
                    let mut ring = shared.monitor_ring.lock();
                    let max = rate as usize * out_channels * 2;
                    if ring.len() + monitor_samples.len() <= max {
                        ring.extend(monitor_samples);
                    }
                }

                let mut frames = Vec::new();
                {
                    let mut encoder = shared.encoder.lock();
                    let mut adts = shared.adts.lock();
                    if encoder.push_f32_into_buffer(&resampled, &mut adts).is_ok() {
                        let bytes = adts.bytes();
                        if !bytes.is_empty() {
                            frames.extend_from_slice(bytes);
                        }
                        adts.clear();
                    }
                }
                if !frames.is_empty() {
                    let _ = shared.events.send(CaptureEvent::Data(frames));
                }
            },
            error_callback,
            None,
        )
        .map_err(|e| format!("Захват звука не запустился: {e}"))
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

/// Resamples interleaved f32 to 44.1 kHz stereo with linear interpolation.
struct CaptureResampler {
    in_rate: u32,
    in_channels: usize,
    out_rate: u32,
    out_channels: usize,
    prev: Vec<f32>,
    frac: f64,
}

impl CaptureResampler {
    fn new(in_rate: u32, in_channels: usize, out_rate: u32, out_channels: usize) -> Self {
        Self {
            in_rate: in_rate.max(1),
            in_channels: in_channels.max(1),
            out_rate: out_rate.max(1),
            out_channels: out_channels.max(1),
            prev: vec![0.0; out_channels.max(1)],
            frac: 0.0,
        }
    }

    fn map(&self, frame: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; self.out_channels];
        if self.out_channels == 1 {
            let sum: f32 = frame.iter().take(self.in_channels).sum();
            out[0] = sum / self.in_channels as f32;
        } else if self.in_channels == 1 {
            out[0] = frame[0];
            if self.out_channels > 1 {
                out[1] = frame[0];
            }
        } else {
            for (index, target) in out.iter_mut().enumerate() {
                *target = frame[index.min(self.in_channels - 1)];
            }
        }
        out
    }

    fn process(&mut self, samples: &[f32], channels_in: usize, out: &mut Vec<f32>) {
        if channels_in == 0 || samples.is_empty() {
            return;
        }
        let frames = samples.len() / channels_in;
        if frames == 0 {
            return;
        }
        if self.in_rate == self.out_rate && channels_in == self.out_channels {
            out.extend_from_slice(samples);
            return;
        }
        let step = self.in_rate as f64 / self.out_rate as f64;
        if step >= 1.0 {
            for index in 0..frames {
                let frame = &samples[index * channels_in..(index + 1) * channels_in];
                let current = self.map(frame);
                self.frac += 1.0;
                if self.frac >= step {
                    self.frac -= step;
                    let t = (self.frac / step) as f32;
                    for ch in 0..self.out_channels {
                        out.push(self.prev[ch] * (1.0 - t) + current[ch] * t);
                    }
                }
                self.prev = current;
            }
        } else {
            for index in 0..frames {
                let frame = &samples[index * channels_in..(index + 1) * channels_in];
                let current = self.map(frame);
                while self.frac < 1.0 {
                    let t = self.frac as f32;
                    for ch in 0..self.out_channels {
                        out.push(self.prev[ch] * (1.0 - t) + current[ch] * t);
                    }
                    self.frac += step;
                }
                self.frac -= 1.0;
                self.prev = current;
            }
        }
    }
}
