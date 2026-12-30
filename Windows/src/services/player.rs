//! Audio playback engine: CPAL output plus a Symphonia decoder running on a
//! worker thread. Supports seekable HTTP streams (Range), local files and
//! non-seekable live ADTS AAC relays, with volume/mute, pause, seek, repeat
//! (handled by the app) and classified playback failures for auto-skip/retry.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;
use symphonia_codec_aac::AdtsReader;
use tokio::sync::mpsc;
use url::Url;
use uuid::Uuid;

use super::extractor::playback_headers;
use super::http_reader::{app_error_from_io, HttpRangeReader, LiveHttpReader};
use super::{AppError, AppResult};
// P5: shared anti-aliased resampler (formerly a local copy in this file).
use crate::util::resample::Resampler;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackKind {
    Vod,
    Live,
}

#[derive(Clone, Debug)]
pub struct PlayerFailure {
    pub generation: u64,
    pub track_id: Uuid,
    pub message: String,
    pub http_status: Option<u16>,
    pub retryable: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PlayerSnapshot {
    pub generation: u64,
    pub position: f64,
    pub duration: f64,
    pub loading: bool,
    pub playing: bool,
    pub live: bool,
    pub finished: bool,
    pub failure: Option<PlayerFailure>,
    /// One-shot audio-output error: read it with `PlayerHandle::take_output_error`
    /// so a toast is shown once instead of every frame.
    pub output_error: Option<String>,
    /// Pending seek target observed by the decoder worker.
    pub seek_request: Option<f64>,
}

pub enum PlayerCommand {
    Load {
        generation: u64,
        track_id: Uuid,
        source: String,
        kind: PlaybackKind,
        start_at: f64,
        duration_hint: Option<f64>,
        auto_play: bool,
    },
    Play,
    Pause,
    Stop,
    Seek(f64),
    /// Signed rate-trim fraction for room resync, clamped by the consumer.
    SyncTrim(f32),
}

struct Shared {
    running: AtomicBool,
    stop: AtomicBool,
    /// Mirrors `PlayerSnapshot::playing` for the audio callback (no locking).
    playing: AtomicBool,
    /// A pause issued after Load but before the item became ready must win over
    /// the initial auto-play flag.
    pause_requested: AtomicBool,
    /// False while there is no usable audio output (build failed or the CPAL
    /// stream died): decoding must not buffer samples into a dead ring.
    has_output: AtomicBool,
    volume: AtomicU32,
    /// Room resync trim as a signed fraction of output frames: `> 0` drops
    /// consumed frames (local audio lags the server), `< 0` re-emits the last
    /// frame (local leads). Gapless by design — corrective seeks re-open the
    /// HTTP stream and re-buffer, which pushed the audible playhead *further*
    /// behind and made sub-second corrections jitter forever.
    sync_trim: AtomicU32,
    generation: AtomicU64,
    position: Mutex<PlayerSnapshot>,
    /// P5: event-driven wake for the decode worker's buffer waits (replaces
    /// the 8 ms busy-poll). The CPAL output callback signals after it drains
    /// ring space, and `player_thread` signals on Stop/Load so a superseded
    /// worker leaves its wait immediately instead of at the next poll tick.
    /// `wake_ready` is the predicate (no lost wakeups); the condvar pair is
    /// from parking_lot, already a project dependency.
    wake_ready: Mutex<bool>,
    wake_cv: parking_lot::Condvar,
}

impl Shared {
    /// Non-blocking signal to any worker waiting on ring space or generation.
    fn wake(&self) {
        *self.wake_ready.lock() = true;
        self.wake_cv.notify_all();
    }

