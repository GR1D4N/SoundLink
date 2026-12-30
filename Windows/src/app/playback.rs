//! Playback state machine: library/room/live modes, queue, loading, retries,
//! auto-skip and the bridge to the audio engine.

use std::time::{Duration, Instant};
use uuid::Uuid;

use super::App;
use crate::model::Track;
use crate::rooms::RoomStreamReload;
use crate::services::player::{PlaybackKind, PlayerCommand, PlayerFailure, PlayerSnapshot};
use crate::services::{extractor, vk};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackMode {
    Library,
    Room,
    Live,
}

pub struct PlaybackState {
    pub current: Option<Track>,
    pub queue: Vec<Track>,
    pub queue_index: usize,
    pub mode: PlaybackMode,
    pub generation: u64,
    pub loading: bool,
    pub playing: bool,
    pub repeat: bool,
    pub snapshot: PlayerSnapshot,
    pub load_started: Option<Instant>,
    pub watchdog: Option<Instant>,
    pub stream_retry_track: Option<Uuid>,
    pub stream_retry_attempts: u8,
    pub room_retry: Option<(Instant, u64, RoomStreamReload, Uuid)>,
    pub room_retry_track: Option<Uuid>,
    pub room_retry_attempts: u8,
    pub room_fresh_attempted: bool,
    pub live_recovery_at: Option<Instant>,
    pub did_report_live_error: bool,
    pub resume_after_reload: Option<f64>,
    pub scrub: Option<f64>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            current: None,
            queue: Vec::new(),
            queue_index: 0,
            mode: PlaybackMode::Library,
            generation: 0,
            loading: false,
            playing: false,
            repeat: false,
            snapshot: PlayerSnapshot::default(),
            load_started: None,
            watchdog: None,
            stream_retry_track: None,
            stream_retry_attempts: 0,
            room_retry: None,
            room_retry_track: None,
            room_retry_attempts: 0,
            room_fresh_attempted: false,
            live_recovery_at: None,
            did_report_live_error: false,
            resume_after_reload: None,
            scrub: None,
        }
    }
}

impl PlaybackState {
    pub fn is_room_mode(&self) -> bool {
        self.mode == PlaybackMode::Room
    }

    pub fn is_live_stream(&self) -> bool {
        self.mode == PlaybackMode::Live
    }
}

const ROOM_RETRY_DELAYS: [f64; 4] = [0.5, 1.0, 2.0, 3.0];

fn is_youtube_track(track: &Track) -> bool {
    if track
        .source
        .as_deref()
        .map(|s| s.to_lowercase().contains("youtube"))
        .unwrap_or(false)
    {
        return true;
    }
    url::Url::parse(&track.source_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h.contains("youtube.com") || h.contains("youtu.be"))
        .unwrap_or(false)
}

fn is_vk_track(track: &Track) -> bool {
    if vk::is_vk_track_link(&track.source_url) {
        return true;
    }
    track
        .source
        .as_deref()
        .map(|s| s.to_lowercase().contains("vk"))
        .unwrap_or(false)
}

impl App {
    // -----------------------------------------------------------------------
    // Public transport controls
    // -----------------------------------------------------------------------

    pub fn play_track(&mut self, track: Track, queue: Vec<Track>) {
        match self.playback.mode {
            PlaybackMode::Room => {
                // Personal playback detaches the room entirely: the socket must
                // close so the server stops counting this listener and the room
                // can sleep. Leaving it open would keep the room ticking,
                // prewarming tracks and lighting the sidebar indicator.
                self.exit_room_mode();
                self.rooms.deactivate();
                self.open_room(None);
            }
            PlaybackMode::Live => {
                self.exit_live_mode();
                if self.streams.active_id.is_some() || self.streams.listening_id.is_some() {
                    self.streams.active_id = None;
                    self.streams.listening_id = None;
                    self.streams.close_chat();
                    if self.selected_stream.is_some() {
                        self.open_stream(None);
                    }
                }
            }
            PlaybackMode::Library => {}
        }
        self.playback.stream_retry_track = None;
        self.playback.stream_retry_attempts = 0;
        self.playback.resume_after_reload = None;
        self.playback.queue = if queue.is_empty() {
            vec![track.clone()]
        } else {
            queue
        };
        if let Some(index) = self.playback.queue.iter().position(|t| t.id == track.id) {
            self.playback.queue_index = index;
        } else {
            self.playback.queue = vec![track];
            self.playback.queue_index = 0;
        }
        self.load_current(true, None, false);
    }

