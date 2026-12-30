//! Live-stream actions: creation, capture, ingest/chat sockets, listener
//! playback, login and the background refresh loop.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{App, Sheet};
use crate::links::StreamLink;
use crate::model::{SavedStream, StreamChatMessage, StreamPublic};
use crate::services::capture::CaptureEvent;
use crate::streams::{self, SocketMode, StreamConnection};

impl App {
    // -----------------------------------------------------------------------
    // Join / open
    // -----------------------------------------------------------------------

    pub fn join_stream_link(&mut self, link: StreamLink, _raw: String) {
        self.streams.busy = true;
        let net = self.net.clone();
        let existing = self.streams.saved.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::join_stream(&net, &link, &existing).await;
            net.ui(move |app| {
                app.streams.busy = false;
                match result {
                    Ok((saved, stream, role, nick)) => {
                        let stream_name = saved.name.clone();
                        app.streams.upsert(saved.clone());
                        if saved.is_host() {
                            app.open_stream_control(saved.clone());
                        } else {
                            app.activate_listener(saved, Some(stream), &role, nick);
                        }
                        app.show_toast(format!("Трансляция «{stream_name}» подключена"), false);
                    }
                    Err(error) => {
                        if link.universal {
                            // `RoomLink::parse` deliberately no longer guesses from
                            // the `/j/` form; reuse the already validated identity.
                            app.join_room_link(crate::links::RoomLink {
                                server_url: link.server_url.clone(),
                                room_id: link.stream_id.clone(),
                                guest_token: link.guest_token.clone(),
                            });
                            return;
                        }
                        app.show_toast(error.message, true);
                    }
                }
            });
        });
    }

    pub fn open_stream_sidebar(&mut self, saved: SavedStream) {
        if saved.is_host() {
            self.open_stream_control(saved);
            return;
        }
        let net = self.net.clone();
        let saved_clone = saved.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::fetch_stream(&net, &saved_clone).await;
            net.ui(move |app| match result {
                Ok(info) => app.activate_listener(saved_clone, Some(info), "guest", None),
                Err(error) => app.show_toast(error.message, true),
            });
        });
    }

    fn activate_listener(
        &mut self,
        saved: SavedStream,
        info: Option<StreamPublic>,
        role: &str,
        nick: Option<String>,
    ) {
        if let Some(info) = info {
            self.streams.info = Some(info);
        }
        self.streams.active_id = Some(saved.id.clone());
        self.streams.listening_id = Some(saved.id.clone());
        self.streams.live = self.streams.info.as_ref().map(|i| i.live).unwrap_or(false);
        self.streams.listeners = self.streams.info.as_ref().map(|i| i.listeners).unwrap_or(0);
        self.streams.login_error = None;
        if let Some((token, cached_nick)) = self.streams.user_tokens.get(&saved.id).cloned() {
            self.streams.user_token = Some(token);
            self.streams.login_nick = Some(cached_nick);
        } else {
            self.streams.user_token = None;
            self.streams.login_nick = if role == "user" { nick } else { None };
        }
        self.streams.chat.clear();
        if self.streams.user_token.is_none() {
            self.ui.nick_focus = true;
        }
        self.connect_chat(&saved);
        if self.streams.live {
            self.start_listening(true);
        }
        self.open_stream(Some(saved.id));
    }

    pub fn open_stream_control(&mut self, saved: SavedStream) {
        if saved.host_token.is_none() {
            return;
        }
        if let Some(previous) = self.streams.control_id.clone() {
            if previous != saved.id {
                self.stop_broadcast(Some(previous));
            }
        }
        self.leave_stream_active();
        let net = self.net.clone();
        let saved_clone = saved.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::fetch_stream(&net, &saved_clone).await;
            net.ui(move |app| match result {
                Ok(info) => {
                    app.streams.info = Some(info.clone());
                    app.streams.live = info.live;
                    app.streams.listeners = info.listeners;
                    app.streams.active_id = None;
                    app.streams.control_id = Some(saved_clone.id.clone());
                    app.ui.sheet = Sheet::StreamControl(saved_clone.id.clone());
                    app.connect_chat(&saved_clone);
                    if !app.streams.is_broadcasting {
                        app.refresh_audio_sources();
                        let source = app.streams.selected_source_id.clone();
                        app.start_broadcasting(&saved_clone, source);
                    }
                }
                Err(error) => {
                    // М4: the 404 marker arrives as an HTTP status from
                    // `streams::rest`, not as a substring of the message.
                    if error.http_status == Some(404) {
                        app.streams.remove_saved(&saved_clone.id);
                        app.show_toast("Трансляция уже завершена", true);
                    } else {
                        app.show_toast(error.message, true);
                    }
                }
            });
        });
    }

    /// Listener leaves the broadcast he was following. The chat/view belong to
    /// that stream, so the content area falls back to the library
    /// ("ALL TRACK’S") instead of keeping an orphaned `stream_view` open.
    pub fn leave_stream_active(&mut self) {
        if self.streams.listening_id.is_none() && self.streams.active_id.is_none() {
            return;
        }
        self.streams.listening_id = None;
        self.streams.active_id = None;
        self.exit_live_mode();
        self.streams.close_chat();
        self.open_stream(None);
        self.ui.scroll_content_top = true;
    }

    pub fn forget_stream(&mut self, saved: SavedStream) {
        if saved.is_host() {
            self.stop_broadcast(Some(saved.id.clone()));
            return;
        }
        if self.streams.active_id.as_deref() == Some(saved.id.as_str())
            || self.streams.listening_id.as_deref() == Some(saved.id.as_str())
        {
            self.leave_stream_active();
        }
        // The row may have been open without being the active listener any more;
        // deleting it must still drop out of the stream view back to the library.
        if self.selected_stream.as_deref() == Some(saved.id.as_str()) {
            self.open_stream(None);
            self.ui.scroll_content_top = true;
        }
        self.streams.remove_saved(&saved.id);
    }

    pub fn copy_stream_invite(&mut self, ctx: &egui::Context) {
        if let Some(stream) = self.streams.current_stream() {
            ctx.copy_text(stream.share_url.clone());
        }
    }

    // -----------------------------------------------------------------------
    // Create / broadcast control
    // -----------------------------------------------------------------------

    pub fn probe_stream_server(&mut self) {
        let server = self.ui.stream_form.server.clone();
        self.ui.stream_form.server_checking = true;
        self.ui.stream_form.server_status = None;
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::probe_server(&net, &server).await;
            net.ui(move |app| {
                app.ui.stream_form.server_checking = false;
                app.ui.stream_form.server_status = Some(match result {
                    Ok(info) => super::ServerStatus {
                        text: format!(
                            "OK: {} v{}",
                            info.get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("SoundLink Server"),
                            info.get("version").and_then(|v| v.as_str()).unwrap_or("?")
                        ),
                        success: true,
                    },
                    Err(error) => super::ServerStatus {
                        text: error.message,
                        success: false,
                    },
                });
            });
        });
    }

    pub fn start_new_stream(&mut self) {
        let form = &self.ui.stream_form;
        if form.creating || form.name.trim().is_empty() || form.server.trim().is_empty() {
            return;
        }
        let server = form.server.clone();
        let name = form.name.clone();
        let source = form.source_id.clone();
        self.ui.stream_form.creating = true;
        self.ui.stream_form.error = None;
        self.leave_stream_active();

        if self.streams.sources.is_empty() {
            self.refresh_audio_sources();
        }
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::create_stream(&net, &server, &name).await;
            net.ui(move |app| {
                app.ui.stream_form.creating = false;
                match result {
                    Ok(saved) => {
                        app.streams.upsert(saved.clone());
                        app.streams.info = Some(StreamPublic {
                            id: saved.id.clone(),
                            name: saved.name.clone(),
                            created_at: None,
                            live: false,
                            listeners: 0,
                        });
                        app.streams.control_id = Some(saved.id.clone());
                        app.streams.active_id = None;
                        app.streams.live = true;
                        app.streams.selected_source_id = source
                            .clone()
                            .or_else(|| app.streams.sources.first().map(|s| s.id.clone()));
                        app.connect_chat(&saved);
                        app.start_broadcasting(&saved, source);
                        app.ui.sheet = Sheet::StreamControl(saved.id.clone());
                        app.show_toast(format!("Трансляция «{}» началась", saved.name), false);
                    }
                    Err(error) => {
                        app.ui.stream_form.error = Some(error.message);
                    }
                }
            });
        });
    }

    /// Enumerates audio inputs off the UI thread. CoreAudio device queries
    /// serialize against stream start/stop inside the HAL; calling them
    /// synchronously from the UI thread could freeze the window whenever the
    /// room/stream cycle rebuilt audio sessions. Results arrive via a Ui job.
    pub fn refresh_audio_sources(&mut self) {
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let sources = tokio::task::spawn_blocking(crate::services::capture::available_sources)
                .await
                .unwrap_or_default();
            net.ui(move |app| {
                app.streams.sources = sources;
                let valid = app
                    .streams
                    .selected_source_id
                    .as_ref()
                    .map(|id| app.streams.sources.iter().any(|s| &s.id == id))
                    .unwrap_or(false);
                if !valid {
                    app.streams.selected_source_id =
                        app.streams.sources.first().map(|s| s.id.clone());
                }
                if app.ui.stream_form.source_id.is_none() {
                    app.ui.stream_form.source_id = app.streams.selected_source_id.clone();
                }
            });
        });
    }

    fn start_broadcasting(&mut self, saved: &SavedStream, source_id: Option<String>) {
        if saved.host_token.is_none() {
            self.show_toast(
                "Недостаточно прав: трансляцией управляет только её автор",
                true,
            );
            return;
        }
        if self.streams.sources.is_empty() {
            self.refresh_audio_sources();
        }
        let source = source_id.or_else(|| self.streams.selected_source_id.clone());
        if source.is_none() {
            self.streams.selected_source_id = self.streams.sources.first().map(|s| s.id.clone());
        }
        // P5: mute/broadcasting gates and the byte/drop counters moved into
        // the atomic `IngestSink` the encoder thread reads directly.
        self.streams.set_muted(false);
        self.streams.reset_ingest_stats();
        self.streams.bitrate_kbps = 0;
        self.streams.is_switching_source = true;
        self.streams.is_capturing = false;
        let monitor = self.streams.is_monitoring;
        self.capture.start(source.clone(), monitor);
        self.connect_ingest(saved);
    }

    fn connect_ingest(&mut self, saved: &SavedStream) {
        self.streams.ingest_generation = self.streams.ingest_generation.wrapping_add(1);
        let generation = self.streams.ingest_generation;
        let sender = streams::spawn_socket(&self.net, saved, SocketMode::Ingest, generation);
        // The encoder thread gets the same bounded queue the UI used to pump
        // frames into; the UI keeps its clone only for text (`keepalive`,
        // `reset`) messages.
        self.streams.attach_ingest(sender);
        self.streams.set_broadcasting(false);
        self.streams.ingest_reconnect_at = None;
    }

    pub fn stop_broadcast(&mut self, id: Option<String>) {
        let Some(stream_id) = id.or_else(|| self.streams.control_id.clone()) else {
            return;
        };
        let Some(saved) = self
            .streams
            .saved
            .iter()
            .find(|s| s.id == stream_id)
            .cloned()
        else {
            return;
        };
        let owns_broadcast = self.streams.control_id.as_deref() == Some(stream_id.as_str());
        if owns_broadcast {
            self.capture.stop();
            self.capture.set_monitoring(false);
            self.streams.is_monitoring = false;
            self.streams.is_capturing = false;
            self.streams.is_switching_source = false;
            // P5: clear the ingest sender on the UI side and detach it from
            // the encoder sink in one step; stale encoder frames (there are
            // none after the join in `Session::drop`, but a racing last frame
            // is harmless) are counted as drops, never sent.
            self.streams.clear_ingest();
            self.streams.ingest_generation = self.streams.ingest_generation.wrapping_add(1);
            self.streams.ingest_reconnect_at = None;
            self.streams.set_broadcasting(false);
            self.streams.set_muted(false);
            self.streams.level = 0.0;
            self.streams.bitrate_kbps = 0;
            self.streams.reset_ingest_stats();
            if self.streams.active_id.is_none() {
                self.streams.close_chat();
            }
        }
        self.streams.remove_saved(&stream_id);
        if self.streams.control_id.as_deref() == Some(stream_id.as_str()) {
            self.streams.control_id = None;
            self.ui.sheet = Sheet::None;
        }
        if self.streams.active_id.as_deref() == Some(stream_id.as_str()) {
            self.streams.active_id = None;
            self.streams.listening_id = None;
            self.exit_live_mode();
            self.open_stream(None);
        }
        if self.streams.active_id.is_none() && self.streams.control_id.is_none() {
            self.streams.close_chat();
            self.streams.info = None;
            self.streams.chat.clear();
            self.streams.live = false;
        }

        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::stop_stream(&net, &saved).await;
            net.ui(move |app| match result {
                Ok(()) => app.show_toast("Трансляция завершена, комната удалена", false),
                Err(error) => app.show_toast(
                    format!(
                        "Трансляция завершена локально, сервер вернул ошибку: {}",
                        error.message
                    ),
                    true,
                ),
            });
        });
    }

    pub fn toggle_stream_mute(&mut self) {
        self.streams.set_muted(!self.streams.is_muted);
    }

    pub fn toggle_stream_monitoring(&mut self) {
        if !self.streams.is_capturing {
            return;
        }
        self.streams.is_monitoring = !self.streams.is_monitoring;
        // Rebuild the capture session so the monitoring output stream is created
        // on demand (and released when monitoring is turned off).
        if let Some(source) = self.streams.selected_source_id.clone() {
            self.streams.is_switching_source = true;
            self.capture.start(Some(source), self.streams.is_monitoring);
        }
    }

    pub fn change_capture_source(&mut self, id: String) {
        if self.streams.selected_source_id.as_deref() == Some(id.as_str())
            && self.capture.is_running()
        {
            return;
        }
        self.streams.selected_source_id = Some(id.clone());
        if self.streams.control_id.is_none() {
            return;
        }
        // Reset tail: the ingest-side decoder is told to discard its history,
        // and the capture restart rebuilds the ring + FIR/resampler state
        // (`capture_thread` drops the old `Session`, joining its encoder
        // thread before the new session starts — P5).
        if let Some(sender) = &self.streams.ingest_tx {
            sender.text(json!({"type": "reset"}));
        }
        self.streams.is_capturing = false;
        self.streams.is_switching_source = true;
        self.streams.level = 0.0;
        let monitor = self.streams.is_monitoring;
        self.capture.start(Some(id), monitor);
    }

    pub fn handle_capture_event(&mut self, event: CaptureEvent) {
        match event {
            CaptureEvent::Started => {
                self.streams.is_capturing = true;
                self.streams.is_switching_source = false;
            }
            CaptureEvent::Level(level) => {
                self.streams.level = level as f64;
            }
            CaptureEvent::Error(message) => {
                self.streams.is_capturing = false;
                self.streams.is_switching_source = false;
                if self.streams.control_id.is_some() {
                    self.streams.last_error = Some(message.clone());
                    self.show_toast(message, true);
                }
            }
            CaptureEvent::Stopped => {
                self.streams.is_capturing = false;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Chat
    // -----------------------------------------------------------------------

    fn connect_chat(&mut self, saved: &SavedStream) {
        // §2.2: every `connect_chat` call is user-initiated (join, login,
        // manual reconnect) — the suppressed auto-reconnect never reaches it
        // while kicked — so a fresh socket clears the kick state and notices.
        self.streams.chat_kicked = false;
        self.streams.chat_error = None;
        self.streams.chat_generation = self.streams.chat_generation.wrapping_add(1);
        let generation = self.streams.chat_generation;
        let socket_token = if saved.is_host() && self.streams.active_id.is_none() {
            saved.host_token.clone().unwrap_or_default()
        } else {
            self.streams
                .user_token
                .clone()
                .unwrap_or_else(|| saved.guest_token())
        };
        let saved_for_socket = SavedStream {
            host_token: if socket_token.is_empty() {
                None
            } else {
                Some(socket_token.clone())
            },
            ..saved.clone()
        };
        let sender =
            streams::spawn_socket(&self.net, &saved_for_socket, SocketMode::Chat, generation);
        self.streams.chat_tx = Some(sender);
        self.streams.connection = StreamConnection::Connecting;
        self.streams.chat_reconnect_at = None;
    }

    pub fn stream_socket_state(
        &mut self,
        generation: u64,
        mode: SocketMode,
        connected: bool,
        reason: Option<String>,
        close_code: Option<u16>,
    ) {
        match mode {
            SocketMode::Chat => {
                if generation != self.streams.chat_generation {
                    return;
                }
                if connected {
                    self.streams.connection = StreamConnection::Online;
                    self.streams.chat_reconnect_attempts = 0;
                    self.streams.chat_reconnect_at = None;
                    self.streams.chat_backoff_warned = false;
                    // A live socket makes stale notices/cooldowns moot.
                    self.streams.chat_error = None;
                    self.streams.chat_retry_at = None;
                    self.streams.chat_retry_label = None;
                } else {
                    self.streams.connection = StreamConnection::Offline;
                    self.streams.chat_tx = None;
                    // §2.2: close 1008 (`chat_spam`) is a policy kick, not a
                    // network drop — no automatic reconnect until the user
                    // asks; the banner states it.
                    if close_code == Some(crate::streams::CHAT_KICK_CLOSE)
                        || self.streams.chat_kicked
                    {
                        self.streams.chat_kicked = true;
                        self.streams.chat_reconnect_at = None;
                        if self.streams.chat_error.is_none() {
                            self.streams.chat_error = Some(
                                "Временный бан за спам: чат отключён, переподключение вручную"
                                    .into(),
                            );
                        }
                        return;
                    }
                    if let Some(reason) = reason {
                        if self.streams.last_error.is_none() {
                            self.streams.last_error = Some(reason.clone());
                            self.show_toast(reason, true);
                        }
                    }
                    if self.streams.current_stream().is_some() {
                        // Exponential backoff capped at 60s. Retries keep
                        // going while a stream is open — reaching the cap is
                        // only a warning, never a dead end. Network drops
                        // stay on this policy; kicks never reach it (above).
                        self.streams.chat_reconnect_attempts =
                            self.streams.chat_reconnect_attempts.saturating_add(1);
                        let attempt = self.streams.chat_reconnect_attempts;
                        let delay = 2f64.powi((attempt + 1).min(6) as i32).min(60.0);
                        if delay >= 60.0 && !self.streams.chat_backoff_warned {
                            self.streams.chat_backoff_warned = true;
                            self.show_toast(
                                "Чат недоступен: сервер не отвечает, переподключение продолжается",
                                true,
                            );
                        }
                        self.streams.chat_reconnect_at =
                            Some(Instant::now() + Duration::from_secs_f64(delay));
                    }
                }
            }
            SocketMode::Ingest => {
                if generation != self.streams.ingest_generation {
                    return;
                }
                if connected {
                    self.streams.set_broadcasting(true);
                    self.streams.live = true;
                    self.streams.ingest_reconnect_at = None;
                    self.streams.ingest_keepalive = Instant::now();
                } else {
                    // Frames arriving between now and the reconnect are gated
                    // off by the sink; the encoder thread keeps pumping the
                    // level meter meanwhile.
                    self.streams.set_broadcasting(false);
                    if self.streams.control_id.is_some() {
                        self.streams.ingest_reconnect_at =
                            Some(Instant::now() + Duration::from_secs(5));
                        if let Some(reason) = reason {
                            self.show_toast(reason, true);
                        }
                    }
                }
            }
        }
    }

    /// Server events arriving on the broadcaster's ingest socket. Frames can
    /// be text or binary JSON (see `streams::spawn_socket`); keepalive
    /// acknowledgements and unknown types are ignored.
    pub fn ingest_socket_message(&mut self, generation: u64, stream_id: &str, value: Value) {
        if generation != self.streams.ingest_generation {
            return;
        }
        // The ingest socket belongs to the stream we control, nothing else.
        if self.streams.control_id.as_deref() != Some(stream_id) {
            return;
        }
        let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "error" => {
                if let Some(message) = value.get("message").and_then(|v| v.as_str()) {
                    if !message.is_empty() {
                        self.show_toast(message, true);
                    }
                }
                self.streams.set_broadcasting(false);
                self.streams.ingest_reconnect_at = Some(Instant::now() + Duration::from_secs(5));
            }
            "ended" => {
                self.handle_stream_ended(None);
            }
            "status" => {
                if let Some(live) = value.get("live").and_then(|v| v.as_bool()) {
                    self.streams.live = live;
                }
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.streams.listeners = listeners as i64;
                }
            }
            _ => {}
        }
    }

    pub fn chat_socket_message(&mut self, generation: u64, stream_id: &str, value: Value) {
        if generation != self.streams.chat_generation {
            return;
        }
        let current = self
            .streams
            .active_id
            .as_deref()
            .or(self.streams.control_id.as_deref());
        if current != Some(stream_id) {
            return;
        }
        let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "welcome" => {
                if let Some(stream) = value.get("stream") {
                    if let Ok(stream) = serde_json::from_value::<StreamPublic>(stream.clone()) {
                        self.streams.live = stream.live;
                        self.streams.listeners = stream.listeners;
                        self.streams.info = Some(stream);
                    }
                }
                if let Some(chat) = value.get("chat") {
                    if let Ok(history) =
                        serde_json::from_value::<Vec<StreamChatMessage>>(chat.clone())
                    {
                        self.streams.chat = history;
                    }
                }
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.streams.listeners = listeners as i64;
                }
                if let Some(nick) = value.get("nick").and_then(|v| v.as_str()) {
                    if !nick.is_empty()
                        && self.streams.active_id.is_some()
                        && self.streams.user_token.is_none()
                        && value.get("role").and_then(|v| v.as_str()) == Some("user")
                    {
                        self.streams.login_nick = Some(nick.to_string());
                    }
                }
                self.streams.connection = StreamConnection::Online;
                self.ensure_live_listening();
            }
            "chat" => {
                if let Some(message) = value.get("message") {
                    if let Ok(message) =
                        serde_json::from_value::<StreamChatMessage>(message.clone())
                    {
                        self.streams.append_chat(message);
                    }
                }
            }
            "chat_deleted" => {
                if let Some(id) = value.get("id").and_then(|v| v.as_str()) {
                    self.streams.chat.retain(|m| m.id != id);
                }
            }
            "presence" => {
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.streams.listeners = listeners as i64;
                }
            }
            "status" => {
                if let Some(live) = value.get("live").and_then(|v| v.as_bool()) {
                    self.streams.live = live;
                    self.ensure_live_listening();
                }
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.streams.listeners = listeners as i64;
                }
            }
            "ended" => {
                let reason = value
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                self.handle_stream_ended(reason);
            }
            "error" => {
                let code = value.get("code").and_then(|v| v.as_str()).unwrap_or("");
                let retry_after = value.get("retryAfter").and_then(|v| v.as_u64());
                match code {
                    // §2.2 client policy — one implementation shared with the
                    // REST fallback (`apply_chat_policy`).
                    "chat_too_long" | "rate_limited" | "chat_muted" | "chat_kicked" => {
                        self.streams.apply_chat_policy(code, retry_after);
                        if code == "chat_kicked" {
                            // The server follows up with close 1008; the
                            // socket state handler keeps the banner and
                            // suppresses the auto-reconnect.
                            self.streams.chat_tx = None;
                        }
                    }
                    "login_required" => {
                        self.streams.login_error = Some("Сначала войдите в чат".into());
                    }
                    _ => {
                        if let Some(message) = value.get("message").and_then(|v| v.as_str()) {
                            if !message.is_empty() {
                                self.show_toast(message, true);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_stream_ended(&mut self, reason: Option<String>) {
        let Some(id) = self
            .streams
            .active_id
            .clone()
            .or_else(|| self.streams.control_id.clone())
        else {
            return;
        };
        if self.streams.control_id.as_deref() == Some(id.as_str()) {
            self.capture.stop();
            self.capture.set_monitoring(false);
            self.streams.is_monitoring = false;
            self.streams.is_capturing = false;
            self.streams.is_switching_source = false;
            self.streams.clear_ingest();
            self.streams.ingest_reconnect_at = None;
            self.streams.set_broadcasting(false);
            self.streams.control_id = None;
            self.ui.sheet = Sheet::None;
        }
        if self.streams.listening_id.as_deref() == Some(id.as_str()) {
            self.streams.listening_id = None;
            self.exit_live_mode();
        }
        if self.streams.active_id.as_deref() == Some(id.as_str()) {
            self.streams.active_id = None;
            self.open_stream(None);
        }
        self.streams.close_chat();
        self.streams.info = None;
        self.streams.live = false;
        self.streams.remove_saved(&id);
        self.show_toast(
            reason.unwrap_or_else(|| "Трансляция завершена".into()),
            true,
        );
    }

    pub fn login_stream(&mut self, nick: String) {
        let Some(id) = self.streams.active_id.clone() else {
            return;
        };
        let Some(saved) = self.streams.saved.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        // The login field is clamped to NICK_MAX_CHARS; belt and braces here so
        // any other entry point (dev hooks, scripted joins) cannot exceed it.
        let cleaned = crate::streams::clamped_nick(nick.trim()).trim().to_string();
        if cleaned.is_empty() {
            self.streams.login_error = Some("Введите ник".into());
            return;
        }
        self.streams.is_logging_in = true;
        self.streams.login_error = None;
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::login(&net, &saved, &cleaned).await;
            net.ui(move |app| {
                app.streams.is_logging_in = false;
                match result {
                    Ok((token, claimed)) => {
                        app.streams
                            .user_tokens
                            .insert(saved.id.clone(), (token.clone(), claimed.clone()));
                        app.streams.user_token = Some(token);
                        app.streams.login_nick = Some(claimed);
                        app.ui.chat_focus = true;
                        app.connect_chat(&saved);
                    }
                    Err(error) => {
                        app.streams.login_error = Some(error.message);
                    }
                }
            });
        });
    }

    pub fn send_chat(&mut self, text: String) {
        let value = text.trim().to_string();
        if value.is_empty() {
            return;
        }
        let Some(stream) = self.streams.current_stream().cloned() else {
            return;
        };
        // §2.2 client policy: after a kick nothing may be sent until the user
        // presses manual reconnect; during a cooldown the send button is
        // already disabled, this closes the Enter-key path.
        if self.streams.chat_kicked {
            return;
        }
        if let Some(until) = self.streams.chat_retry_at {
            if Instant::now() < until {
                return;
            }
            self.streams.chat_retry_at = None;
            self.streams.chat_retry_label = None;
        }
        // Hard input limit — mirrors the server's SL_CHAT_MAX_RUNES=1000.
        if value.chars().count() > crate::streams::CHAT_MAX_CHARS {
            self.streams.chat_error = Some(format!(
                "Сообщение длиннее {} символов — сократите его",
                crate::streams::CHAT_MAX_CHARS
            ));
            return;
        }
        self.streams.chat_error = None;
        let token = if self.streams.active_id.is_none() && self.streams.control_id.is_some() {
            stream.host_token.clone()
        } else {
            self.streams.user_token.clone()
        };
        let Some(token) = token.filter(|t| !t.is_empty()) else {
            self.streams.login_error = Some("Сначала войдите в чат".into());
            return;
        };
        if self.streams.connection == StreamConnection::Online {
            if let Some(sender) = &self.streams.chat_tx {
                if sender.text(json!({"type": "chat", "text": value})) {
                    return;
                }
            }
        }
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = streams::send_chat_rest(&net, &stream, &token, &value).await;
            net.ui(move |app| match result {
                Ok(message) => app.streams.append_chat(message),
                // The REST transport enforces the same policy (§2.1): classify
                // chat error codes like the WS frames do; anything else stays
                // a toast.
                Err(error) => match error.code.as_deref() {
                    Some(code)
                        if matches!(
                            code,
                            "chat_too_long" | "rate_limited" | "chat_muted" | "chat_kicked"
                        ) =>
                    {
                        app.streams.apply_chat_policy(code, error.retry_after_ms);
                    }
                    _ => app.show_toast(error.message, true),
                },
            });
        });
    }

    /// §2.2: manual chat reconnect after a spam kick (close 1008). Clears the
    /// kicked state and banners, then connects through the normal path; plain
    /// network drops never need this (their backoff stays automatic).
    pub fn reconnect_chat(&mut self) {
        let Some(stream) = self.streams.current_stream().cloned() else {
            return;
        };
        self.streams.chat_kicked = false;
        self.streams.chat_error = None;
        self.streams.chat_retry_at = None;
        self.streams.chat_retry_label = None;
        self.streams.chat_reconnect_attempts = 0;
        self.streams.chat_reconnect_at = None;
        self.connect_chat(&stream);
    }

    pub fn delete_stream_chat_message(&mut self, message_id: String) {
        let Some(stream) = self.streams.current_stream().cloned() else {
            return;
        };
        self.streams.chat.retain(|m| m.id != message_id);
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            if let Err(error) = streams::delete_chat_message(&net, &stream, &message_id).await {
                net.ui(move |app| app.show_toast(error.message, true));
            }
        });
    }

    // -----------------------------------------------------------------------
    // Listener playback
    // -----------------------------------------------------------------------

    pub fn start_listening(&mut self, force: bool) {
        let Some(id) = self.streams.listening_id.clone() else {
            return;
        };
        let Some(saved) = self.streams.saved.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        if !self.streams.live {
            return;
        }
        if !force
            && self.playback.mode == super::PlaybackMode::Live
            && self.playback.current.is_some()
        {
            return;
        }
        let title = self
            .streams
            .info
            .as_ref()
            .map(|i| i.name.clone())
            .unwrap_or(saved.name.clone());
        self.play_live_stream(title, "Прямой эфир".into());
    }

    fn ensure_live_listening(&mut self) {
        if self.streams.listening_id.is_none() || !self.streams.live {
            return;
        }
        let needs_start = self.playback.mode != super::PlaybackMode::Live
            || self.playback.current.is_none()
            || (!self.playback.playing && !self.playback.loading);
        if needs_start {
            self.start_listening(true);
        }
    }

    pub fn tick_streams(&mut self, now: Instant) {
        // Bitrate/drop readout once a second. P5: the counters are atomics on
        // the ingest sink, updated by the encoder thread as frames go into
        // the bounded queue — the UI only samples them for display.
        if now.duration_since(self.streams.last_bitrate_tick) >= Duration::from_secs(1) {
            self.streams.last_bitrate_tick = now;
            let bytes = self.streams.ingest.take_bytes_sent();
            self.streams.bitrate_kbps = (bytes * 8 / 1000) as i64;
            self.streams.frames_dropped = self.streams.ingest.frames_dropped();
            self.streams.bytes_dropped = self.streams.ingest.bytes_dropped();
        }

        // §2.2: expire the send cooldown; the countdown line disappears with
        // the flag (the repaint cadence is gated on it in `App::update`).
        if let Some(until) = self.streams.chat_retry_at {
            if now >= until {
                self.streams.chat_retry_at = None;
                self.streams.chat_retry_label = None;
            }
        }

        if self.streams.is_broadcasting
            && now.duration_since(self.streams.ingest_keepalive) >= Duration::from_secs(20)
        {
            self.streams.ingest_keepalive = now;
            if let Some(sender) = &self.streams.ingest_tx {
                sender.text(json!({"type": "keepalive"}));
            }
        }

        if self.streams.control_id.is_some() && !self.streams.is_broadcasting {
            if let Some(at) = self.streams.ingest_reconnect_at {
                if now >= at {
                    self.streams.ingest_reconnect_at = None;
                    if let Some(saved) = self.streams.control_stream().cloned() {
                        self.connect_ingest(&saved);
                    }
                }
            }
        }

        // Kicked for spam (§2.2): no automatic chat reconnect — only the
        // manual button clears `chat_kicked`. Network drops keep arriving
        // through `stream_socket_state` with its exponential backoff.
        if !self.streams.chat_kicked && self.streams.connection == StreamConnection::Offline {
            if let Some(at) = self.streams.chat_reconnect_at {
                if now >= at {
                    self.streams.chat_reconnect_at = None;
                    if let Some(stream) = self.streams.current_stream().cloned() {
                        self.connect_chat(&stream);
                    }
                }
            }
        }

        if now >= self.streams.next_refresh && !self.streams.refresh_inflight {
            self.streams.next_refresh = now + Duration::from_secs(30);
            self.refresh_streams();
        }
    }

    fn refresh_streams(&mut self) {
        if self.streams.saved.is_empty() {
            return;
        }
        self.streams.refresh_inflight = true;
        let saved: Vec<SavedStream> = self
            .streams
            .saved
            .iter()
            .filter(|s| self.streams.control_id.as_deref() != Some(s.id.as_str()))
            .cloned()
            .collect();
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            for stream in saved {
                let result = streams::fetch_stream(&net, &stream).await;
                let stream_id = stream.id.clone();
                net.ui(move |app| match result {
                    Ok(info) => {
                        if app.streams.active_id.as_deref() == Some(stream_id.as_str()) {
                            app.streams.live = info.live;
                            app.streams.listeners = info.listeners;
                            app.streams.info = Some(info.clone());
                            app.ensure_live_listening();
                        }
                    }
                    Err(error) => {
                        // М4: 404 is classified by status, not by text.
                        if error.http_status == Some(404) {
                            if app.streams.listening_id.as_deref() == Some(stream_id.as_str()) {
                                app.streams.listening_id = None;
                                app.exit_live_mode();
                            }
                            if app.streams.active_id.as_deref() == Some(stream_id.as_str()) {
                                app.streams.active_id = None;
                                app.streams.close_chat();
                                app.show_toast("Трансляция завершена", true);
                                app.open_stream(None);
                            }
                            app.streams.remove_saved(&stream_id);
                        }
                    }
                });
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            net.ui(|app| app.streams.refresh_inflight = false);
        });
    }
}
