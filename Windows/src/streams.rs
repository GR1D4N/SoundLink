//! Live streams (STREAM'S): saved invites, chat socket, broadcaster ingest,
//! listener playback tickets and the background refresh loop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::mpsc::{self};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::links::StreamLink;
use crate::model::{SavedStream, StreamChatMessage, StreamPublic};
use crate::net::Net;
use crate::paths;
use crate::services::capture::AudioInputSource;
use crate::services::{network_error, AppError};

/// §2.2: hard limit on chat message length (characters), mirroring the
/// server's `SL_CHAT_MAX_RUNES`. The input truncates here and the counter
/// appears well before it.
pub const CHAT_MAX_CHARS: usize = 1000;
/// Chat login nickname length cap (matches the server's `MaxNickRunes`).
pub const NICK_MAX_CHARS: usize = 15;

/// Clips a chat login nickname to `NICK_MAX_CHARS`; counts chars (Unicode
/// scalars) exactly like the server counts Go runes.
pub fn clamped_nick(nick: &str) -> String {
    nick.chars().take(NICK_MAX_CHARS).collect()
}
/// Show the length counter once the draft approaches the hard limit.
pub const CHAT_COUNTER_VISIBLE_FROM: usize = 900;
/// P5 §2.2: the client-side cooldown is the server `retryAfter` plus 0.5 s
/// of margin, so a re-send never races the server's token bucket.
pub const CHAT_COOLDOWN_PAD: Duration = Duration::from_millis(500);
/// WebSocket close code 1008 (policy violation). The server closes the chat
/// socket with it after `chat_kicked`; a manual reconnect is then required.
pub const CHAT_KICK_CLOSE: u16 = 1008;

/// Hand-off between the capture encoder thread and the ingest socket (P5).
/// Frames go straight into the bounded 512 queue of `spawn_socket`
/// (`SocketSender::binary`) — the UI thread no longer ferries audio bytes.
/// Flags and counters are atomics so the encoder never blocks behind the UI:
/// * `attach`/`detach` follow the ingest socket lifecycle (UI thread);
/// * `set_broadcasting`/`set_muted` mirror the UI state that used to gate the
///   frame ferry in `handle_capture_event`;
/// * byte/drop accounting moved with the ferry, read back once a second by
///   `tick_streams` for the bitrate and the "потери кадров" indicator.
#[derive(Default)]
pub struct IngestSink {
    sender: Mutex<Option<SocketSender>>,
    broadcasting: AtomicBool,
    muted: AtomicBool,
    bytes_sent: AtomicU64,
    frames_dropped: AtomicU64,
    bytes_dropped: AtomicU64,
}