    pub fn play_all(&mut self, tracks: Vec<Track>) {
        if let Some(first) = tracks.first().cloned() {
            self.play_track(first, tracks);
        }
    }

    pub fn shuffle_and_play(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        use rand::seq::SliceRandom;
        let mut mixed = tracks.clone();
        mixed.shuffle(&mut rand::thread_rng());
        if mixed.len() > 1 && mixed.first().map(|t| t.id) == tracks.first().map(|t| t.id) {
            let index = rand::Rng::gen_range(&mut rand::thread_rng(), 1..mixed.len());
            mixed.swap(0, index);
        }
        self.play_track(mixed[0].clone(), mixed);
    }

    pub fn toggle_play_pause(&mut self) {
        if self.playback.is_live_stream() {
            if self.playback.loading {
                return;
            }
            if self.playback.playing {
                self.pause_local();
            } else {
                self.load_current(true, None, false);
            }
            return;
        }
        if self.playback.is_room_mode() {
            self.room_toggle_play_pause();
            return;
        }
        if self.playback.current.is_none() && self.playback.queue.is_empty() {
            return;
        }
        if self.playback.loading {
            return;
        }
        if self.playback.playing {
            self.pause_local();
        } else {
            self.resume_local();
        }
    }

    fn pause_local(&mut self) {
        self.player.send(PlayerCommand::Pause);
        self.playback.playing = false;
        self.player_snapshot.playing = false;
    }

    fn resume_local(&mut self) {
        if self.playback.current.is_none() {
            if !self.playback.queue.is_empty() {
                self.load_current(true, None, false);
            }
            return;
        }
        if self.player_snapshot.failure.is_some() || self.playback.loading {
            self.load_current(true, None, false);
            return;
        }
        if self.player_snapshot.finished
            || (self.player_snapshot.duration > 0.0
                && self.player_snapshot.position >= self.player_snapshot.duration - 0.5)
        {
            self.load_current(true, None, false);
            return;
        }
        self.player.send(PlayerCommand::Play);
        self.playback.playing = true;
        self.player_snapshot.playing = true;
    }

    pub fn next_track(&mut self) {
        if self.playback.is_live_stream() {
            return;
        }
        if self.playback.is_room_mode() {
            self.room_next();
            return;
        }
        if self.playback.queue.is_empty() {
            return;
        }
        if self.playback.queue_index + 1 < self.playback.queue.len() {
            self.playback.queue_index += 1;
            self.load_current(true, None, false);
        } else {
            self.end_of_queue();
        }
    }

    pub fn previous_track(&mut self) {
        if self.playback.is_live_stream() {
            return;
        }
        if self.playback.is_room_mode() {
            self.room_previous();
            return;
        }
        if self.playback.queue.is_empty() {
            return;
        }
        if self.player_snapshot.position > 3.0 {
            if self.player_snapshot.finished
                || (self.player_snapshot.duration > 0.0
                    && self.player_snapshot.position >= self.player_snapshot.duration - 0.5)
            {
                self.load_current(true, None, false);
            } else {
                self.seek_local(0.0);
            }
            return;
        }
        if self.playback.queue_index > 0 {
            self.playback.queue_index -= 1;
            self.load_current(true, None, false);
        } else {
            self.seek_local(0.0);
        }
    }

    pub fn seek_to(&mut self, seconds: f64) {
        if self.playback.is_live_stream() {
            return;
        }
        if self.playback.is_room_mode() {
            self.room_seek(seconds);
            return;
        }
        self.seek_local(seconds);
    }