    /// Waits up to `timeout` for a `wake()`, consuming the pending signal.
    fn wait_for_wake(&self, timeout: Duration) {
        let mut ready = self.wake_ready.lock();
        while !*ready {
            let outcome = self.wake_cv.wait_for(&mut ready, timeout);
            if outcome.timed_out() && !*ready {
                // Safety-net timeout only; the caller re-checks its own
                // predicate (ring occupancy / generation) on return.
                break;
            }
        }
        *ready = false;
    }
}

fn set_playing(shared: &Shared, value: bool) {
    shared.playing.store(value, Ordering::SeqCst);
    shared.position.lock().playing = value;
}

/// True when a newer Load replaced this worker or playback was stopped.
fn superseded(shared: &Shared, generation: u64) -> bool {
    shared.stop.load(Ordering::SeqCst) || shared.generation.load(Ordering::SeqCst) != generation
}

/// Publishes a one-shot output error; `PlayerHandle::take_output_error` clears it.
fn set_output_error(shared: &Shared, message: String) {
    shared.position.lock().output_error = Some(message);
}

pub struct PlayerHandle {
    tx: mpsc::UnboundedSender<PlayerCommand>,
    shared: Arc<Shared>,
}

impl PlayerHandle {
    pub fn spawn(initial_volume: f32) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            running: AtomicBool::new(false),
            stop: AtomicBool::new(true),
            playing: AtomicBool::new(false),
            pause_requested: AtomicBool::new(false),
            has_output: AtomicBool::new(false),
            volume: AtomicU32::new(initial_volume.clamp(0.0, 1.0).to_bits()),
            sync_trim: AtomicU32::new(0.0f32.to_bits()),
            generation: AtomicU64::new(0),
            position: Mutex::new(PlayerSnapshot::default()),
            wake_ready: Mutex::new(false),
            wake_cv: parking_lot::Condvar::new(),
        });
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("soundlink-player".into())
            .spawn(move || player_thread(rx, thread_shared))
            .expect("player thread");
        Self { tx, shared }
    }

    pub fn send(&self, command: PlayerCommand) {
        let _ = self.tx.send(command);
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        self.shared.position.lock().clone()
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn take_failure(&self) -> Option<PlayerFailure> {
        let mut snapshot = self.shared.position.lock();
        snapshot.failure.take()
    }

    /// Takes the pending output error and clears it, so the UI-layer shows one
    /// toast per failure instead of one per frame.
    pub fn take_output_error(&self) -> Option<String> {
        let mut snapshot = self.shared.position.lock();
        snapshot.output_error.take()
    }

    pub fn take_finished(&self) -> Option<u64> {
        let mut snapshot = self.shared.position.lock();
        if snapshot.finished {
            snapshot.finished = false;
            Some(snapshot.generation)
        } else {
            None
        }
    }
}

struct OutputDevice {
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
}