impl IngestSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach(&self, sender: SocketSender) {
        *self.sender.lock() = Some(sender);
    }

    pub fn detach(&self) {
        *self.sender.lock() = None;
    }

    pub fn set_broadcasting(&self, value: bool) {
        self.broadcasting.store(value, Ordering::Relaxed);
    }

    pub fn set_muted(&self, value: bool) {
        self.muted.store(value, Ordering::Relaxed);
    }

    pub fn reset_stats(&self) {
        self.bytes_sent.store(0, Ordering::Relaxed);
        self.frames_dropped.store(0, Ordering::Relaxed);
        self.bytes_dropped.store(0, Ordering::Relaxed);
    }

    /// Takes the per-second throughput counter (bitrate sampling).
    pub fn take_bytes_sent(&self) -> u64 {
        self.bytes_sent.swap(0, Ordering::Relaxed)
    }

    /// Cumulative drop counters (the UI mirrors them for display).
    pub fn frames_dropped(&self) -> u64 {
        self.frames_dropped.load(Ordering::Relaxed)
    }

    pub fn bytes_dropped(&self) -> u64 {
        self.bytes_dropped.load(Ordering::Relaxed)
    }

    /// Encoder-thread entry point for one encoded ADTS block. The gating
    /// (offline/muted ⇒ silently skipped) and the drop accounting (full
    /// bounded queue ⇒ counted) are exactly what the old UI-thread ferry
    /// did in `App::handle_capture_event`.
    pub fn push_frame(&self, frame: &[u8]) {
        if !self.broadcasting.load(Ordering::Relaxed) || self.muted.load(Ordering::Relaxed) {
            return;
        }
        let guard = self.sender.lock();
        let Some(sender) = guard.as_ref() else {
            return;
        };
        let len = frame.len() as u64;
        if sender.binary(frame.to_vec()) {
            self.bytes_sent.fetch_add(len, Ordering::Relaxed);
        } else {
            // Bounded uplink queue is full: the frame is dropped. Count it so
            // the UI can surface degraded capture.
            self.frames_dropped.fetch_add(1, Ordering::Relaxed);
            self.bytes_dropped.fetch_add(len, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamConnection {
    Offline,
    Connecting,
    Online,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketMode {
    Chat,
    Ingest,
}

#[derive(Debug)]
pub enum SocketOut {
    Text(Value),
    Binary(Vec<u8>),
}

#[derive(Clone)]
pub struct SocketSender {
    tx: mpsc::Sender<SocketOut>,
}

impl SocketSender {
    pub fn text(&self, value: Value) -> bool {
        self.tx.try_send(SocketOut::Text(value)).is_ok()
    }

    pub fn binary(&self, data: Vec<u8>) -> bool {
        self.tx.try_send(SocketOut::Binary(data)).is_ok()
    }
}

pub struct StreamsState {
    pub saved: Vec<SavedStream>,
    pub active_id: Option<String>,
    pub listening_id: Option<String>,
    pub control_id: Option<String>,
    pub info: Option<StreamPublic>,
    pub chat: Vec<StreamChatMessage>,
    pub connection: StreamConnection,
    pub listeners: i64,
    pub live: bool,
    pub login_nick: Option<String>,
    pub user_token: Option<String>,
    pub user_tokens: HashMap<String, (String, String)>,
    pub login_error: Option<String>,
    pub last_error: Option<String>,
    pub busy: bool,
    pub is_logging_in: bool,

    pub is_broadcasting: bool,
    pub is_capturing: bool,
    pub is_switching_source: bool,
    pub is_muted: bool,
    pub is_monitoring: bool,
    pub level: f64,
    pub bitrate_kbps: i64,
    pub sources: Vec<AudioInputSource>,
    pub selected_source_id: Option<String>,

    pub chat_tx: Option<SocketSender>,
    pub ingest_tx: Option<SocketSender>,
    /// Shared with the capture encoder thread: ADTS frames enter the ingest
    /// queue there directly, bypassing the UI (P5).
    pub ingest: std::sync::Arc<IngestSink>,
    pub chat_generation: u64,
    pub ingest_generation: u64,
    pub ingest_keepalive: Instant,
    pub frames_dropped: u64,
    pub bytes_dropped: u64,
    pub last_bitrate_tick: Instant,
    pub chat_reconnect_attempts: u32,
    pub chat_reconnect_at: Option<Instant>,
    pub chat_backoff_warned: bool,
    /// §2.2 client policy: a message rendered under the chat input
    /// (`chat_too_long`, kick banner, …).
    pub chat_error: Option<String>,
    /// Send-disabled cooldown end (rate_limited/chat_muted, retryAfter + pad).
    pub chat_retry_at: Option<Instant>,
    /// Human-readable prefix for the countdown line tied to `chat_retry_at`.
    pub chat_retry_label: Option<String>,
    /// `chat_kicked` / close 1008: automatic chat reconnect is suppressed
    /// until the user presses the manual reconnect button.
    pub chat_kicked: bool,
    pub ingest_reconnect_at: Option<Instant>,
    pub next_refresh: Instant,
    pub refresh_inflight: bool,
    /// Set once at startup when `streams.json` existed but did not parse; the
    /// damaged file is quarantined and this notice is toasted by `App::new`.
    pub startup_notice: Option<String>,
}

impl Default for StreamsState {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamsState {
    pub fn new() -> Self {
        // В12: no WASAPI/CoreAudio enumeration here. `StreamsState::new` runs
        // on the UI thread while `App` is built, and a synchronous device query
        // stalls the window. Sources are filled asynchronously via
        // `App::refresh_audio_sources` (scheduled from `after_library_loaded`).
        let mut state = Self {
            saved: Vec::new(),
            active_id: None,
            listening_id: None,
            control_id: None,
            info: None,
            chat: Vec::new(),
            connection: StreamConnection::Offline,
            listeners: 0,
            live: false,
            login_nick: None,
            user_token: None,
            user_tokens: HashMap::new(),
            login_error: None,
            last_error: None,
            busy: false,
            is_logging_in: false,
            is_broadcasting: false,
            is_capturing: false,
            is_switching_source: false,
            is_muted: false,
            is_monitoring: false,
            level: 0.0,
            bitrate_kbps: 0,
            sources: Vec::new(),
            selected_source_id: None,
            chat_tx: None,
            ingest_tx: None,
            ingest: std::sync::Arc::new(IngestSink::new()),
            chat_generation: 0,
            ingest_generation: 0,
            ingest_keepalive: Instant::now(),
            frames_dropped: 0,
            bytes_dropped: 0,
            last_bitrate_tick: Instant::now(),
            chat_reconnect_attempts: 0,
            chat_reconnect_at: None,
            chat_backoff_warned: false,
            chat_error: None,
            chat_retry_at: None,
            chat_retry_label: None,
            chat_kicked: false,
            ingest_reconnect_at: None,
            next_refresh: Instant::now() + Duration::from_secs(30),
            refresh_inflight: false,
            startup_notice: None,
        };
        state.load_saved();
        state
    }

    fn load_saved(&mut self) {
        let path = paths::streams_url();
        let Ok(data) = std::fs::read(&path) else {
            return;
        };
        match serde_json::from_slice::<Vec<SavedStream>>(&data) {
            Ok(list) => self.saved = list,
            Err(error) => {
                // К3: a corrupt file must not be silently overwritten on the
                // next persist — move it aside and continue empty.
                log::error!("failed to decode streams.json: {error}");
                let text = match crate::library::quarantine(&path) {
                    Some(moved) => format!(
                        "Список трансляций повреждён — копия сохранена как {}",
                        moved
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    ),
                    None => "Список трансляций повреждён, но копию создать не удалось".to_string(),
                };
                self.startup_notice = Some(text);
            }
        }
    }

    pub fn persist(&self) {
        if let Ok(data) = serde_json::to_vec_pretty(&self.saved) {
            let _ = crate::library::write_atomic(&paths::streams_url(), &data);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    paths::streams_url(),
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
    }

    pub fn control_stream(&self) -> Option<&SavedStream> {
        let id = self.control_id.as_ref()?;
        self.saved.iter().find(|s| &s.id == id)
    }

    pub fn current_stream(&self) -> Option<&SavedStream> {
        let id = self.active_id.as_ref().or(self.control_id.as_ref())?;
        self.saved.iter().find(|s| &s.id == id)
    }

    pub fn needs_login(&self) -> bool {
        self.active_id.is_some() && self.user_token.is_none()
    }

    pub fn is_own(&self, message: &StreamChatMessage) -> bool {
        if message.host {
            return self.active_id.is_none() && self.control_id.is_some();
        }
        self.login_nick.as_deref() == Some(message.nick.as_str())
    }

    pub fn upsert(&mut self, mut stream: SavedStream) {
        if let Some(existing) = self.saved.iter().find(|s| s.id == stream.id) {
            if stream.host_token.is_none() {
                stream.host_token = existing.host_token.clone();
            }
        }
        if let Some(index) = self.saved.iter().position(|s| s.id == stream.id) {
            self.saved[index] = stream;
        } else {
            self.saved.push(stream);
        }
        self.persist();
    }

    pub fn remove_saved(&mut self, id: &str) {
        self.saved.retain(|s| s.id != id);
        self.persist();
    }

    pub fn close_chat(&mut self) {
        self.chat_tx = None;
        self.chat_generation = self.chat_generation.wrapping_add(1);
        self.connection = StreamConnection::Offline;
        self.chat.clear();
        self.login_error = None;
        self.chat_reconnect_attempts = 0;
        self.chat_reconnect_at = None;
        self.chat_backoff_warned = false;
        // §2.2: banners/cooldown/kick state belong to the joined stream, a new
        // socket starts clean.
        self.chat_error = None;
        self.chat_retry_at = None;
        self.chat_retry_label = None;
        self.chat_kicked = false;
    }

    // -- Ingest ferry helpers (P5): keep `StreamsState` flags and the atomic
    // sink the encoder thread reads in lock-step. --

    /// Swaps in a freshly spawned ingest socket; the old one is superseded by
    /// generation, the sink follows the new sender immediately.
    pub fn attach_ingest(&mut self, sender: SocketSender) {
        self.ingest_tx = Some(sender.clone());
        self.ingest.attach(sender);
    }

    /// Drops the ingest socket from both the UI and the encoder side.
    pub fn clear_ingest(&mut self) {
        self.ingest_tx = None;
        self.ingest.detach();
    }

    pub fn set_broadcasting(&mut self, value: bool) {
        self.is_broadcasting = value;
        self.ingest.set_broadcasting(value);
    }

    pub fn set_muted(&mut self, value: bool) {
        self.is_muted = value;
        self.ingest.set_muted(value);
    }

    pub fn reset_ingest_stats(&mut self) {
        self.frames_dropped = 0;
        self.bytes_dropped = 0;
        self.ingest.reset_stats();
    }

    /// §2.2: applies the shared chat-error policy for a server code, whether
    /// it arrived as a WS `error` frame or a REST failure.
    pub fn apply_chat_policy(&mut self, code: &str, retry_after: Option<u64>) {
        let retry_ms = retry_after.unwrap_or(5_000);
        match code {
            "chat_too_long" => {
                self.chat_error = Some(format!(
                    "Сообщение длиннее {CHAT_MAX_CHARS} символов — сократите его"
                ));
                self.chat_retry_at = None;
                self.chat_retry_label = None;
            }
            "rate_limited" => {
                self.chat_retry_at =
                    Some(Instant::now() + Duration::from_millis(retry_ms) + CHAT_COOLDOWN_PAD);
                self.chat_retry_label = Some("Слишком часто".to_string());
                self.chat_error = None;
            }
            "chat_muted" => {
                self.chat_retry_at =
                    Some(Instant::now() + Duration::from_millis(retry_ms) + CHAT_COOLDOWN_PAD);
                self.chat_retry_label = Some("Вы не можете писать в чат ещё".to_string());
                self.chat_error = None;
            }
            "chat_kicked" => {
                self.chat_kicked = true;
                self.chat_error =
                    Some("Временный бан за спам: чат отключён, переподключение вручную".into());
                self.chat_retry_at = None;
                self.chat_retry_label = None;
            }
            _ => {}
        }
    }

    pub fn append_chat(&mut self, message: StreamChatMessage) {
        if self.chat.iter().any(|m| m.id == message.id) {
            return;
        }
        self.chat.push(message);
        if self.chat.len() > 400 {
            let overflow = self.chat.len() - 400;
            self.chat.drain(0..overflow);
        }
    }
}

// ---------------------------------------------------------------------------
// REST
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
        AppError::new(format!(
            "Сервер недоступен: {}",
            network_error(&error).message
        ))
    })?;
    let status = response.status();
    // §2.2: `Retry-After` is seconds on REST (WS frames carry milliseconds).
    // Read the headers before `bytes()` consumes the response.
    let retry_after_ms = response_retry_after_ms(response.headers());
    let bytes = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let code = value.get("error").and_then(|v| v.as_str()).unwrap_or("");
        let message = value
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let status_code = status.as_u16();
        // §2.2: the chat policy errors are surfaced as classified codes so the
        // UI applies the same cooldown/banner behaviour as on the WS path.
        if matches!(
            code,
            "chat_too_long" | "rate_limited" | "chat_muted" | "chat_kicked"
        ) {
            let message = message.unwrap_or_else(|| format!("Чат отклонил сообщение ({code})"));
            return Err(AppError::with_status(message, status_code, false)
                .with_code(code, Some(retry_after_ms.unwrap_or(5_000))));
        }
        if status_code == 404 {
            // Match rooms.rs: expose the code so callers branch on
            // `http_status == Some(404)` instead of substring-matching the
            // Russian text (М4).
            return Err(AppError::with_status(
                "Трансляция не найдена или уже завершилась",
                404,
                false,
            ));
        }
        if status_code == 409 || code == "nick_taken" {
            return Err(AppError::new("Этот ник уже занят — выберите другой"));
        }
        if code == "login_required" {
            return Err(AppError::new("Сначала войдите в чат"));
        }
        if status_code == 403 {
            return Err(AppError::new(
                "Недостаточно прав: трансляцией управляет только её автор",
            ));
        }
        if status_code == 429 {
            return Err(AppError::new("Слишком много запросов — попробуйте позже"));
        }
        return Err(AppError::new(
            message.unwrap_or_else(|| format!("Ошибка сервера (HTTP {status_code})")),
        ));
    }
    if bytes.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Parses a REST `Retry-After` header (seconds) into milliseconds. The
/// HTTP-date form is clamped to a polite 5 s instead of trusting the local
/// clock; missing/garbage values yield `None`.
fn response_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    match value.trim().parse::<u64>() {
        Ok(seconds) => Some(seconds.saturating_mul(1000)),
        Err(_) => Some(5_000),
    }
}

/// Pure form of [`response_retry_after_ms`] for tests.
#[cfg(test)]
fn retry_after_header_to_ms(raw: &str) -> Option<u64> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_str(raw).ok()?,
    );
    response_retry_after_ms(&headers)
}