    fn seek_local(&mut self, seconds: f64) {
        if self.playback.current.is_none() || !seconds.is_finite() {
            return;
        }
        if self.player_snapshot.finished
            || (!self.playback.playing
                && self.player_snapshot.duration > 0.0
                && self.player_snapshot.position >= self.player_snapshot.duration - 0.5)
        {
            self.load_current(true, Some(seconds.max(0.0)), false);
            return;
        }
        let upper = if self.player_snapshot.duration > 0.0 {
            self.player_snapshot.duration
        } else {
            seconds.max(0.0)
        };
        let clamped = seconds.clamp(0.0, upper);
        self.player_snapshot.position = clamped;
        self.player.send(PlayerCommand::Seek(clamped));
    }

    pub fn toggle_repeat(&mut self) {
        if self.playback.is_live_stream() {
            return;
        }
        if self.playback.is_room_mode() {
            self.room_toggle_repeat();
            return;
        }
        self.playback.repeat = !self.playback.repeat;
    }

    pub fn toggle_mute(&mut self) {
        if self.volume > 0.001 {
            self.last_nonzero_volume = self.volume;
            self.set_volume(0.0);
        } else {
            self.set_volume(self.last_nonzero_volume.clamp(0.05, 1.0));
        }
    }

    pub fn set_volume(&mut self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        if (volume - self.volume).abs() < f64::EPSILON {
            return;
        }
        self.volume = volume;
        self.player.set_volume(volume as f32);
        if volume > 0.001 {
            self.last_nonzero_volume = volume;
        }
        // В15: the slider drags through dozens of values per second — debounce
        // the disk write (flushed from `tick`, forced on exit).
        self.schedule_volume_save();
    }

    pub fn stop_playback(&mut self) {
        self.playback.generation += 1;
        self.player.send(PlayerCommand::Stop);
        self.playback.current = None;
        self.playback.loading = false;
        self.playback.playing = false;
        self.playback.queue.clear();
        self.playback.queue_index = 0;
        self.playback.snapshot = PlayerSnapshot::default();
        self.player_snapshot = PlayerSnapshot::default();
        self.playback.stream_retry_track = None;
        self.playback.stream_retry_attempts = 0;
        self.playback.room_fresh_attempted = false;
        self.playback.resume_after_reload = None;
        self.playback.watchdog = None;
    }

    pub fn apply_metadata_update(&mut self, track: &Track) {
        for item in &mut self.playback.queue {
            if item.id == track.id {
                *item = track.clone();
            }
        }
        if self.playback.current.as_ref().map(|t| t.id) == Some(track.id) {
            self.playback.current = Some(track.clone());
        }
    }

    // -----------------------------------------------------------------------
    // Loading
    // -----------------------------------------------------------------------

    fn load_current(&mut self, auto_play: bool, start_at: Option<f64>, keep_retry: bool) {
        loop {
            let Some(track) = self.playback.queue.get(self.playback.queue_index).cloned() else {
                break;
            };
            if crate::library::is_local_track(&track) && !crate::library::local_file_exists(&track)
            {
                let before = self.playback.queue[..self.playback.queue_index]
                    .iter()
                    .filter(|t| t.id == track.id)
                    .count();
                self.playback.queue.retain(|t| t.id != track.id);
                self.playback.queue_index = self
                    .playback
                    .queue_index
                    .saturating_sub(before)
                    .min(self.playback.queue.len().saturating_sub(1));
                self.remove_broken_local_track(track.id);
                continue;
            }
            break;
        }
        if self.playback.queue_index >= self.playback.queue.len() {
            self.playback.queue.clear();
            self.playback.queue_index = 0;
            self.playback.generation += 1;
            self.player.send(PlayerCommand::Stop);
            self.playback.current = None;
            self.playback.loading = false;
            self.playback.playing = false;
            return;
        }
        let track = self.playback.queue[self.playback.queue_index].clone();
        let same = self.playback.current.as_ref().map(|t| t.id) == Some(track.id);
        if !keep_retry && !same {
            self.playback.stream_retry_track = None;
            self.playback.stream_retry_attempts = 0;
            self.playback.room_fresh_attempted = false;
            self.playback.room_retry_attempts = 0;
            self.playback.room_retry_track = None;
        }
        self.playback.generation += 1;
        let generation = self.playback.generation;
        self.playback.current = Some(track.clone());
        self.playback.loading = true;
        self.playback.playing = false;
        self.playback.resume_after_reload = start_at;
        self.playback.load_started = Some(Instant::now());
        let watchdog = if self.playback.is_room_mode() { 35 } else { 20 };
        self.playback.watchdog = Some(Instant::now() + Duration::from_secs(watchdog));
        self.player_snapshot.loading = true;
        self.player_snapshot.failure = None;
        self.player_snapshot.finished = false;
        self.player_snapshot.position = start_at.unwrap_or(0.0);
        self.player_snapshot.duration = track.duration.unwrap_or(0.0);
        self.begin_source_resolution(track, generation, auto_play, start_at.unwrap_or(0.0));
    }