fn player_thread(mut rx: mpsc::UnboundedReceiver<PlayerCommand>, shared: Arc<Shared>) {
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let mut output = match build_output(&shared, ring.clone()) {
        Ok(output) => {
            shared.has_output.store(true, Ordering::SeqCst);
            Some(output)
        }
        Err(error) => {
            set_output_error(&shared, error);
            None
        }
    };
    let mut sample_rate = output.as_ref().map(|o| o.sample_rate).unwrap_or(44_100);
    let mut channels = output.as_ref().map(|o| o.channels).unwrap_or(2);

    while let Some(command) = rx.blocking_recv() {
        match command {
            PlayerCommand::Load {
                generation,
                track_id,
                source,
                kind,
                start_at,
                duration_hint,
                auto_play,
            } => {
                // The device may have appeared (or recovered) after an earlier
                // failure, so retry opening the output before decoding anything.
                if !shared.has_output.load(Ordering::SeqCst) {
                    // Release the dead stream before opening a new one.
                    drop(output.take());
                    match build_output(&shared, ring.clone()) {
                        Ok(device) => {
                            shared.has_output.store(true, Ordering::SeqCst);
                            sample_rate = device.sample_rate;
                            channels = device.channels;
                            output = Some(device);
                        }
                        Err(error) => {
                            // Reported as a retryable playback failure by the
                            // decode worker; `output_error` is not carried over.
                            log::warn!("audio output unavailable: {error}");
                        }
                    }
                }
                shared.generation.store(generation, Ordering::SeqCst);
                shared.running.store(true, Ordering::SeqCst);
                shared.stop.store(false, Ordering::SeqCst);
                shared.playing.store(false, Ordering::SeqCst);
                shared.pause_requested.store(false, Ordering::SeqCst);
                // A fresh item owns its position; any leftover room trim from the
                // previous one must not bias the new stream.
                shared.sync_trim.store(0.0f32.to_bits(), Ordering::Relaxed);
                // P5: wake superseded workers immediately (they return at the
                // next `superseded` check without waiting out a poll tick).
                shared.wake();
                ring.lock().clear();
                {
                    let mut snapshot = shared.position.lock();
                    // `output_error` is deliberately not copied: the UI takes it
                    // once, and re-publishing it every Load spammed the toast.
                    *snapshot = PlayerSnapshot {
                        generation,
                        position: start_at.max(0.0),
                        duration: duration_hint.unwrap_or(0.0),
                        loading: true,
                        playing: false,
                        live: kind == PlaybackKind::Live,
                        finished: false,
                        failure: None,
                        output_error: None,
                        seek_request: None,
                    };
                }
                let shared_clone = shared.clone();
                let ring_clone = ring.clone();
                std::thread::Builder::new()
                    .name(format!("soundlink-decode-{generation}"))
                    .spawn(move || {
                        decode_worker(
                            shared_clone,
                            ring_clone,
                            generation,
                            track_id,
                            source,
                            kind,
                            start_at,
                            duration_hint,
                            auto_play,
                            sample_rate,
                            channels,
                        );
                    })
                    .ok();
            }
            PlayerCommand::Play => {
                if !shared.stop.load(Ordering::SeqCst) {
                    shared.pause_requested.store(false, Ordering::SeqCst);
                    set_playing(&shared, true);
                }
            }
            PlayerCommand::SyncTrim(fraction) => {
                shared
                    .sync_trim
                    .store(fraction.clamp(-0.15, 0.15).to_bits(), Ordering::Relaxed);
            }
            PlayerCommand::Pause => {
                shared.pause_requested.store(true, Ordering::SeqCst);
                set_playing(&shared, false);
            }
            PlayerCommand::Stop => {
                shared.stop.store(true, Ordering::SeqCst);
                shared.running.store(false, Ordering::SeqCst);
                shared.playing.store(false, Ordering::SeqCst);
                shared.pause_requested.store(false, Ordering::SeqCst);
                shared.sync_trim.store(0.0f32.to_bits(), Ordering::Relaxed);
                ring.lock().clear();
                // P5: release any worker parked on a full ring; it observes
                // `stop` and exits immediately instead of at the next poll.
                shared.wake();
                let mut snapshot = shared.position.lock();
                *snapshot = PlayerSnapshot::default();
            }
            PlayerCommand::Seek(seconds) => {
                // The decoder worker observes the target through the snapshot.
                let mut snapshot = shared.position.lock();
                if snapshot.live || snapshot.loading {
                    continue;
                }
                snapshot.position = seconds.max(0.0);
                snapshot.seek_request = Some(seconds.max(0.0));
                drop(snapshot);
                ring.lock().clear();
            }
        }
    }

    // Command channel closed: stop the output stream with the thread.
    drop(output.take());
}