pub fn server_base(raw: &str) -> Result<String, AppError> {
    crate::util::ServerAddress::normalize_server(raw).ok_or_else(|| {
        AppError::new(
            "Сервер должен использовать https://… (http:// разрешён только для локальных адресов). Пример: https://soundlink.example.com",
        )
    })
}

pub async fn probe_server(net: &Net, raw: &str) -> Result<Value, AppError> {
    let base = server_base(raw)?;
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

pub async fn create_stream(
    net: &Net,
    server_raw: &str,
    name: &str,
) -> Result<SavedStream, AppError> {
    let server = server_base(server_raw)?;
    let response = rest(
        net,
        "POST",
        &server,
        "/api/v1/streams",
        None,
        Some(json!({"name": if name.trim().is_empty() { "Трансляция" } else { name.trim() }})),
        Some(Duration::from_secs(15)),
    )
    .await?;
    let stream: StreamPublic = serde_json::from_value(
        response
            .get("stream")
            .cloned()
            .ok_or_else(|| AppError::new("Сервер вернул неожиданный ответ"))?,
    )
    .map_err(|_| AppError::new("Сервер вернул неожиданный ответ"))?;
    let host_token = response
        .get("hostToken")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::new("Сервер вернул неожиданный ответ"))?;
    let share = response
        .get("shareURL")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::new("Сервер вернул неожиданный ответ"))?;
    Ok(SavedStream {
        id: stream.id,
        name: stream.name,
        server_url: server,
        share_url: share,
        host_token: Some(host_token),
        added_at: crate::model::now(),
        last_joined_at: Some(crate::model::now()),
    })
}