    fn begin_source_resolution(
        &mut self,
        track: Track,
        generation: u64,
        auto_play: bool,
        start_at: f64,
    ) {
        match self.playback.mode {
            PlaybackMode::Live => self.resolve_live_source(track, generation, auto_play),
            PlaybackMode::Room => self.resolve_room_source(track, generation, auto_play, start_at),
            PlaybackMode::Library => {
                if track.is_direct {
                    let raw = track
                        .stream_url
                        .clone()
                        .unwrap_or_else(|| track.source_url.clone());
                    let is_local = crate::util::local_path_from_text(&raw).is_some();
                    if raw.starts_with("http") || is_local {
                        self.send_player_load(
                            &track,
                            generation,
                            raw,
                            PlaybackKind::Vod,
                            start_at,
                            auto_play,
                        );
                        return;
                    }
                }
                let net = self.net.clone();
                let track_clone = track.clone();
                let net_task = net.clone();
                net.spawn(async move {
                    let net = net_task;
                    let result = extractor::resolve_stream_url(&track_clone).await;
                    net.ui(move |app| {
                        if app.playback.generation != generation {
                            return;
                        }
                        match result {
                            Ok(url) => app.send_player_load(
                                &track_clone,
                                generation,
                                url,
                                PlaybackKind::Vod,
                                start_at,
                                auto_play,
                            ),
                            Err(error) => app.on_library_load_error(&track_clone, error),
                        }
                    });
                });
            }
        }
    }

    fn send_player_load(
        &mut self,
        track: &Track,
        generation: u64,
        source: String,
        kind: PlaybackKind,
        start_at: f64,
        auto_play: bool,
    ) {
        if self.playback.generation != generation {
            return;
        }
        self.player.send(PlayerCommand::Load {
            generation,
            track_id: track.id,
            source,
            kind,
            start_at: start_at.max(0.0),
            duration_hint: track.duration,
            auto_play,
        });
        self.playback.loading = true;
        self.playback.playing = false;
    }

    fn on_library_load_error(&mut self, track: &Track, error: crate::services::AppError) {
        let failure = PlayerFailure {
            generation: self.playback.generation,
            track_id: track.id,
            message: error.message,
            http_status: error.http_status,
            retryable: error.retryable,
        };
        self.handle_player_failure(failure);
    }

    // -----------------------------------------------------------------------
    // Player tick: snapshot, failures, end of stream
    // -----------------------------------------------------------------------

