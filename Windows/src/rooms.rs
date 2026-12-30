//! Rooms: persisted invites, REST calls, the WebSocket transport, clock sync and
//! the authoritative-transport helpers used to drive the local player.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::links::RoomLink;
use crate::model::{RoomPlayback, RoomPublic, SavedRoom, Track};
use crate::net::Net;
use crate::paths;
use crate::services::{network_error, AppError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Offline,
    Connecting,
    Online,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomStreamReload {
    SameUrl,
    NewTicket,
    Fresh,
}

/// Status → reload strategy mapping shared with the server contract
/// (`internal/server/stream.go`): 403 is reserved for the ticket, 503 means
/// upstream_not_ready, 502 means source_unavailable.
pub fn room_reload_action(status: Option<u16>) -> Option<RoomStreamReload> {
    match status? {
        403 => Some(RoomStreamReload::NewTicket),
        502 => Some(RoomStreamReload::Fresh),
        503 | 408 | 429 | 500..=599 => Some(RoomStreamReload::SameUrl),
        _ => None,
    }
}

pub fn reconnect_delay(attempt: u32) -> f64 {
    let base = 2f64.powf((attempt.saturating_sub(1)) as f64).min(30.0);
    base * rand::random::<f64>() * 0.4 + base * 0.8
}

/// P5: capacity of the room WS outbox. Ping/queue/command traffic is sparse
/// (a ping every 15 s, commands only on user action); 256 queued JSON values
/// already mean the writer loop is wedged for many seconds.
pub const ROOM_OUTBOX_CAPACITY: usize = 256;

/// Outcome of an outbox hand-off: either the frame was accepted or the
/// connection is too slow/dead and must be treated as stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxEvent {
    Sent,
    Stale,
}

/// Bounded sender for the room WebSocket writer task (P5). Overflow or a
/// dropped receiver mean the socket is behind: the caller marks the
/// connection stale, drops it and schedules the regular reconnect — the same
/// policy the server applies to slow clients.
pub struct RoomOutbox {
    tx: tokio::sync::mpsc::Sender<Value>,
}

impl RoomOutbox {
    /// Non-blocking hand-off; never allocates beyond the queued `Value`.
    pub fn send(&self, value: Value) -> OutboxEvent {
        match self.tx.try_send(value) {
            Ok(()) => OutboxEvent::Sent,
            // Full (slow writer) or closed (socket task gone): either way the
            // transport cannot guarantee delivery of this message now.
            Err(_) => OutboxEvent::Stale,
        }
    }
}

/// Ceiling for the transit-lag correction applied when an anchor is taken: a
/// skewed local clock may pretend a message is hours late, and the playhead must
/// not teleport because of it (the next state message reconciles the position).
pub const MAX_ANCHOR_LAG_SECS: f64 = 30.0;

/// The audible position structurally trails the server transport by each
/// client's pipeline depth (ticket fetch, stream open, jitter buffer). Sync is
/// event-driven: join/reconnect/resume/track-switch aim the load once at
/// `live + measured startup latency`; between events the client plays at 1x and
/// stays quiet. There is deliberately no post-start snap seek — a corrective
/// seek re-opens the stream and that freeze is the very stutter users reported.
/// A small residual offset right after an event is the accepted trade for clean,
/// gapless audio; the next track change re-anchors everyone on the shared server
/// snapshot. A full pipeline collapse is still rescued (see `SYNC_RESCUE_SECS`).
pub const SYNC_RESCUE_SECS: f64 = 5.0;

pub struct RoomsState {
    pub saved: Vec<SavedRoom>,
    pub active_id: Option<String>,
    pub snapshot: Option<RoomPublic>,
    pub role: String,
    pub connection: Connection,
    pub listeners: usize,
    pub selected: HashSet<Uuid>,
    pub anchor: Option<Uuid>,
    pub clock_offset: f64,
    pub last_queue_rev: Option<i64>,
    pub tickets: HashMap<Uuid, (String, Instant)>,
    pub fresh_requests: HashSet<Uuid>,
    pub pending_pings: HashMap<i64, Instant>,
    pub last_pong: Instant,
    pub last_ping: Instant,
    pub last_reconcile: Instant,
    pub ws_tx: Option<RoomOutbox>,
    pub ws_generation: u64,
    pub reconnect_attempts: u32,
    pub reconnect_deadline: Option<Instant>,
    pub reconnect_at: Option<Instant>,
    pub connect_watchdog: Option<Instant>,
    pub upload_limits: HashMap<String, i64>,
    pub did_notify_unavailable: bool,
    pub busy: bool,
    pub last_error: Option<String>,
    /// Set once at startup when `rooms.json` was unreadable: the damaged file
    /// is quarantined and this notice is toasted by `App::new`.
    pub startup_notice: Option<String>,
    /// Tracks whose deletion request is still in flight. They are hidden from
    /// [`RoomsState::queue_tracks`] as soon as the user asks, so the queue reads
    /// optimistically; the marker is dropped when the request settles or when a
    /// room state without the track arrives.
    pub removing: HashSet<Uuid>,
    /// Monotonic playhead anchor: the instant the last authoritative playback was
    /// accepted. All extrapolation runs off `Instant`, never off the system clock,
    /// so a clock change cannot drag the local player.
    pub anchor_local: Option<Instant>,
    /// Playhead position at `anchor_local`, already advanced by the transit lag of
    /// the message that established the anchor.
    pub anchor_position: f64,
    /// Server wall clock (`Utc::now` + `clock_offset`) at `anchor_local`. Kept for
    /// diagnostics and clock reconciliation only.
    pub anchor_server_ms: i64,
    /// Smoothed WS round-trip in seconds (EWMA over pings/pongs). Its half — the
    /// one-way transit — is folded into the playhead anchor: the server snapshot
    /// is live at generation, so by the time the message lands the room has
    /// advanced by roughly this much. No wall clock participates in the anchor,
    /// so a machine-to-server skew cannot leak into the playhead.
    pub rtt_ewma: f64,
    /// Measured time from issuing a room load/seek to the first audible frame
    /// (ticket fetch, stream open, priming), EWMA. Start targets lead the live
    /// position by this much, so the newcomer's first sample lands *on* the
    /// shared playhead instead of a pipeline-length behind it.
    pub startup_ewma: f64,
    /// Set when a room load or room resume was issued; the first audible tick
    /// measures the realized startup latency and refines `startup_ewma` so the
    /// next event aims closer. Measurement only — never an extra seek.
    pub pending_snap: bool,
    /// When the current room load/seek was issued, for the latency measurement.
    pub load_issued_at: Option<Instant>,
    /// Last gapful corrective seek, for the cooldown that stops the rescue from
    /// chaining against the re-buffering gap it itself creates.
    pub last_correction_seek: Option<Instant>,
    queue_cache_dirty: bool,
    queue_cache: Vec<Track>,
}