fn build_output(
    shared: &Arc<Shared>,
    ring: Arc<Mutex<VecDeque<f32>>>,
) -> Result<OutputDevice, String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| {
        "Не найден аудиовыход. Подключите устройство воспроизведения.".to_string()
    })?;
    let config = device
        .default_output_config()
        .map_err(|e| format!("Не удалось получить настройки аудиовыхода: {e}"))?;
    let sample_rate = config.sample_rate().0;
    let channels = config.channels();
    let format = config.sample_format();
    let config: cpal::StreamConfig = config.into();
    let shared_clone = shared.clone();
    let ring_clone = ring.clone();
    let err_shared = shared.clone();
    let error_callback = move |error: cpal::StreamError| {
        // A dead stream must not keep buffering: mark the output unusable so the
        // next Load re-opens the device, and report the error once.
        err_shared.has_output.store(false, Ordering::SeqCst);
        set_output_error(&err_shared, format!("Ошибка аудиовыхода: {error}"));
    };
    let stream = match format {
        cpal::SampleFormat::F32 => {
            build_typed::<f32>(&device, &config, shared_clone, ring_clone, error_callback)
        }
        cpal::SampleFormat::I16 => {
            build_typed::<i16>(&device, &config, shared_clone, ring_clone, error_callback)
        }
        cpal::SampleFormat::U16 => {
            build_typed::<u16>(&device, &config, shared_clone, ring_clone, error_callback)
        }
        cpal::SampleFormat::I32 => {
            build_typed::<i32>(&device, &config, shared_clone, ring_clone, error_callback)
        }
        other => Err(format!("Формат аудиовыхода {other:?} не поддерживается")),
    }?;
    stream
        .play()
        .map_err(|e| format!("Не удалось запустить аудиовыход: {e}"))?;
    Ok(OutputDevice {
        _stream: stream,
        sample_rate,
        channels,
    })
}

fn build_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
    ring: Arc<Mutex<VecDeque<f32>>>,
    error_callback: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    let floor_samples = (config.sample_rate.0 as usize / 4) * channels.max(1);
    // Trim state lives in the callback: a fractional accumulator decides how
    // many whole frames to drop or re-emit per period, so even a 2 % trim
    // applies smoothly at period granularity.
    let mut trim_acc = 0f32;
    let mut last_frame: Vec<f32> = vec![0.0; channels];
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                let playing = shared.playing.load(Ordering::Relaxed);
                let volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
                if !playing {
                    for sample in data.iter_mut() {
                        *sample = T::from_sample(0.0f32);
                    }
                    return;
                }
                let trim = f32::from_bits(shared.sync_trim.load(Ordering::Relaxed));
                let frames = data.len() / channels.max(1);
                trim_acc += trim * frames as f32;
                let mut drop_frames = 0usize;
                let mut repeat_frames = 0usize;
                if trim_acc >= 1.0 {
                    drop_frames = trim_acc as usize;
                    trim_acc -= drop_frames as f32;
                } else if trim_acc <= -1.0 {
                    repeat_frames = (-trim_acc) as usize;
                    trim_acc += repeat_frames as f32;
                }
                let mut buffer = ring.lock();
                let had_samples = !buffer.is_empty();
                if drop_frames > 0 {
                    // Skipping consumed frames moves the audible playhead forward
                    // without a gap; `position - queued` tracks it immediately.
                    // Never drain below a quarter-second of buffer: catch-up must
                    // not starve the output on a slow link.
                    let skippable = buffer
                        .len()
                        .saturating_sub(floor_samples)
                        .min(drop_frames * channels.max(1));
                    for _ in 0..skippable / channels.max(1) {
                        for _ in 0..channels {
                            buffer.pop_front();
                        }
                    }
                }
                let mut index = 0usize;
                if repeat_frames > 0 {
                    for _ in 0..repeat_frames.min(frames) {
                        for channel in 0..channels {
                            if index >= data.len() {
                                break;
                            }
                            data[index] = T::from_sample(last_frame[channel] * volume);
                            index += 1;
                        }
                    }
                }
                while index + channels <= data.len() {
                    for channel in 0..channels {
                        let value = buffer.pop_front().unwrap_or(0.0);
                        if let Some(slot) = last_frame.get_mut(channel) {
                            *slot = value;
                        }
                        data[index + channel] = T::from_sample(value * volume);
                    }
                    index += channels;
                }
                drop(buffer);
                if had_samples {
                    // P5: ring space freed — release a decode worker parked
                    // in `wait_for_wake` instead of letting it poll.
                    shared.wake();
                }
            },
            error_callback,
            None,
        )
        .map_err(|e| format!("Не удалось открыть аудиовыход: {e}"))
}