    pub fn tick_player(&mut self, now: Instant) {
        let snapshot = self.player.snapshot();
        let same_generation = snapshot.generation == self.playback.generation;
        if same_generation {
            self.player_snapshot = snapshot.clone();
            if !snapshot.loading {
                self.playback.loading = snapshot.loading;
            }
            self.playback.playing = snapshot.playing;
        }

        if let Some(failure) = self.player.take_failure() {
            if failure.generation == self.playback.generation {
                self.handle_player_failure(failure);
            }
        }
        if let Some(finished) = self.player.take_finished() {
            if finished == self.playback.generation {
                self.handle_finished();
            }
        }

        if self.playback.loading {
            if let Some(watchdog) = self.playback.watchdog {
                if now >= watchdog {
                    self.playback.watchdog = None;
                    if self.playback.is_room_mode() {
                        if !self
                            .schedule_room_retry(self.current_track_id(), RoomStreamReload::SameUrl)
                        {
                            self.fail_loading("Поток не отвечает уже 35 секунд. Проверьте подключение к интернету и попробуйте снова.");
                        }
                    } else if self.playback.is_live_stream() {
                        self.on_live_failure(
                            "Поток не отвечает. Проверьте подключение к интернету.",
                        );
                    } else {
                        self.fail_loading("Поток не отвечает уже 20 секунд. Проверьте подключение к интернету и попробуйте снова.");
                    }
                }
            }
        }

        if let Some((at, generation, action, track_id)) = self.playback.room_retry {
            if now >= at {
                self.playback.room_retry = None;
                if self.playback.is_room_mode() && self.playback.generation == generation {
                    self.reload_room_stream(track_id, action);
                }
            }
        }

        if let Some(at) = self.playback.live_recovery_at {
            if now >= at {
                self.playback.live_recovery_at = None;
                if self.playback.is_live_stream()
                    && self.streams.live
                    && self.streams.listening_id.is_some()
                {
                    self.load_current(true, None, false);
                }
            }
        }

        // К2 UI-стык: read the one-shot error from the engine (not the copied
        // snapshot, which no longer carries it) and dedup so a persistent
        // output failure cannot re-toast every tick.
        if let Some(message) = self.player.take_output_error() {
            if self.last_output_error.as_deref() != Some(message.as_str()) {
                self.show_toast(message.clone(), true);
            }
            self.last_output_error = Some(message);
        }
    }

    fn current_track_id(&self) -> Uuid {
        self.playback
            .current
            .as_ref()
            .map(|t| t.id)
            .unwrap_or_else(Uuid::nil)
    }

    fn fail_loading(&mut self, message: &str) {
        self.playback.loading = false;
        self.playback.playing = false;
        self.show_toast(message, true);
    }

    fn handle_player_failure(&mut self, failure: PlayerFailure) {
        if self.playback.is_room_mode() {
            self.handle_room_failure(failure);
            return;
        }
        if self.playback.is_live_stream() {
            self.on_live_failure(&failure.message);
            return;
        }
        let Some(track) = self.playback.current.clone() else {
            self.fail_loading(&failure.message);
            return;
        };
        if crate::library::is_local_track(&track) && !crate::library::local_file_exists(&track) {
            self.load_current(true, None, false);
            return;
        }

        let max_attempts = if is_youtube_track(&track) {
            2
        } else if is_vk_track(&track) {
            1
        } else {
            0
        };
        if failure.retryable && max_attempts > 0 {
            if self.playback.stream_retry_track != Some(track.id) {
                self.playback.stream_retry_track = Some(track.id);
                self.playback.stream_retry_attempts = 0;
            }
            if self.playback.stream_retry_attempts < max_attempts {
                self.playback.stream_retry_attempts += 1;
                let resume = if self.player_snapshot.position > 1.5 {
                    Some(self.player_snapshot.position)
                } else {
                    None
                };
                self.load_current(true, resume, false);
                return;
            }
        }

        if self.playback.queue_index + 1 < self.playback.queue.len() {
            let skipped = track.display_title();
            self.playback.queue_index += 1;
            self.playback.stream_retry_track = None;
            self.playback.stream_retry_attempts = 0;
            self.load_current(true, None, false);
            self.show_toast(
                format!("Пропущен трек «{skipped}»: {}", failure.message),
                true,
            );
            return;
        }
        self.playback.loading = false;
        self.playback.playing = false;
        self.show_toast(&failure.message, true);
    }