impl Default for RoomsState {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomsState {
    pub fn new() -> Self {
        let mut state = Self {
            saved: Vec::new(),
            active_id: None,
            snapshot: None,
            role: "guest".into(),
            connection: Connection::Offline,
            listeners: 0,
            selected: HashSet::new(),
            anchor: None,
            clock_offset: 0.0,
            last_queue_rev: None,
            tickets: HashMap::new(),
            fresh_requests: HashSet::new(),
            pending_pings: HashMap::new(),
            last_pong: Instant::now(),
            last_ping: Instant::now(),
            last_reconcile: Instant::now(),
            ws_tx: None,
            ws_generation: 0,
            reconnect_attempts: 0,
            reconnect_deadline: None,
            reconnect_at: None,
            connect_watchdog: None,
            upload_limits: HashMap::new(),
            did_notify_unavailable: false,
            busy: false,
            last_error: None,
            startup_notice: None,
            removing: HashSet::new(),
            anchor_local: None,
            anchor_position: 0.0,
            anchor_server_ms: 0,
            rtt_ewma: 0.0,
            last_correction_seek: None,
            startup_ewma: 0.0,
            pending_snap: false,
            load_issued_at: None,
            queue_cache_dirty: true,
            queue_cache: Vec::new(),
        };
        state.load_saved();
        state
    }

    fn load_saved(&mut self) {
        let path = paths::rooms_url();
        let Ok(data) = std::fs::read(&path) else {
            return;
        };
        match serde_json::from_slice::<Vec<SavedRoom>>(&data) {
            Ok(list) => self.saved = list,
            Err(error) => {
                // К3: a corrupt file must not be silently overwritten on the
                // next persist — move it aside and continue empty.
                log::error!("failed to decode rooms.json: {error}");
                let text = match crate::library::quarantine(&path) {
                    Some(moved) => format!(
                        "Список комнат повреждён — копия сохранена как {}",
                        moved
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    ),
                    None => "Список комнат повреждён, но копию создать не удалось".to_string(),
                };
                self.startup_notice = Some(text);
            }
        }
    }