pub async fn join_stream(
    net: &Net,
    link: &StreamLink,
    existing: &[SavedStream],
) -> Result<(SavedStream, StreamPublic, String, Option<String>), AppError> {
    let guest = link
        .guest_token
        .clone()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| AppError::new("Трансляция не найдена или уже завершилась"))?;
    let response = rest(
        net,
        "GET",
        &link.server_url,
        &format!("/api/v1/streams/{}", link.stream_id),
        Some(&guest),
        None,
        Some(Duration::from_secs(10)),
    )
    .await?;
    let stream: StreamPublic = serde_json::from_value(
        response
            .get("stream")
            .cloned()
            .ok_or_else(|| AppError::new("Неожиданный ответ сервера"))?,
    )
    .map_err(|_| AppError::new("Неожиданный ответ сервера"))?;
    let role = response
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("guest")
        .to_string();
    let nick = response
        .get("nick")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut saved = SavedStream {
        id: stream.id.clone(),
        name: stream.name.clone(),
        server_url: link.server_url.clone(),
        share_url: link.share_url(),
        host_token: if role == "host" { Some(guest) } else { None },
        added_at: crate::model::now(),
        last_joined_at: Some(crate::model::now()),
    };
    if let Some(existing) = existing.iter().find(|s| s.id == stream.id) {
        if saved.host_token.is_none() {
            saved.host_token = existing.host_token.clone();
        }
        if existing.is_host() {
            saved.name = existing.name.clone();
        }
    }
    Ok((saved, stream, role, nick))
}