    fn handle_finished(&mut self) {
        if self.playback.is_room_mode() {
            // The server transport owns track advancement.
            return;
        }
        if self.playback.is_live_stream() {
            self.on_live_failure("Ждём звук от стримера…");
            return;
        }
        if self.playback.repeat {
            self.load_current(true, None, false);
            return;
        }
        if self.playback.queue_index + 1 < self.playback.queue.len() {
            self.playback.queue_index += 1;
            self.load_current(true, None, false);
        } else {
            self.end_of_queue();
        }
    }

    fn end_of_queue(&mut self) {
        self.player.send(PlayerCommand::Pause);
        self.playback.playing = false;
        if self.player_snapshot.duration > 0.0 {
            self.player_snapshot.position = self.player_snapshot.duration;
        }
    }

    // -----------------------------------------------------------------------
    // Room mode
    // -----------------------------------------------------------------------

    pub fn enter_room_mode(&mut self) {
        self.playback.mode = PlaybackMode::Room;
    }

    pub fn exit_room_mode(&mut self) {
        if self.playback.mode != PlaybackMode::Room {
            return;
        }
        self.playback.mode = PlaybackMode::Library;
        self.rooms.pending_snap = false;
        self.rooms.load_issued_at = None;
        self.stop_playback();
    }

    pub fn play_room_track(
        &mut self,
        track: Track,
        queue: Vec<Track>,
        position: f64,
        auto_play: bool,
        keep_retry: bool,
    ) {
        self.playback.queue = if queue.is_empty() {
            vec![track.clone()]
        } else {
            queue
        };
        if let Some(index) = self.playback.queue.iter().position(|t| t.id == track.id) {
            self.playback.queue_index = index;
        } else {
            self.playback.queue = vec![track.clone()];
            self.playback.queue_index = 0;
        }
        let target = if position.is_finite() && position > 0.0 {
            Some(position)
        } else {
            None
        };
        if auto_play {
            // Arm the one-shot startup-latency measurement for `room_reconcile`.
            self.rooms.load_issued_at = Some(Instant::now());
            self.rooms.pending_snap = true;
        }
        self.load_current(auto_play, target, keep_retry);
        // Warm the next track's ticket now so a switch doesn't stall on a fetch.
        self.room_prewarm_next_ticket();
    }

    pub fn sync_room_queue(&mut self, tracks: Vec<Track>) {
        let current_id = self.playback.current.as_ref().map(|t| t.id);
        self.playback.queue = tracks;
        if let Some(current) = current_id {
            if let Some(index) = self.playback.queue.iter().position(|t| t.id == current) {
                self.playback.queue_index = index;
            }
        } else if self.playback.queue_index >= self.playback.queue.len() {
            self.playback.queue_index = self.playback.queue.len().saturating_sub(1);
        }
    }

    pub fn set_repeat_silently(&mut self, enabled: bool) {
        self.playback.repeat = enabled;
    }

    pub fn resume_from_room(&mut self) {
        self.player.send(PlayerCommand::Play);
        self.playback.playing = true;
    }

    pub fn pause_from_room(&mut self) {
        self.player.send(PlayerCommand::Pause);
        self.playback.playing = false;
    }

    pub fn sync_position(&mut self, seconds: f64) {
        self.seek_local(seconds);
    }