    pub fn persist(&self) {
        if let Ok(data) = serde_json::to_vec_pretty(&self.saved) {
            let _ = crate::library::write_atomic(&paths::rooms_url(), &data);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    paths::rooms_url(),
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
    }

    pub fn active_room(&self) -> Option<&SavedRoom> {
        let id = self.active_id.as_ref()?;
        self.saved.iter().find(|room| &room.id == id)
    }

    pub fn is_host(&self) -> bool {
        self.role == "host"
    }

    pub fn can_control(&self) -> bool {
        match &self.snapshot {
            Some(snapshot) => self.is_host() || snapshot.collaborative,
            None => false,
        }
    }

    pub fn invalidate_queue(&mut self) {
        self.queue_cache_dirty = true;
    }

    pub fn queue_tracks(&mut self) -> Vec<Track> {
        if !self.queue_cache_dirty {
            return self.queue_cache.clone();
        }
        self.queue_cache_dirty = false;
        let Some(snapshot) = &self.snapshot else {
            self.queue_cache.clear();
            return Vec::new();
        };
        let mut by_id: HashMap<String, Track> = HashMap::new();
        for track in &snapshot.tracks {
            by_id
                .entry(track.server_id())
                .or_insert_with(|| track.clone());
        }
        let removing = &self.removing;
        self.queue_cache = snapshot
            .queue
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .filter(|track| !removing.contains(&track.id))
            .collect();
        self.queue_cache.clone()
    }

    /// Hides `track_id` from the queue while its removal is in flight.
    pub fn mark_removing(&mut self, track_id: Uuid) {
        if self.removing.insert(track_id) {
            self.invalidate_queue();
        }
    }

    /// Lets a previously hidden track show up in the queue again.
    pub fn clear_removing(&mut self, track_id: &Uuid) {
        if self.removing.remove(track_id) {
            self.invalidate_queue();
        }
    }

    /// Drops removal markers the room state already reflects: the track is gone
    /// from the server queue, so a lost response cannot hide anything forever.
    pub fn reconcile_removing(&mut self) {
        if self.removing.is_empty() {
            return;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        let queued: HashSet<String> = snapshot.queue.iter().cloned().collect();
        let settled: Vec<Uuid> = self
            .removing
            .iter()
            .filter(|id| !queued.contains(&id.to_string()))
            .copied()
            .collect();
        if settled.is_empty() {
            return;
        }
        for id in &settled {
            self.removing.remove(id);
        }
        self.invalidate_queue();
    }

    /// Live playhead of the room. While the transport reports `playing`, the
    /// position extrapolates from the monotonic anchor, so moving the system clock
    /// never jumps the local player; without an anchor (state written by other
    /// code paths) it falls back to the server wall clock.
    pub fn live_position(&self) -> f64 {
        let Some(snapshot) = self.snapshot.as_ref() else {
            return 0.0;
        };
        let playback = &snapshot.playback;
        if playback.status != "playing" {
            return playback.position;
        }
        if let Some(anchor) = self.anchor_local {
            return self.anchor_position + anchor.elapsed().as_secs_f64();
        }
        let now_ms = chrono::Utc::now().timestamp_millis() as f64 + self.clock_offset * 1000.0;
        let drift = ((now_ms - playback.updated_at_ms as f64) / 1000.0).max(0.0);
        playback.position + drift
    }

    /// Re-bases the monotonic anchor onto freshly accepted **server** playback.
    ///
    /// `Snapshot()` advances `position` and stamps `updatedAt = now` at message
    /// generation, so the position on arrival is ahead of the snapshot only by the
    /// message age (`serverTime - updatedAt`, a same-clock difference immune to
    /// machine skew) plus the one-way transit (`rtt/2`). Everything after advances
    /// by `Instant` alone; the wall clock never enters the playhead.
    pub fn note_playback_anchor(&mut self, playback: &RoomPlayback, server_time_ms: Option<i64>) {
        if playback.status != "playing" {
            self.anchor_local = None;
            self.anchor_position = playback.position;
            self.anchor_server_ms = playback.updated_at_ms;
            return;
        }
        let age = server_time_ms
            .map(|st| ((st - playback.updated_at_ms) as f64 / 1000.0).clamp(0.0, 2.0))
            .unwrap_or(0.0);
        let one_way = (self.rtt_ewma / 2.0).clamp(0.0, 0.25);
        self.anchor_position = playback.position + age + one_way;
        self.anchor_server_ms =
            chrono::Utc::now().timestamp_millis() + (self.clock_offset * 1000.0).round() as i64;
        self.anchor_local = Some(Instant::now());
    }

    /// Re-anchors the playhead on the playback already stored in the snapshot —
    /// used after local optimistic writes to `snapshot.playback`.
    pub fn note_current_playback_anchor(&mut self) {
        let Some(playback) = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.playback.clone())
        else {
            return;
        };
        if playback.status != "playing" {
            self.anchor_local = None;
            self.anchor_position = playback.position;
            self.anchor_server_ms = playback.updated_at_ms;
            return;
        }
        // Optimistic writes stamp `updated_at_ms` from the *local* wall clock at
        // "now", so the correction is local elapsed time only: no transit term,
        // no clock offset (folding it in is what skewed the rejoiner).
        let age = ((chrono::Utc::now().timestamp_millis() - playback.updated_at_ms) as f64
            / 1000.0)
            .clamp(0.0, MAX_ANCHOR_LAG_SECS);
        self.anchor_position = playback.position + age;
        self.anchor_server_ms = chrono::Utc::now().timestamp_millis();
        self.anchor_local = Some(Instant::now());
    }

    // Selection -------------------------------------------------------------

    pub fn toggle_selection(&mut self, track_id: Uuid, extend: bool) {
        let tracks = self.queue_tracks();
        if extend {
            if let Some(anchor) = self.anchor {
                if let (Some(from), Some(to)) = (
                    tracks.iter().position(|t| t.id == anchor),
                    tracks.iter().position(|t| t.id == track_id),
                ) {
                    let (start, end) = if from <= to { (from, to) } else { (to, from) };
                    for track in &tracks[start..=end] {
                        self.selected.insert(track.id);
                    }
                    return;
                }
            }
        }
        if self.selected.contains(&track_id) {
            self.selected.remove(&track_id);
            if self.anchor == Some(track_id) {
                self.anchor = None;
            }
        } else {
            self.selected.insert(track_id);
            self.anchor = Some(track_id);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub fn selected_tracks_in_queue(&mut self) -> Vec<Track> {
        self.queue_tracks()
            .into_iter()
            .filter(|t| self.selected.contains(&t.id))
            .collect()
    }

    pub fn tracks_with_ids(&mut self, ids: &[Uuid]) -> Vec<Track> {
        let wanted: HashSet<Uuid> = ids.iter().copied().collect();
        self.queue_tracks()
            .into_iter()
            .filter(|t| wanted.contains(&t.id))
            .collect()
    }

    /// The track that follows `current_server_id` in the room's effective play
    /// order (the shuffle permutation when one is active, the raw queue
    /// otherwise). Used to pre-fetch the next ticket.
    pub fn next_playback_track(&self, current_server_id: &str) -> Option<Track> {
        let snap = self.snapshot.as_ref()?;
        let order: &[String] = if snap.playback.shuffle_order.is_empty() {
            &snap.queue
        } else {
            &snap.playback.shuffle_order
        };
        let idx = order.iter().position(|id| id == current_server_id)?;
        let next_sid = order.get(idx + 1)?;
        snap.tracks
            .iter()
            .find(|t| t.server_id() == *next_sid)
            .cloned()
    }

    // Connection bookkeeping ------------------------------------------------

    pub fn activate(&mut self, room: &SavedRoom) {
        // Reconnecting to the same room (the common "leave -> rejoin" case) must
        // keep the ticket cache: tickets live ~15 min, so the current track's
        // stream URL is already resolved and rejoining skips a full ticket
        // round-trip. Only a genuine room switch invalidates them.
        if self.active_id.as_deref() != Some(room.id.as_str()) {
            self.tickets.clear();
        }
        self.active_id = Some(room.id.clone());
        self.snapshot = None;
        self.invalidate_queue();
        self.last_queue_rev = None;
        self.role = if room.host_token.is_some() {
            "host".into()
        } else {
            "guest".into()
        };
        self.last_error = None;
        self.did_notify_unavailable = false;
        self.fresh_requests.clear();
        self.removing.clear();
        self.anchor_local = None;
        self.anchor_position = 0.0;
        self.anchor_server_ms = 0;
        self.last_correction_seek = None;
        self.pending_snap = false;
        self.load_issued_at = None;
        self.clear_selection();
        self.reset_retry();
        self.connection = Connection::Offline;
        self.last_pong = Instant::now();
        self.last_ping = Instant::now();
        self.ws_tx = None;
    }

    pub fn deactivate(&mut self) {
        self.active_id = None;
        self.snapshot = None;
        self.invalidate_queue();
        self.last_queue_rev = None;
        self.listeners = 0;
        self.connection = Connection::Offline;
        self.clear_selection();
        self.removing.clear();
        self.anchor_local = None;
        self.anchor_position = 0.0;
        self.anchor_server_ms = 0;
        self.last_correction_seek = None;
        self.pending_snap = false;
        self.load_issued_at = None;
        self.ws_tx = None;
        self.ws_generation = self.ws_generation.wrapping_add(1);
        self.reset_retry();
        self.busy = false;
    }

    pub fn reset_retry(&mut self) {
        self.reconnect_attempts = 0;
        self.reconnect_deadline = None;
        self.reconnect_at = None;
        self.connect_watchdog = None;
    }

    /// Invalidate the cached ticket and optionally ask the server to discard its
    /// cached CDN resolution on the next request.
    pub fn invalidate_ticket(&mut self, track_id: Uuid, fresh: bool) {
        self.tickets.remove(&track_id);
        if fresh {
            self.fresh_requests.insert(track_id);
        }
    }

    pub fn shuffled_order(queue: &[String], avoiding: Option<&str>) -> Vec<String> {
        use rand::seq::SliceRandom;
        let mut order = queue.to_vec();
        order.shuffle(&mut rand::thread_rng());
        if order.len() > 1 {
            if let Some(current) = avoiding {
                if order.first().map(|s| s == current).unwrap_or(false) {
                    let index = rand::Rng::gen_range(&mut rand::thread_rng(), 1..order.len());
                    order.swap(0, index);
                }
            }
        }
        order
    }
}

// ---------------------------------------------------------------------------
// REST plumbing
// ---------------------------------------------------------------------------

pub async fn rest(
    net: &Net,
    method: &str,
    base: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    timeout: Option<Duration>,
) -> Result<Value, AppError> {
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let method = reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|_| AppError::new("Некорректный HTTP-метод"))?;
    let mut request = net.client.request(method, &url);
    if let Some(timeout) = timeout {
        request = request.timeout(timeout);
    }
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.map_err(|error| {
        if error.is_timeout() {
            AppError::new("Сервер недоступен: сервер не ответил вовремя")
        } else {
            AppError::new(format!(
                "Сервер недоступен: {}",
                network_error(&error).message
            ))
        }
    })?;
    let status = response.status();
    let bytes = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let message = value
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let _error_code = value.get("error").and_then(|v| v.as_str()).unwrap_or("");
        return Err(match status.as_u16() {
            404 => AppError::with_status("Комната не найдена или ссылка устарела", 404, false),
            403 => {
                AppError::new(message.unwrap_or_else(|| {
                    "Недостаточно прав: комната управляется только хостом".into()
                }))
            }
            400 => AppError::new(message.unwrap_or_else(|| "Некорректный запрос".into())),
            429 => AppError::new("Слишком много запросов — попробуйте позже"),
            code if code >= 500 => {
                AppError::new(message.unwrap_or_else(|| format!("Ошибка сервера (HTTP {code})")))
            }
            _ => AppError::new(
                message.unwrap_or_else(|| format!("Ошибка сервера (HTTP {})", status.as_u16())),
            ),
        });
    }
    if bytes.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub async fn probe_server(net: &Net, raw: &str) -> Result<Value, AppError> {
    let base = crate::util::ServerAddress::normalize_server(raw).ok_or_else(|| {
        AppError::new(
            "Сервер должен использовать https://… (http:// разрешён только для локальных адресов). \
             Пример: https://soundlink.example.com",
        )
    })?;
    let response = rest(
        net,
        "GET",
        &base,
        "/api/v1/info",
        None,
        None,
        Some(Duration::from_secs(8)),
    )
    .await?;
    if response.get("product").and_then(|v| v.as_str()) != Some("soundlink-server") {
        return Err(AppError::new("По этому адресу не сервер SoundLink"));
    }
    Ok(response)
}

fn server_base(raw: &str) -> Result<String, AppError> {
    crate::util::ServerAddress::normalize_server(raw).ok_or_else(|| {
        AppError::new(
            "Сервер должен использовать https://… (http:// разрешён только для локальных адресов). Пример: https://soundlink.example.com",
        )
    })
}

fn upload_limit_from(info: &Value) -> Option<i64> {
    info.get("limits")
        .and_then(|limits| limits.get("maxUploadMB"))
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .filter(|v| *v > 0)
}

pub const DEFAULT_UPLOAD_LIMIT_MB: i64 = 100;

async fn resolve_upload_limit(net: &Net, base: &str, cache: &mut HashMap<String, i64>) -> i64 {
    if let Some(limit) = cache.get(base) {
        return *limit;
    }
    if let Ok(info) = rest(
        net,
        "GET",
        base,
        "/api/v1/info",
        None,
        None,
        Some(Duration::from_secs(8)),
    )
    .await
    {
        if let Some(limit) = upload_limit_from(&info) {
            cache.insert(base.to_string(), limit);
            return limit;
        }
    }
    let value = DEFAULT_UPLOAD_LIMIT_MB;
    cache.insert(base.to_string(), value);
    value
}

/// Appends a notice to the create-room warning, joining separate problems with
/// `; ` so one failure never hides another from the user.
fn merge_warning(current: &mut Option<String>, note: impl AsRef<str>) {
    let note = note.as_ref();
    match current {
        Some(existing) if !existing.is_empty() => {
            if !existing.contains(note) {
                existing.push_str("; ");
                existing.push_str(note);
            }
        }
        _ => *current = Some(note.to_string()),
    }
}

/// Pushes content into a room: source URLs (server parses them), uploads for
/// local files, one batch add for link tracks, and an optional autoplay kick.
/// Reused by create_room and by the "add playlists to queue" flow on an
/// existing room (`start_playback: false` there — an established queue must
/// not be interrupted). Returns a warning for partial failures; a hard error
/// only when the batch add itself failed.
pub async fn seed_room(
    net: &Net,
    server: &str,
    room_id: &str,
    host_token: &str,
    sources: &[String],
    local_tracks: &[Track],
    local_files: &HashMap<Uuid, std::path::PathBuf>,
    limits: &mut HashMap<String, i64>,
    start_playback: bool,
) -> Result<Option<String>, AppError> {
    let mut warning: Option<String> = None;
    for source in sources.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let result = rest(
            net,
            "POST",
            server,
            &format!("/api/v1/rooms/{room_id}/tracks/addURL"),
            Some(host_token),
            Some(json!({"url": source})),
            None,
        )
        .await;
        if let Err(error) = result {
            if warning.is_none() {
                let short: String = source.chars().take(40).collect();
                warning = Some(format!("Источник «{short}…»: {}", error.message));
            }
        }
    }

    let mut remote_seeds: Vec<Track> = Vec::new();
    // Files that never reach the server are reported back as a warning instead
    // of being swallowed by the upload call.
    let mut not_uploaded: Vec<String> = Vec::new();
    for track in local_tracks {
        if let Some(file) = local_files.get(&track.id) {
            let limit = resolve_upload_limit(net, server, limits).await;
            let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
            if size >= (limit as u64) * 1024 * 1024 {
                not_uploaded.push(format!(
                    "файл «{}» больше {limit} МБ",
                    track.display_title()
                ));
                continue;
            }
            if let Err(error) = upload_file(net, file, track, server, room_id, host_token).await {
                not_uploaded.push(format!(
                    "файл «{}»: {}",
                    track.display_title(),
                    error.message
                ));
            }
        } else {
            remote_seeds.push(track.clone());
        }
    }
    if !not_uploaded.is_empty() {
        let first = not_uploaded.first().cloned().unwrap_or_default();
        merge_warning(
            &mut warning,
            format!(
                "Не загружено файлов: {} (первая: {first})",
                not_uploaded.len()
            ),
        );
    }
    if !remote_seeds.is_empty() {
        let _ = rest(
            net,
            "POST",
            server,
            &format!("/api/v1/rooms/{room_id}/tracks/add"),
            Some(host_token),
            Some(json!({"tracks": remote_seeds})),
            None,
        )
        .await?;
    }
    if start_playback {
        if let Ok(state) = rest(
            net,
            "GET",
            server,
            &format!("/api/v1/rooms/{room_id}"),
            Some(host_token),
            None,
            None,
        )
        .await
        {
            let queue_empty = state
                .get("room")
                .and_then(|r| r.get("queue"))
                .and_then(|q| q.as_array())
                .map(|q| q.is_empty())
                .unwrap_or(true);
            if !queue_empty {
                let _ = rest(
                    net,
                    "POST",
                    server,
                    &format!("/api/v1/rooms/{room_id}/play"),
                    Some(host_token),
                    Some(json!({})),
                    None,
                )
                .await;
            }
        }
    }
    Ok(warning)
}

pub async fn create_room(
    net: &Net,
    server_raw: &str,
    name: &str,
    collaborative: bool,
    sources: &[String],
    local_tracks: &[Track],
    local_files: &HashMap<Uuid, std::path::PathBuf>,
) -> Result<(SavedRoom, HashMap<String, i64>, Option<String>), AppError> {
    let server = server_base(server_raw)?;
    let mut limits: HashMap<String, i64> = HashMap::new();
    let created = rest(
        net,
        "POST",
        &server,
        "/api/v1/rooms",
        None,
        Some(json!({
            "name": if name.trim().is_empty() { "Комната" } else { name.trim() },
            "collaborative": collaborative
        })),
        Some(Duration::from_secs(15)),
    )
    .await?;
    if let Some(limit) = upload_limit_from(&created) {
        limits.insert(server.clone(), limit);
    }
    let room_value = created.get("room").cloned().unwrap_or(Value::Null);
    let room: RoomPublic = serde_json::from_value(room_value)
        .map_err(|_| AppError::new("Сервер вернул неожиданный ответ"))?;
    let host_token = created
        .get("hostToken")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::new("Сервер вернул неожиданный ответ"))?;
    let share = created
        .get("shareURL")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::new("Сервер вернул неожиданный ответ"))?;
    let saved_room = SavedRoom {
        id: room.id.clone(),
        name: room.name.clone(),
        server_url: server.clone(),
        share_url: share,
        host_token: Some(host_token.clone()),
        collaborative: room.collaborative,
        added_at: crate::model::now(),
        last_joined_at: Some(crate::model::now()),
    };