pub async fn stop_stream(net: &Net, stream: &SavedStream) -> Result<(), AppError> {
    let Some(token) = stream.host_token.as_ref().filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    match rest(
        net,
        "DELETE",
        &stream.base(),
        &format!("/api/v1/streams/{}", stream.id),
        Some(token),
        None,
        Some(Duration::from_secs(10)),
    )
    .await
    {
        Ok(_) => Ok(()),
        // A 404 means the server already dropped the stream; deleting is
        // effectively done (М4: status, not text).
        Err(error) if error.http_status == Some(404) => Ok(()),
        Err(error) => Err(error),
    }
}

pub async fn fetch_stream(net: &Net, stream: &SavedStream) -> Result<StreamPublic, AppError> {
    let token = stream
        .host_token
        .clone()
        .unwrap_or_else(|| stream.guest_token());
    let response = rest(
        net,
        "GET",
        &stream.base(),
        &format!("/api/v1/streams/{}", stream.id),
        Some(&token),
        None,
        Some(Duration::from_secs(10)),
    )
    .await?;
    serde_json::from_value(
        response
            .get("stream")
            .cloned()
            .ok_or_else(|| AppError::new("Неожиданный ответ сервера"))?,
    )
    .map_err(|_| AppError::new("Неожиданный ответ сервера"))
}