#[allow(clippy::too_many_arguments)]
fn decode_worker(
    shared: Arc<Shared>,
    ring: Arc<Mutex<VecDeque<f32>>>,
    generation: u64,
    track_id: Uuid,
    source: String,
    kind: PlaybackKind,
    start_at: f64,
    duration_hint: Option<f64>,
    auto_play: bool,
    out_rate: u32,
    out_channels: u16,
) {
    let result = decode_inner(
        &shared,
        &ring,
        generation,
        &source,
        kind,
        start_at,
        duration_hint,
        auto_play,
        out_rate,
        out_channels,
    );
    if let Err(error) = result {
        if superseded(&shared, generation) {
            return;
        }
        // Ignore EOF of live relays: the store reconnects to the live edge.
        if matches!(&error, AppError { message, .. } if message == "__eof__") {
            if kind == PlaybackKind::Live {
                let mut snapshot = shared.position.lock();
                if snapshot.generation != generation {
                    return;
                }
                snapshot.playing = false;
                snapshot.finished = true;
                drop(snapshot);
                set_playing(&shared, false);
                return;
            }
        }
        let mut snapshot = shared.position.lock();
        if snapshot.generation != generation {
            return;
        }
        snapshot.loading = false;
        snapshot.playing = false;
        snapshot.failure = Some(PlayerFailure {
            generation,
            track_id,
            message: error.message.clone(),
            http_status: error.http_status,
            retryable: error.retryable,
        });
        drop(snapshot);
        set_playing(&shared, false);
    }
}