    let seeding = seed_room(
        net,
        &server,
        &room.id,
        &host_token,
        sources,
        local_tracks,
        local_files,
        &mut limits,
        true,
    )
    .await;

    let warning = match seeding {
        Ok(warning) => warning,
        Err(error) => {
            let _ = rest(
                net,
                "DELETE",
                &server,
                &format!("/api/v1/rooms/{}", room.id),
                Some(&host_token),
                None,
                Some(Duration::from_secs(10)),
            )
            .await;
            return Err(error);
        }
    };
    Ok((saved_room, limits, warning))
}

pub async fn join_room(
    net: &Net,
    link: &RoomLink,
    existing: &[SavedRoom],
) -> Result<SavedRoom, AppError> {
    let token = link
        .guest_token
        .clone()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            AppError::with_status("Комната не найдена или ссылка устарела", 404, false)
        })?;
    let response = rest(
        net,
        "GET",
        &link.server_url,
        &format!("/api/v1/rooms/{}", link.room_id),
        Some(&token),
        None,
        Some(Duration::from_secs(10)),
    )
    .await?;
    let room: RoomPublic = serde_json::from_value(
        response
            .get("room")
            .cloned()
            .ok_or_else(|| AppError::new("Неожиданный ответ сервера"))?,
    )
    .map_err(|_| AppError::new("Неожиданный ответ сервера"))?;
    let role = response
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("guest");
    let mut saved = SavedRoom {
        id: room.id.clone(),
        name: room.name.clone(),
        server_url: link.server_url.clone(),
        share_url: link.share_url(),
        host_token: if role == "host" { Some(token) } else { None },
        collaborative: room.collaborative,
        added_at: crate::model::now(),
        last_joined_at: Some(crate::model::now()),
    };
    if let Some(existing) = existing.iter().find(|r| r.id == room.id) {
        if saved.host_token.is_none() {
            saved.host_token = existing.host_token.clone();
        }
        saved.name = existing.name.clone();
    }
    Ok(saved)
}

