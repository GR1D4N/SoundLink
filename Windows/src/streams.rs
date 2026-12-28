//! Live streams (STREAM'S): saved invites, chat socket, broadcaster ingest,
//! listener playback tickets and the background refresh loop.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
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
    pub chat_generation: u64,
    pub ingest_generation: u64,
    pub ingest_keepalive: Instant,
    pub bytes_sent: u64,
    pub frames_dropped: u64,
    pub bytes_dropped: u64,
    pub last_bitrate_tick: Instant,
    pub chat_reconnect_attempts: u32,
    pub chat_reconnect_at: Option<Instant>,
    pub chat_backoff_warned: bool,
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
            chat_generation: 0,
            ingest_generation: 0,
            ingest_keepalive: Instant::now(),
            bytes_sent: 0,
            frames_dropped: 0,
            bytes_dropped: 0,
            last_bitrate_tick: Instant::now(),
            chat_reconnect_attempts: 0,
            chat_reconnect_at: None,
            chat_backoff_warned: false,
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
    let bytes = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let code = value.get("error").and_then(|v| v.as_str()).unwrap_or("");
        let message = value
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let status_code = status.as_u16();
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
                notify_state(&net_clone, generation, mode, false, Some("Некорректный адрес сервера".into()));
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
                notify_state(&net_clone, generation, mode, false, Some("Нет связи с сервером".into()));
                return;
            }
            Err(_) => {
                notify_state(&net_clone, generation, mode, false, Some("Сервер не отвечает".into()));
                return;
            }
        };
        notify_state(&net_clone, generation, mode, true, None);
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
                        Some(Ok(Message::Close(_))) | None => break,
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
        notify_state(&net_clone, generation, mode, false, None);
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
) {
    let net = net.clone();
    net.ui(move |app| app.stream_socket_state(generation, mode, connected, reason));
}