fn decode_inner(
    shared: &Arc<Shared>,
    ring: &Arc<Mutex<VecDeque<f32>>>,
    generation: u64,
    source: &str,
    kind: PlaybackKind,
    start_at: f64,
    duration_hint: Option<f64>,
    auto_play: bool,
    out_rate: u32,
    out_channels: u16,
) -> AppResult<()> {
    // Without an output there is nobody to drain the ring: fail immediately
    // instead of downloading and decoding into a buffer nobody plays.
    if !shared.has_output.load(Ordering::SeqCst) {
        return Err(AppError::retryable(
            "Не найден аудиовыход. Подключите устройство воспроизведения.",
        ));
    }

    let headers = playback_headers(source);
    let hint = source_hint(source);

    let mut opened = open_source(source, kind, headers.clone(), hint.clone())?;
    if opened.is_none() {
        // The extension hint can be wrong (CDN links); retry by sniffing content.
        opened = open_source(source, kind, headers, None)?;
    }
    let mut format = opened.ok_or_else(|| {
        AppError::new("Формат аудиопотока не поддерживается или поток повреждён.")
    })?;

    let track = format
        .default_track()
        .ok_or_else(|| AppError::new("В потоке нет аудиодорожки"))?;
    if track.codec_params.codec == CODEC_TYPE_NULL {
        return Err(AppError::new("В потоке нет поддерживаемой аудиодорожки"));
    }
    let track_id = track.id;
    let params = track.codec_params.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(
            &params,
            &DecoderOptions {
                verify: false,
                ..Default::default()
            },
        )
        .map_err(|e| AppError::new(format!("Не удалось включить аудиодекодер: {e}")))?;

    let mut duration = duration_hint.unwrap_or(0.0);
    if duration <= 0.0 {
        if let (Some(n_frames), Some(rate)) = (params.n_frames, params.sample_rate) {
            if rate > 0 {
                duration = n_frames as f64 / rate as f64;
            }
        }
    }
    let time_base = params.time_base;

    if start_at > 0.5 && kind == PlaybackKind::Vod {
        let seek = SeekTo::Time {
            time: Time::from(start_at),
            track_id: Some(track_id),
        };
        if let Err(error) = format.seek(SeekMode::Accurate, seek) {
            // Playback continues from the top; only the resume point is lost.
            log::warn!("initial seek to {start_at:.1}s failed: {error}");
        }
    }

    let mut resampler = Resampler::new(out_channels as usize);
    let mut base_position = start_at.max(0.0);
    let mut decoded_frames: u64 = 0;
    let mut started = false;
    let mut buffered_since_start = 0usize;
    let samples_per_second = out_rate as usize * out_channels as usize;
    let min_start_samples = samples_per_second / 2; // ~0.5s
    let min_start_live = samples_per_second * 3 / 10; // ~0.3s
    let max_buffer_samples = if kind == PlaybackKind::Live {
        samples_per_second
    } else {
        samples_per_second * 3
    };
    // P5: the old `last_seek_check` throttle tick was dead code (the seek is
    // observed through `snapshot.seek_request` above) — removed.
    let mut last_position = start_at.max(0.0);
    // Playback state right before a seek: a track started manually
    // (`auto_play == false`) must still resume after seeking.
    let mut was_playing_before_seek = false;

    {
        let mut snapshot = shared.position.lock();
        snapshot.duration = duration;
        snapshot.loading = true;
    }

    loop {
        if superseded(shared, generation) {
            return Ok(());
        }

        // Pending seek?
        let pending_seek = {
            let mut snapshot = shared.position.lock();
            snapshot.seek_request.take()
        };
        if let Some(target) = pending_seek {
            if kind == PlaybackKind::Vod {
                let seek = SeekTo::Time {
                    time: Time::from(target),
                    track_id: Some(track_id),
                };
                match format.seek(SeekMode::Accurate, seek) {
                    Ok(_) => {
                        // A newer Load may have replaced us while `format.seek` was
                        // running, so drop the stale samples under the ring lock.
                        let mut queue = ring.lock();
                        if superseded(shared, generation) {
                            return Ok(());
                        }
                        queue.clear();
                        drop(queue);
                        // The seek owns the position until the next reconcile tick:
                        // trim must not fight the re-buffering gap.
                        shared.sync_trim.store(0.0f32.to_bits(), Ordering::Relaxed);
                        resampler = Resampler::new(out_channels as usize);
                        base_position = target;
                        decoded_frames = 0;
                        started = false;
                        buffered_since_start = 0;
                        {
                            let mut snapshot = shared.position.lock();
                            if snapshot.generation != generation {
                                return Ok(());
                            }
                            snapshot.position = target;
                            snapshot.finished = false;
                        }
                        // Remember the play state: a manually started track
                        // (`auto_play == false`) must resume after the seek.
                        if shared.playing.load(Ordering::SeqCst) {
                            was_playing_before_seek = true;
                        }
                        set_playing(shared, false);
                    }
                    Err(error) => log::warn!("seek to {target:.1}s failed: {error}"),
                }
            }
        }

        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                continue;
            }
            Err(SymphoniaError::IoError(error)) => {
                if let Some(app) = app_error_from_io(&error) {
                    return Err(app);
                }
                return Err(AppError::new(format!("Ошибка чтения потока: {error}")));
            }
            Err(error) => return Err(AppError::new(format!("Ошибка потока: {error}"))),
        };
        if packet.track_id() != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(audio) => {
                let spec = *audio.spec();
                let capacity = audio.capacity() as u64;
                let mut buffer = symphonia::core::audio::SampleBuffer::<f32>::new(capacity, spec);
                buffer.copy_interleaved_ref(audio);
                let samples = buffer.samples();
                let frames = if spec.channels.count() > 0 {
                    samples.len() / spec.channels.count()
                } else {
                    0
                };
                let mut pcm = Vec::with_capacity(frames * 2);
                resampler.process(
                    samples,
                    spec.channels.count(),
                    spec.rate,
                    out_rate,
                    &mut pcm,
                );

                // Accurate playhead from packet timestamps when available.
                if let Some(time_base) = time_base {
                    let time = time_base.calc_time(packet.ts());
                    let seconds = time.seconds as f64 + time.frac;
                    if seconds.is_finite() && seconds >= 0.0 {
                        base_position = seconds;
                        decoded_frames = 0;
                    }
                } else {
                    decoded_frames += frames as u64;
                }

                {
                    let mut queue = ring.lock();
                    if queue.len() + pcm.len() > max_buffer_samples {
                        drop(queue);
                        while ring.lock().len() + pcm.len() > max_buffer_samples {
                            if superseded(shared, generation) {
                                return Ok(());
                            }
                            // The CPAL stream may have died mid-track; its callback
                            // will never drain this ring again.
                            if !shared.has_output.load(Ordering::SeqCst) {
                                return Err(AppError::retryable(
                                    "Не найден аудиовыход. Подключите устройство воспроизведения.",
                                ));
                            }
                            // P5: sleep on the wake gate (the output callback
                            // and Stop/Load signal it); the 100 ms timeout is
                            // only a safety net for a missed edge, replacing
                            // the former 8 ms busy-poll.
                            shared.wait_for_wake(Duration::from_millis(100));
                        }
                        queue = ring.lock();
                    }
                    // Re-check under the ring lock: a newer Load may have cleared
                    // the buffer while this worker was decoding, and stale PCM
                    // must not leak into the next generation's ring.
                    if superseded(shared, generation) {
                        return Ok(());
                    }
                    queue.extend(pcm.iter().copied());
                    buffered_since_start += pcm.len();
                }

                if !started {
                    let enough = if kind == PlaybackKind::Live {
                        buffered_since_start >= min_start_live
                    } else {
                        buffered_since_start >= min_start_samples
                    };
                    if enough {
                        let should_play = !shared.pause_requested.load(Ordering::SeqCst)
                            && (auto_play
                                || was_playing_before_seek
                                || shared.playing.load(Ordering::SeqCst));
                        // Publish readiness while holding the ring lock so a
                        // concurrent Load cannot leave this worker playing.
                        let queue_guard = ring.lock();
                        if superseded(shared, generation) {
                            return Ok(());
                        }
                        {
                            let mut snapshot = shared.position.lock();
                            snapshot.loading = false;
                            if duration <= 0.0 && decoded_frames > 0 && spec.rate > 0 {
                                duration = packet_seconds(&packet, time_base).unwrap_or(0.0);
                                snapshot.duration = duration;
                            }
                        }
                        started = true;
                        set_playing(shared, should_play);
                        drop(queue_guard);
                        was_playing_before_seek = false;
                    }
                }

                if started {
                    let queued_seconds = {
                        let queue = ring.lock();
                        queue.len() as f64 / (out_rate as f64 * out_channels as f64)
                    };
                    let position = if kind == PlaybackKind::Live {
                        base_position + decoded_frames as f64 / spec.rate.max(1) as f64
                    } else if time_base.is_some() {
                        base_position
                    } else {
                        base_position + decoded_frames as f64 / spec.rate.max(1) as f64
                    };
                    last_position = position;
                    let audible = (position - queued_seconds).max(0.0);
                    let mut snapshot = shared.position.lock();
                    if snapshot.generation != generation {
                        // Replaced by a newer Load mid-packet.
                        return Ok(());
                    }
                    if snapshot.duration <= 0.0 && duration > 0.0 {
                        snapshot.duration = duration;
                    }
                    snapshot.position = if kind == PlaybackKind::Live {
                        position
                    } else {
                        audible
                    };
                }
            }
            Err(SymphoniaError::DecodeError(error)) => {
                log::warn!("audio decode error: {error}");
                continue;
            }
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::IoError(error)) => {
                if let Some(app) = app_error_from_io(&error) {
                    return Err(app);
                }
                return Err(AppError::new(format!("Ошибка чтения потока: {error}")));
            }
            Err(error) => return Err(AppError::new(format!("Ошибка декодирования: {error}"))),
        }
    }

    // Drain the remaining buffered audio before signalling the end, keeping the
    // displayed playhead in sync with what has actually been consumed.
    loop {
        if superseded(shared, generation) {
            return Ok(());
        }
        if !shared.has_output.load(Ordering::SeqCst) {
            // Nobody is consuming the ring anymore; finish instead of waiting.
            break;
        }
        let queued_seconds = {
            let queue = ring.lock();
            (
                queue.len() as f64 / (out_rate as f64 * out_channels as f64),
                queue.is_empty(),
            )
        };
        {
            let position = if kind == PlaybackKind::Live {
                last_position
            } else {
                (last_position - queued_seconds.0).max(0.0)
            };
            let mut snapshot = shared.position.lock();
            if snapshot.generation != generation {
                return Ok(());
            }
            snapshot.position = if kind == PlaybackKind::Live {
                last_position
            } else {
                position
            };
        }
        if queued_seconds.1 {
            break;
        }
        // P5: paced by the output callback's wake gate now; the 150 ms
        // timeout keeps the playhead ticking even if the device stalls.
        shared.wait_for_wake(Duration::from_millis(150));
    }

    if kind == PlaybackKind::Vod {
        let mut snapshot = shared.position.lock();
        if snapshot.generation != generation {
            return Ok(());
        }
        snapshot.loading = false;
        if duration > 0.0 {
            snapshot.position = duration;
            snapshot.duration = duration;
        }
        snapshot.finished = true;
        drop(snapshot);
        set_playing(shared, false);
        Ok(())
    } else {
        Err(AppError::new("__eof__"))
    }
}