pub struct StreamTicket {
    pub url: String,
    pub live: bool,
    pub audio: bool,
}

pub async fn fetch_ticket(
    net: &Net,
    stream: &SavedStream,
    token: Option<&str>,
) -> Result<StreamTicket, AppError> {
    let token = token
        .map(|t| t.to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| stream.host_token.clone())
        .unwrap_or_else(|| stream.guest_token());
    let response = rest(
        net,
        "GET",
        &stream.base(),
        &format!("/api/v1/streams/{}/ticket", stream.id),
        Some(&token),
        None,
        None,
    )
    .await?;
    let live = response
        .get("live")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let audio = response
        .get("audio")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let url = response
        .get("url")
        .and_then(|v| v.as_str())
        .map(|path| format!("{}{path}", stream.base()))
        .ok_or_else(|| AppError::new("Сервер вернул неожиданный ответ"))?;
    Ok(StreamTicket { url, live, audio })
}

pub async fn login(
    net: &Net,
    stream: &SavedStream,
    nick: &str,
) -> Result<(String, String), AppError> {
    let response = rest(
        net,
        "POST",
        &stream.base(),
        &format!("/api/v1/streams/{}/login", stream.id),
        Some(&stream.guest_token()),
        Some(json!({"nick": nick})),
        None,
    )
    .await?;
    let token = response
        .get("token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::new("Неожиданный ответ сервера"))?;
    let claimed = response
        .get("nick")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::new("Неожиданный ответ сервера"))?;
    Ok((token, claimed))
}

pub async fn send_chat_rest(
    net: &Net,
    stream: &SavedStream,
    token: &str,
    text: &str,
) -> Result<StreamChatMessage, AppError> {
    let response = rest(
        net,
        "POST",
        &stream.base(),
        &format!("/api/v1/streams/{}/chat", stream.id),
        Some(token),
        Some(json!({"text": text})),
        None,
    )
    .await?;
    serde_json::from_value(
        response
            .get("message")
            .cloned()
            .ok_or_else(|| AppError::new("Неожиданный ответ сервера"))?,
    )
    .map_err(|_| AppError::new("Неожиданный ответ сервера"))
}

pub async fn delete_chat_message(
    net: &Net,
    stream: &SavedStream,
    message_id: &str,
) -> Result<(), AppError> {
    let token = stream
        .host_token
        .clone()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| AppError::new("Недостаточно прав"))?;
    rest(
        net,
        "DELETE",
        &stream.base(),
        &format!("/api/v1/streams/{}/chat/{}", stream.id, message_id),
        Some(&token),
        None,
        None,
    )
    .await
    .map(|_| ())
}

// ---------------------------------------------------------------------------
// WebSockets
// ---------------------------------------------------------------------------