pub async fn forget_room(net: &Net, room: &SavedRoom) -> Result<(), AppError> {
    if let Some(token) = room.host_token.as_ref().filter(|t| !t.is_empty()) {
        match rest(
            net,
            "DELETE",
            &room.base(),
            &format!("/api/v1/rooms/{}", room.id),
            Some(token),
            None,
            Some(Duration::from_secs(15)),
        )
        .await
        {
            Ok(_) => {}
            // A 404 means the server already dropped the room: forgetting it
            // locally has the outcome the user asked for.
            Err(error) if error.http_status == Some(404) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub async fn upload_file(
    net: &Net,
    file: &Path,
    track: &Track,
    server: &str,
    room_id: &str,
    token: &str,
) -> Result<Value, AppError> {
    let data = tokio::fs::read(file)
        .await
        .map_err(|e| AppError::new(format!("Не удалось прочитать файл: {e}")))?;
    let mut url = url::Url::parse(&format!("{server}/api/v1/rooms/{room_id}/upload"))
        .map_err(|_| AppError::new("Некорректный адрес сервера"))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("title", &track.display_title());
        query.append_pair("artist", &track.artist);
        let seconds = track.duration.map(|d| d.round() as i64).unwrap_or(0);
        query.append_pair("duration", &seconds.to_string());
    }
    let response = net
        .client
        .post(url)
        .bearer_auth(token)
        .header("Content-Type", crate::library::mime_for_audio(file))
        .body(data)
        .send()
        .await
        .map_err(|e| network_error(&e))?;
    let status = response.status();
    let bytes = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let message = value
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("Не удалось загрузить файл");
        return Err(AppError::new(message.to_string()));
    }
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Spawns the room WebSocket; returns a sender for outgoing JSON messages.
///
/// P5: the outbox is BOUNDED (256 messages) instead of unbounded. When the
/// socket cannot drain fast enough, `RoomOutbox::send` reports `Stale` and the
/// caller (app/room_impl.rs) tears the connection down and lets the existing
/// reconnect policy take over — the mirror of the server kicking slow
/// clients, so a stalled room link can never grow a memory-backed backlog.
pub fn spawn_socket(net: &Net, room: &SavedRoom, generation: u64) -> RoomOutbox {
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Value>(ROOM_OUTBOX_CAPACITY);
    let net = net.clone();
    let base = room.base();
    let room_id = room.id.clone();
    let token = room.token_for_control();
    let net_task = net.clone();
    net.spawn(async move {
            let net = net_task;
        let url = format!("{}/api/v1/rooms/{}/ws", base, room_id)
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let mut request = match url.as_str().into_client_request() {
            Ok(request) => request,
            Err(_) => {
                notify_disconnected(&net, generation, &room_id, Some("Некорректный адрес сервера".into()));
                return;
            }
        };
        if !token.is_empty() {
            if let Ok(value) = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&format!("Bearer {token}")) {
                request.headers_mut().insert(tokio_tungstenite::tungstenite::http::header::AUTHORIZATION, value);
            }
        }
        let connect = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(request),
        )
        .await;
        let (mut socket, _) = match connect {
            Ok(Ok(pair)) => pair,
            Ok(Err(_)) => {
                notify_disconnected(&net, generation, &room_id, Some("Нет связи с сервером — переподключаемся…".into()));
                return;
            }
            Err(_) => {
                notify_disconnected(&net, generation, &room_id, Some("Сервер комнаты не отвечает".into()));
                return;
            }
        };
        {
            let net = net.clone();
            let room_id = room_id.clone();
            net.ui(move |app| app.room_socket_state(generation, &room_id, true, None));
        }
        loop {
            tokio::select! {
                message = socket.next() => {
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                                let net = net.clone();
                                let room_id = room_id.clone();
                                net.ui(move |app| app.room_socket_message(generation, &room_id, value));
                            }
                        }
                        Some(Ok(Message::Binary(bytes))) => {
                            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                                let net = net.clone();
                                let room_id = room_id.clone();
                                net.ui(move |app| app.room_socket_message(generation, &room_id, value));
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = socket.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Err(_)) => break,
                        _ => {}
                    }
                }
                outgoing = out_rx.recv() => {
                    match outgoing {
                        Some(value) => {
                            if socket.send(Message::Text(value.to_string())).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        }
        let _ = socket.close(None).await;
        notify_disconnected(&net, generation, &room_id, None);
    });
    RoomOutbox { tx: out_tx }
}

fn notify_disconnected(net: &Net, generation: u64, room_id: &str, reason: Option<String>) {
    let net = net.clone();
    let room_id = room_id.to_string();
    net.ui(move |app| app.room_socket_state(generation, &room_id, false, reason));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RoomPlayback;

    #[test]
    fn retry_policy_matches_server_contract() {
        assert_eq!(
            room_reload_action(Some(403)),
            Some(RoomStreamReload::NewTicket)
        );
        assert_eq!(
            room_reload_action(Some(503)),
            Some(RoomStreamReload::SameUrl)
        );
        assert_eq!(
            room_reload_action(Some(408)),
            Some(RoomStreamReload::SameUrl)
        );
        assert_eq!(
            room_reload_action(Some(429)),
            Some(RoomStreamReload::SameUrl)
        );
        assert_eq!(
            room_reload_action(Some(500)),
            Some(RoomStreamReload::SameUrl)
        );
        assert_eq!(
            room_reload_action(Some(599)),
            Some(RoomStreamReload::SameUrl)
        );
        assert_eq!(room_reload_action(Some(502)), Some(RoomStreamReload::Fresh));
        assert_eq!(room_reload_action(Some(404)), None);
        assert_eq!(room_reload_action(Some(400)), None);
        assert_eq!(room_reload_action(None), None);
    }

    #[test]
    fn reconnect_delays_are_bounded() {
        for attempt in 1..=6 {
            let delay = reconnect_delay(attempt);
            let base = 2f64.powf((attempt - 1) as f64).min(30.0);
            assert!(delay >= base * 0.8 && delay <= base * 1.2);
        }
    }

    #[test]
    fn deactivate_drops_room_connection() {
        // Starting personal playback while in a room calls `deactivate`: the
        // active-room bookkeeping must be fully gone so the socket task exits,
        // the server drops the listener ("слушают" decreases) and in-flight
        // messages from the old connection are rejected by the generation.
        let room: SavedRoom = serde_json::from_str(
            r#"{"id":"room-1","serverURL":"https://example","shareURL":"https://example/r/room-1#k"}"#,
        )
        .unwrap();
        let mut rooms = RoomsState::default();
        rooms.activate(&room);
        rooms.connection = Connection::Online;
        let generation_before = rooms.ws_generation;
        rooms.deactivate();
        assert!(rooms.active_id.is_none());
        assert!(rooms.ws_tx.is_none());
        assert_eq!(rooms.connection, Connection::Offline);
        assert_eq!(rooms.listeners, 0);
        assert!(rooms.snapshot.is_none());
        assert_ne!(rooms.ws_generation, generation_before);
    }

    #[test]
    fn anchor_ignores_machine_clock_skew() {
        // The rejoin desync: the anchor is rebuilt from same-clock server deltas
        // and the RTT estimate only. A wall clock off by 17 s must not move the
        // playhead — folding `clock_offset` into the transit lag is exactly what
        // used to teleport the rejoiner's track by the machine skew.
        let mut rooms = RoomsState::default();
        rooms.clock_offset = 17.0;
        let stamp = chrono::Utc::now().timestamp_millis();

        // Server message: the snapshot was taken one second before the send
        // stamp; without a learned RTT the anchor is position + 1 s, no skew.
        let server = playing(10.0, stamp + 17000 - 1000);
        rooms.snapshot = Some(snapshot_with(Vec::new(), server.clone()));
        rooms.invalidate_queue();
        rooms.note_playback_anchor(&server, Some(stamp + 17000));
        let live = rooms.live_position();
        assert!(
            (live - 11.0).abs() < 0.3,
            "skew leaked into the anchor: {live}"
        );

        // Learned RTT adds half of it as one-way transit, nothing else.
        rooms.rtt_ewma = 0.08;
        rooms.note_playback_anchor(&server, Some(stamp + 17000));
        let live = rooms.live_position();
        assert!(
            (live - 11.04).abs() < 0.3,
            "one-way transit missing: {live}"
        );

        // Optimistic local write stamped from the *local* clock at "now": the
        // anchor stays on the written position, the offset stays out of it.
        let optimistic = playing(42.0, chrono::Utc::now().timestamp_millis());
        rooms.snapshot = Some(snapshot_with(Vec::new(), optimistic));
        rooms.note_current_playback_anchor();
        let live = rooms.live_position();
        assert!(
            (live - 42.0).abs() < 0.3,
            "local stamp inherited skew: {live}"
        );
    }

    #[test]
    fn shuffle_avoids_current_first() {
        let queue: Vec<String> = (0..8).map(|i| i.to_string()).collect();
        for _ in 0..32 {
            let order = RoomsState::shuffled_order(&queue, Some("0"));
            assert_eq!(order.len(), queue.len());
            if queue.len() > 1 {
                assert_ne!(order[0], "0");
            }
        }
    }

    #[test]
    fn room_public_is_tolerant() {
        let room: RoomPublic = serde_json::from_str(
            r#"{"id":"AbCdEf012345","name":"Комната","queue":null,"tracks":null}"#,
        )
        .unwrap();
        assert_eq!(room.queue, Vec::<String>::new());
        assert!(room.collaborative);
        assert_eq!(room.playback, RoomPlayback::stopped());
    }

    fn snapshot_with(tracks: Vec<Track>, playback: RoomPlayback) -> RoomPublic {
        let queue = tracks.iter().map(|t| t.server_id()).collect();
        RoomPublic {
            id: "room-1".into(),
            name: "Комната".into(),
            created_at: None,
            collaborative: true,
            tracks,
            queue,
            playback,
        }
    }

    fn playing(position: f64, updated_at_ms: i64) -> RoomPlayback {
        RoomPlayback {
            track_id: Some(Uuid::new_v4().to_string()),
            status: "playing".into(),
            position,
            updated_at_ms,
            repeat_one: false,
            shuffle_order: Vec::new(),
        }
    }

    #[test]
    fn live_position_runs_off_the_monotonic_anchor() {
        let mut state = RoomsState::new();
        // A stale `updatedAt` (delayed message or a backwards clock jump) must not
        // teleport the playhead once the anchor is taken. Without a `serverTime`
        // the snapshot is trusted as fresh at receipt; the wall clock is out of
        // the formula entirely.
        let playback = playing(12.0, chrono::Utc::now().timestamp_millis() - 3_600_000);
        state.snapshot = Some(snapshot_with(Vec::new(), playback.clone()));
        state.invalidate_queue();
        assert!(state.live_position() > 3_000.0, "wall-clock fallback");

        state.note_playback_anchor(&playback, None);
        let anchored = state.live_position();
        assert!(
            anchored >= 12.0 && anchored < 12.3,
            "anchored position {anchored} must ignore wall-clock staleness"
        );
        assert!(state.anchor_local.is_some());
        assert!(state.anchor_server_ms > 0);

        // A fresh state re-bases the anchor on its own position.
        let fresh = playing(40.0, chrono::Utc::now().timestamp_millis());
        state.snapshot = Some(snapshot_with(Vec::new(), fresh.clone()));
        state.invalidate_queue();
        state.note_playback_anchor(&fresh, None);
        let position = state.live_position();
        assert!(position >= 40.0 && position < 41.0, "position {position}");
    }

    #[test]
    fn paused_playback_is_not_extrapolated() {
        let mut state = RoomsState::new();
        let mut playback = playing(8.0, chrono::Utc::now().timestamp_millis());
        state.note_playback_anchor(&playback, None);
        assert!(state.anchor_local.is_some());

        playback.status = "paused".into();
        state.snapshot = Some(snapshot_with(Vec::new(), playback.clone()));
        state.invalidate_queue();
        state.note_playback_anchor(&playback, None);
        assert!(state.anchor_local.is_none());
        assert_eq!(state.live_position(), 8.0);
    }

    #[test]
    fn removing_markers_hide_queue_tracks() {
        let mut state = RoomsState::new();
        let first = Track::new("First", "https://example.com/first");
        let second = Track::new("Second", "https://example.com/second");
        state.snapshot = Some(snapshot_with(
            vec![first.clone(), second.clone()],
            RoomPlayback::stopped(),
        ));
        state.invalidate_queue();
        assert_eq!(state.queue_tracks().len(), 2);

        state.mark_removing(first.id);
        let visible: Vec<Uuid> = state.queue_tracks().into_iter().map(|t| t.id).collect();
        assert_eq!(visible, vec![second.id]);

        state.clear_removing(&first.id);
        assert_eq!(state.queue_tracks().len(), 2);
    }

    #[test]
    fn confirmed_removals_release_their_markers() {
        let mut state = RoomsState::new();
        let track = Track::new("Only", "https://example.com/only");
        let mut room = snapshot_with(vec![track.clone()], RoomPlayback::stopped());
        state.snapshot = Some(room.clone());
        state.invalidate_queue();

        state.mark_removing(track.id);
        assert!(state.queue_tracks().is_empty());

        // The server state no longer lists the track: the marker has done its job.
        room.queue = Vec::new();
        state.snapshot = Some(room.clone());
        state.invalidate_queue();
        state.reconcile_removing();
        assert!(state.removing.is_empty());

        // A track re-added under the same id becomes visible again at once.
        room.queue = vec![track.server_id()];
        state.snapshot = Some(room);
        state.invalidate_queue();
        assert_eq!(state.queue_tracks().len(), 1);
    }

    #[test]
    fn create_room_warnings_are_joined() {
        let mut warning: Option<String> = None;
        merge_warning(&mut warning, "Источник «a…»: доступ запрещён");
        merge_warning(&mut warning, "Не загружено файлов: 2 (первая: файл «X»)");
        merge_warning(&mut warning, "Не загружено файлов: 2 (первая: файл «X»)");
        assert_eq!(
            warning.as_deref(),
            Some("Источник «a…»: доступ запрещён; Не загружено файлов: 2 (первая: файл «X»)")
        );
    }

    /// P5: bounded outbox policy — accepted while below capacity, `Stale`
    /// once the writer falls behind, and `Stale` when the socket task is
    /// gone. `Stale` is what the app maps to "drop + reconnect by policy";
    /// the pure decision itself is the function under test.
    #[test]
    fn room_outbox_overflow_reports_stale() {
        let (tx, rx) = tokio::sync::mpsc::channel::<Value>(ROOM_OUTBOX_CAPACITY);
        let outbox = RoomOutbox { tx };
        for index in 0..ROOM_OUTBOX_CAPACITY {
            assert_eq!(
                outbox.send(json!({"i": index})),
                OutboxEvent::Sent,
                "queue must accept up to capacity without a reader"
            );
        }
        assert_eq!(
            outbox.send(json!({"late": true})),
            OutboxEvent::Stale,
            "an overflown bounded queue marks the connection stale"
        );
        // A drained queue accepts again…
        drop(rx);
        let (tx, rx) = tokio::sync::mpsc::channel::<Value>(ROOM_OUTBOX_CAPACITY);
        let outbox = RoomOutbox { tx };
        assert_eq!(outbox.send(json!({})), OutboxEvent::Sent);
        drop(rx);
        // …and a dead socket task is stale as well.
        assert_eq!(outbox.send(json!({})), OutboxEvent::Stale);
    }
}