fn packet_seconds(
    packet: &symphonia::core::formats::Packet,
    time_base: Option<symphonia::core::units::TimeBase>,
) -> Option<f64> {
    let time_base = time_base?;
    let time = time_base.calc_time(packet.ts());
    Some(time.seconds as f64 + time.frac)
}

fn source_hint(source: &str) -> Option<String> {
    let path = if let Ok(url) = Url::parse(source) {
        url.path().to_string()
    } else {
        PathBuf::from(source).to_string_lossy().to_string()
    };
    let name = path.rsplit(['/', '\\']).next()?;
    let ext = name.rsplit_once('.')?.1.to_lowercase();
    if ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(ext)
    } else {
        None
    }
}

/// Opens a media source, returning `None` when Symphonia cannot recognize it
/// (the caller retries without an extension hint).
fn open_source(
    source: &str,
    kind: PlaybackKind,
    headers: Vec<(String, String)>,
    hint: Option<String>,
) -> AppResult<Option<Box<dyn FormatReader>>> {
    if kind == PlaybackKind::Live {
        let reader = LiveHttpReader::open(source, headers)?;
        let mss = MediaSourceStream::new(Box::new(reader), MediaSourceStreamOptions::default());
        // ADTS AAC is not part of the general probe registry; use its reader directly.
        let adts = AdtsReader::try_new(mss, &FormatOptions::default())
            .map_err(|e| AppError::new(format!("Не удалось открыть живой AAC-поток: {e}")))?;
        Ok(Some(Box::new(adts)))
    } else {
        let make_source = || -> AppResult<Box<dyn MediaSource>> {
            if let Some(path) = crate::util::local_path_from_text(source) {
                let file = std::fs::File::open(&path).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        AppError::new("Файл не найден")
                    } else {
                        AppError::new(format!("Не удалось открыть файл: {e}"))
                    }
                })?;
                Ok(Box::new(file))
            } else {
                let reader = HttpRangeReader::open(source, headers.clone())?;
                Ok(Box::new(reader))
            }
        };
        let open = |hint: Option<&str>| -> AppResult<Option<Box<dyn FormatReader>>> {
            let mss = MediaSourceStream::new(make_source()?, MediaSourceStreamOptions::default());
            let mut probe_hint = Hint::new();
            if let Some(hint) = hint {
                probe_hint.with_extension(hint);
            }
            match symphonia::default::get_probe().format(
                &probe_hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            ) {
                Ok(probed) => Ok(Some(probed.format)),
                Err(_) => Ok(None),
            }
        };
        if let Some(format) = open(hint.as_deref())? {
            return Ok(Some(format));
        }
        if hint.as_deref() == Some("aac") || hint.as_deref() == Some("adts") {
            let mss = MediaSourceStream::new(make_source()?, MediaSourceStreamOptions::default());
            if let Ok(adts) = AdtsReader::try_new(mss, &FormatOptions::default()) {
                return Ok(Some(Box::new(adts)));
            }
        }
        Ok(None)
    }
}