/// Spawns a chat or ingest socket. Outgoing messages are bounded so a slow
/// uplink drops ADTS frames instead of growing minutes of latency.
pub fn spawn_socket(
    net: &Net,
    stream: &SavedStream,
    mode: SocketMode,
    generation: u64,
) -> SocketSender {
    let (tx, mut rx) = mpsc::channel::<SocketOut>(512);
    let net_clone = net.clone();
    let base = stream.base();
    let stream_id = stream.id.clone();
    let token = match mode {
        SocketMode::Chat => stream
            .host_token
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| stream.guest_token()),
        SocketMode::Ingest => stream.host_token.clone().unwrap_or_default(),
    };
    let net_task = net.clone();
    net.spawn(async move {
            let _net = net_task;
        let path = match mode {
            SocketMode::Chat => format!("/api/v1/streams/{stream_id}/ws"),
            SocketMode::Ingest => format!("/api/v1/streams/{stream_id}/ingest"),
        };
        let url = format!("{base}{path}")
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let mut request = match url.as_str().into_client_request() {
            Ok(request) => request,
            Err(_) => {
                notify_state(&net_clone, generation, mode, false, Some("Некорректный адрес сервера".into()), None);
                return;
            }
        };
        if !token.is_empty() {
            if let Ok(value) = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&format!("Bearer {token}")) {
                request.headers_mut().insert(
                    tokio_tungstenite::tungstenite::http::header::AUTHORIZATION,
                    value,
                );
            }
        }
        let connect = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(request)).await;
        let (mut socket, _) = match connect {
            Ok(Ok(pair)) => pair,
            Ok(Err(_)) => {
                notify_state(&net_clone, generation, mode, false, Some("Нет связи с сервером".into()), None);
                return;
            }
            Err(_) => {
                notify_state(&net_clone, generation, mode, false, Some("Сервер не отвечает".into()), None);
                return;
            }
        };
        notify_state(&net_clone, generation, mode, true, None, None);
        // P5 §2.2: the server kicks spam-flooded chat connections with close
        // code 1008; the app must tell that apart from a plain network drop
        // (which keeps the existing backoff reconnect).
        let mut close_code: Option<u16> = None;
        loop {
            tokio::select! {
                message = socket.next() => {
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                                dispatch_socket_json(&net_clone, generation, mode, &stream_id, value);
                            }
                        }
                        Some(Ok(Message::Binary(bytes))) => {
                            // Servers may answer with JSON in binary frames;
                            // mirror the text handling for both modes.
                            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                                dispatch_socket_json(&net_clone, generation, mode, &stream_id, value);
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = socket.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(frame))) => {
                            close_code = frame.map(|frame| u16::from(frame.code));
                            break;
                        }
                        None => break,
                        Some(Err(_)) => break,
                        _ => {}
                    }
                }
                outgoing = rx.recv() => {
                    match outgoing {
                        Some(SocketOut::Text(value)) => {
                            if socket.send(Message::Text(value.to_string())).await.is_err() {
                                break;
                            }
                        }
                        Some(SocketOut::Binary(data)) => {
                            if socket.send(Message::Binary(data)).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        }
        let _ = socket.close(None).await;
        notify_state(&net_clone, generation, mode, false, None, close_code);
    });
    SocketSender { tx }
}

/// Routes a server JSON payload to the mode-specific handler on the UI
/// thread. Chat frames go to `chat_socket_message`; ingest frames carry
/// server-side error/status/ended events for the broadcaster and go to
/// `ingest_socket_message`.
fn dispatch_socket_json(
    net: &Net,
    generation: u64,
    mode: SocketMode,
    stream_id: &str,
    value: Value,
) {
    let stream_id = stream_id.to_string();
    net.ui(move |app| match mode {
        SocketMode::Chat => app.chat_socket_message(generation, &stream_id, value),
        SocketMode::Ingest => app.ingest_socket_message(generation, &stream_id, value),
    });
}