    fn resolve_room_source(
        &mut self,
        track: Track,
        generation: u64,
        auto_play: bool,
        start_at: f64,
    ) {
        let Some(room) = self.rooms.active_room().cloned() else {
            self.on_library_load_error(
                &track,
                crate::services::AppError::new("Комната не подключена"),
            );
            return;
        };
        let now = Instant::now();
        let wants_fresh: bool = self.rooms.fresh_requests.remove(&track.id);
        if !wants_fresh {
            if let Some((url, expiry)) = self.rooms.tickets.get(&track.id) {
                if *expiry > now + Duration::from_secs(30) {
                    let url = url.clone();
                    self.send_player_load(
                        &track,
                        generation,
                        url,
                        PlaybackKind::Vod,
                        start_at,
                        auto_play,
                    );
                    return;
                }
            }
        }
        let net = self.net.clone();
        let base = room.base();
        let room_id = room.id.clone();
        let token = room.token_for_control();
        let track_clone = track.clone();
        let track_server_id = track.server_id();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = super::room_impl::resolve_room_ticket(
                &net,
                &base,
                &room_id,
                &token,
                &track_server_id,
                wants_fresh,
            )
            .await;
            net.ui(move |app| {
                if app.playback.generation != generation {
                    return;
                }
                match result {
                    Ok((url, expires_in)) => {
                        // М6: short TTLs must not be cached longer than the
                        // ticket itself lives: refresh 30 s before expiry,
                        // floor at 15 s instead of the old `max(60)`. (`max`
                        // also absorbs the negative result for very short TTLs,
                        // f64 has no saturating_sub.)
                        let expiry =
                            Instant::now() + Duration::from_secs_f64((expires_in - 30.0).max(15.0));
                        app.rooms
                            .tickets
                            .insert(track_clone.id, (url.clone(), expiry));
                        app.send_player_load(
                            &track_clone,
                            generation,
                            url,
                            PlaybackKind::Vod,
                            start_at,
                            auto_play,
                        );
                    }
                    Err(error) => app.on_library_load_error(&track_clone, error),
                }
            });
        });
    }

    fn handle_room_failure(&mut self, failure: PlayerFailure) {
        let action =
            crate::rooms::room_reload_action(failure.http_status).or(if failure.retryable {
                Some(RoomStreamReload::SameUrl)
            } else {
                None
            });
        if let Some(action) = action {
            let track_id = failure.track_id;
            if self.schedule_room_retry(track_id, action) {
                return;
            }
        }
        self.playback.loading = false;
        self.playback.playing = false;
        self.show_toast(&failure.message, true);
    }

    fn schedule_room_retry(&mut self, track_id: Uuid, action: RoomStreamReload) -> bool {
        if self.rooms.snapshot.is_none() {
            return false;
        }
        if self.playback.room_retry_track != Some(track_id) {
            self.playback.room_retry_track = Some(track_id);
            self.playback.room_retry_attempts = 0;
            self.playback.room_fresh_attempted = false;
        }
        if self.playback.room_retry_attempts as usize >= ROOM_RETRY_DELAYS.len() {
            return false;
        }
        let mut effective = action;
        match action {
            RoomStreamReload::Fresh => {
                if self.playback.room_fresh_attempted {
                    return false;
                }
                self.playback.room_fresh_attempted = true;
            }
            RoomStreamReload::SameUrl | RoomStreamReload::NewTicket => {
                if self.playback.room_retry_attempts as usize == ROOM_RETRY_DELAYS.len() - 1
                    && !self.playback.room_fresh_attempted
                {
                    self.playback.room_fresh_attempted = true;
                    effective = RoomStreamReload::Fresh;
                }
            }
        }
        let delay = ROOM_RETRY_DELAYS[self.playback.room_retry_attempts as usize];
        self.playback.room_retry_attempts += 1;
        self.playback.loading = true;
        self.playback.playing = false;
        self.playback.room_retry = Some((
            Instant::now() + Duration::from_secs_f64(delay),
            self.playback.generation,
            effective,
            track_id,
        ));
        true
    }

    fn reload_room_stream(&mut self, track_id: Uuid, action: RoomStreamReload) {
        let track = self
            .rooms
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.tracks.iter().find(|t| t.id == track_id).cloned());
        let Some(track) = track else {
            return;
        };
        match action {
            RoomStreamReload::SameUrl => {}
            RoomStreamReload::NewTicket => {
                self.rooms.invalidate_ticket(track_id, false);
            }
            RoomStreamReload::Fresh => {
                self.rooms.invalidate_ticket(track_id, true);
            }
        }
        let position = self.rooms.live_position();
        let autoplay = self
            .rooms
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.playback.status == "playing")
            .unwrap_or(false);
        let queue = self.rooms.queue_tracks();
        self.play_room_track(track, queue, position, autoplay, true);
    }

    // -----------------------------------------------------------------------
    // Live mode (listener)
    // -----------------------------------------------------------------------

    pub fn play_live_stream(&mut self, title: String, artist: String) {
        let was_live = self.playback.mode == PlaybackMode::Live;
        if self.playback.mode == PlaybackMode::Room {
            // Starting a live broadcast detaches the room just like a personal
            // track does: close the socket so the listener count drops and the
            // room can sleep. Only the room view is left; the stream stays open.
            self.exit_room_mode();
            self.rooms.deactivate();
            self.selected_room = None;
        }
        self.playback.mode = PlaybackMode::Live;
        if !was_live {
            self.playback.did_report_live_error = false;
        }
        self.playback.stream_retry_track = None;
        self.playback.stream_retry_attempts = 0;
        self.playback.resume_after_reload = None;
        let placeholder = Track {
            id: Uuid::new_v4(),
            title,
            artist,
            duration: None,
            source_url: format!("stream://live/{}", Uuid::new_v4()),
            stream_url: None,
            thumbnail_url: None,
            source: Some("Stream".into()),
            is_direct: true,
            added_at: crate::model::now(),
        };
        self.playback.current = Some(placeholder.clone());
        self.playback.queue = vec![placeholder];
        self.playback.queue_index = 0;
        self.load_current(true, None, false);
    }

    pub fn exit_live_mode(&mut self) {
        if self.playback.mode != PlaybackMode::Live {
            return;
        }
        self.playback.mode = PlaybackMode::Library;
        self.stop_playback();
        self.playback.live_recovery_at = None;
        self.playback.did_report_live_error = false;
    }

    fn resolve_live_source(&mut self, track: Track, generation: u64, auto_play: bool) {
        let Some(stream_id) = self.streams.listening_id.clone() else {
            self.on_live_failure("Трансляция не найдена или уже завершилась");
            return;
        };
        let Some(saved) = self
            .streams
            .saved
            .iter()
            .find(|s| s.id == stream_id)
            .cloned()
        else {
            self.on_live_failure("Трансляция не найдена или уже завершилась");
            return;
        };
        let token = self
            .streams
            .user_tokens
            .get(&stream_id)
            .map(|(t, _)| t.clone())
            .or_else(|| self.streams.user_token.clone());
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = crate::streams::fetch_ticket(&net, &saved, token.as_deref()).await;
            net.ui(move |app| {
                if app.playback.generation != generation {
                    return;
                }
                match result {
                    Ok(ticket) => {
                        app.streams.live = ticket.live;
                        if !ticket.live {
                            app.live_wait();
                            return;
                        }
                        if !ticket.audio {
                            app.live_wait();
                            return;
                        }
                        app.send_player_load(
                            &track,
                            generation,
                            ticket.url,
                            PlaybackKind::Live,
                            0.0,
                            auto_play,
                        );
                    }
                    Err(error) => app.on_live_ticket_error(error),
                }
            });
        });
    }

    fn live_wait(&mut self) {
        self.playback.loading = false;
        self.playback.playing = false;
        self.player_snapshot.loading = false;
        self.schedule_live_recovery();
    }

    /// `fetch_ticket` already carries the HTTP status: 404 means the stream is
    /// gone for good. String matching on the message stays off this path (М4).
    fn on_live_ticket_error(&mut self, error: crate::services::AppError) {
        if error.http_status == Some(404) {
            self.show_toast("Трансляция завершена", true);
            self.exit_live_mode();
            return;
        }
        self.on_live_failure(&error.message);
    }

    fn on_live_failure(&mut self, message: &str) {
        self.playback.loading = false;
        self.playback.playing = false;
        if !self.playback.did_report_live_error {
            self.playback.did_report_live_error = true;
            self.show_toast(message, true);
        }
        self.schedule_live_recovery();
    }

    fn schedule_live_recovery(&mut self) {
        if self.streams.listening_id.is_some() {
            self.playback.live_recovery_at = Some(Instant::now() + Duration::from_millis(1800));
        }
    }
}