fn notify_state(
    net: &Net,
    generation: u64,
    mode: SocketMode,
    connected: bool,
    reason: Option<String>,
    close_code: Option<u16>,
) {
    let net = net.clone();
    net.ui(move |app| app.stream_socket_state(generation, mode, connected, reason, close_code));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nick_clamp_matches_server_rune_limit() {
        assert_eq!(NICK_MAX_CHARS, 15);
        assert_eq!(clamped_nick("короткий"), "короткий");
        let exact = "а".repeat(15);
        assert_eq!(clamped_nick(&exact), exact);
        let long = "😀".repeat(20);
        let clamped = clamped_nick(&long);
        assert_eq!(clamped.chars().count(), 15);
        assert_eq!(clamped, "😀".repeat(15));
    }

    #[test]
    fn retry_after_header_parses_seconds() {
        assert_eq!(retry_after_header_to_ms("3"), Some(3_000));
        assert_eq!(retry_after_header_to_ms(" 12 "), Some(12_000));
        // HTTP-date form: clamped politely rather than trusting the clock.
        assert_eq!(
            retry_after_header_to_ms("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(5_000)
        );
        assert_eq!(retry_after_header_to_ms(""), Some(5_000));
    }

    #[test]
    fn chat_policy_cooldown_pads_server_retry_after() {
        let mut state = StreamsState::new();
        state.apply_chat_policy("rate_limited", Some(1_200));
        let until = state.chat_retry_at.expect("cooldown armed");
        let remaining = until.saturating_duration_since(Instant::now());
        // 1200 ms from the server + 500 ms pad, minus test-execution slack.
        assert!(
            remaining > Duration::from_millis(1_600) && remaining <= Duration::from_millis(1_750),
            "unexpected cooldown {remaining:?}"
        );
        assert!(!state.chat_kicked);
        assert!(state.chat_error.is_none());
        assert!(state.chat_retry_label.is_some());
    }

    #[test]
    fn chat_policy_kick_suppresses_reconnect_state() {
        let mut state = StreamsState::new();
        state.apply_chat_policy("chat_kicked", None);
        assert!(state.chat_kicked);
        assert!(state.chat_error.is_some());
        assert!(state.chat_retry_at.is_none());
        // `close_chat` (stream leave / manual reconnect path) clears it.
        state.close_chat();
        assert!(!state.chat_kicked);
        assert!(state.chat_error.is_none());
    }

    #[test]
    fn chat_policy_too_long_needs_no_cooldown() {
        let mut state = StreamsState::new();
        state.apply_chat_policy("chat_too_long", Some(999_999));
        assert!(state.chat_retry_at.is_none());
        assert!(state.chat_error.is_some());
    }

    #[test]
    fn ingest_sink_gate_and_drop_accounting_match_the_old_ferry() {
        // Mirrors the removed `CaptureEvent::Data` path on `App`:
        // not broadcasting or muted ⇒ silent skip; attached queue full ⇒
        // counted as a dropped frame; detached ⇒ nothing.
        let sink = IngestSink::new();
        sink.push_frame(b"abcd");
        assert_eq!(sink.frames_dropped(), 0);
        assert_eq!(sink.take_bytes_sent(), 0);

        // A sender whose receiver was dropped fails `try_send` ⇒ the frame is
        // counted like a full bounded queue would (same policy path).
        let (tx, rx) = mpsc::channel::<SocketOut>(512);
        drop(rx);
        sink.attach(SocketSender { tx });
        sink.set_broadcasting(true);
        sink.push_frame(b"abcd");
        assert_eq!(sink.frames_dropped(), 1);
        assert_eq!(sink.bytes_dropped(), 4);

        sink.set_muted(true);
        sink.push_frame(b"ef");
        assert_eq!(
            sink.frames_dropped(),
            1,
            "muted frames are skipped, not counted"
        );

        sink.set_muted(false);
        sink.detach();
        sink.push_frame(b"ef");
        assert_eq!(sink.frames_dropped(), 1, "detached sink is inert");
    }

    #[test]
    fn ingest_sink_counts_accepted_bytes() {
        let sink = IngestSink::new();
        let (tx, rx) = mpsc::channel::<SocketOut>(512);
        sink.attach(SocketSender { tx });
        sink.set_broadcasting(true);
        sink.push_frame(b"12345");
        assert_eq!(sink.take_bytes_sent(), 5);
        assert_eq!(sink.frames_dropped(), 0);
        drop(rx);
    }
}
