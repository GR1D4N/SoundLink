//! Room actions, WebSocket handling, clock sync and player projection.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use uuid::Uuid;

use super::{App, PlaybackMode};
use crate::links::RoomLink;
use crate::model::{RoomPlayback, RoomPublic, SavedRoom, Track};
use crate::net::Net;
use crate::rooms::{self, Connection, RoomsState};
use crate::services::AppError;
use crate::util::tracks_word;

impl App {
    // -----------------------------------------------------------------------
    // Join / create / forget
    // -----------------------------------------------------------------------

    pub fn join_room_link(&mut self, link: RoomLink) {
        self.rooms.busy = true;
        let net = self.net.clone();
        let existing = self.rooms.saved.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::join_room(&net, &link, &existing).await;
            net.ui(move |app| {
                app.rooms.busy = false;
                match result {
                    Ok(room) => {
                        let name = room.name.clone();
                        if let Some(index) = app.rooms.saved.iter().position(|r| r.id == room.id) {
                            app.rooms.saved[index] = room.clone();
                        } else {
                            app.rooms.saved.push(room.clone());
                        }
                        app.rooms.persist();
                        app.activate_room(&room.id);
                        app.show_toast(format!("Комната «{name}» подключена"), false);
                    }
                    Err(error) => app.show_toast(error.message, true),
                }
            });
        });
    }

    pub fn start_create_room(&mut self) {
        let form = &self.ui.room_form;
        if form.creating || form.name.trim().is_empty() || form.server.trim().is_empty() {
            return;
        }
        let sources: Vec<String> = form
            .sources
            .split(['\n', '\r'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let name = form.name.clone();
        let server = form.server.clone();
        let collaborative = form.collaborative;
        let picked: Vec<Uuid> = form.selected_playlists.iter().copied().collect();
        self.ui.room_form.creating = true;
        self.ui.room_form.error = None;

        let mut local_tracks: Vec<Track> = Vec::new();
        let mut local_files: HashMap<Uuid, std::path::PathBuf> = HashMap::new();
        let mut seen = HashSet::new();
        let mut skipped_local = 0;
        for playlist_id in picked {
            if let Some(playlist) = self.library.playlists.iter().find(|p| p.id == playlist_id) {
                for track_id in &playlist.track_ids {
                    let Some(track) = self.track(*track_id).cloned() else {
                        continue;
                    };
                    if !seen.insert(track.id) {
                        continue;
                    }
                    if crate::library::is_local_track(&track) {
                        if let Some(file) = crate::library::local_file_path(&track) {
                            if file.is_file() {
                                local_files.insert(track.id, file);
                                local_tracks.push(track);
                            } else {
                                skipped_local += 1;
                            }
                        } else {
                            skipped_local += 1;
                        }
                    } else {
                        local_tracks.push(track);
                    }
                }
            }
        }

        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::create_room(
                &net,
                &server,
                &name,
                collaborative,
                &sources,
                &local_tracks,
                &local_files,
            )
            .await;
            net.ui(move |app| {
                app.ui.room_form.creating = false;
                match result {
                    Ok((room, limits, warning)) => {
                        for (base, limit) in limits {
                            app.rooms.upload_limits.insert(base, limit);
                        }
                        if let Some(index) = app.rooms.saved.iter().position(|r| r.id == room.id) {
                            app.rooms.saved[index] = room.clone();
                        } else {
                            app.rooms.saved.push(room.clone());
                        }
                        app.rooms.persist();
                        app.ui.room_form.created_share = Some(room.share_url.clone());
                        if let Some(warning) = warning {
                            app.ui.room_form.error = Some(warning);
                        }
                        if skipped_local > 0 {
                            app.ui.room_form.error = Some(format!(
                                "Пропущено локальных файлов: {skipped_local} (нет на диске)"
                            ));
                        }
                        app.activate_room(&room.id);
                        app.show_toast(format!("Комната «{}» создана", room.name), false);
                    }
                    Err(error) => {
                        app.ui.room_form.error = Some(error.message);
                    }
                }
            });
        });
    }

    pub fn probe_room_server(&mut self) {
        let server = self.ui.room_form.server.clone();
        self.ui.room_form.server_checking = true;
        self.ui.room_form.server_status = None;
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::probe_server(&net, &server).await;
            net.ui(move |app| {
                app.ui.room_form.server_checking = false;
                app.ui.room_form.server_status = Some(match result {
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

    pub fn activate_room(&mut self, room_id: &str) {
        let Some(room) = self.rooms.saved.iter().find(|r| r.id == room_id).cloned() else {
            return;
        };
        if self.rooms.active_id.as_deref() != Some(room_id) && self.playback.is_room_mode() {
            self.exit_room_mode();
        }
        self.rooms.activate(&room);
        self.open_room(Some(room_id.to_string()));
        self.room_connect_socket();
    }

    pub fn room_forget(&mut self, room: SavedRoom) {
        if self.rooms.active_id.as_deref() == Some(room.id.as_str()) {
            self.rooms.deactivate();
            self.open_room(None);
        }
        self.rooms.saved.retain(|r| r.id != room.id);
        self.rooms.persist();
        let net = self.net.clone();
        let is_host = room.host_token.is_some();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::forget_room(&net, &room).await;
            net.ui(move |app| match result {
                Ok(()) => app.show_toast(
                    if is_host {
                        "Комната удалена на сервере"
                    } else {
                        "Комната удалена из списка"
                    },
                    false,
                ),
                Err(error) => app.show_toast(
                    format!("Не удалось удалить комнату на сервере: {}", error.message),
                    true,
                ),
            });
        });
    }

    // -----------------------------------------------------------------------
    // Socket lifecycle
    // -----------------------------------------------------------------------

    pub fn room_connect_socket(&mut self) {
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        self.rooms.ws_generation = self.rooms.ws_generation.wrapping_add(1);
        let generation = self.rooms.ws_generation;
        let sender = rooms::spawn_socket(&self.net, &room, generation);
        self.rooms.ws_tx = Some(sender);
        self.rooms.connection = Connection::Connecting;
        self.rooms.connect_watchdog = Some(Instant::now() + Duration::from_secs(10));
        self.rooms.reconnect_at = None;
        self.rooms.last_pong = Instant::now();
        self.rooms.last_ping = Instant::now();
    }

    pub fn room_socket_state(
        &mut self,
        generation: u64,
        room_id: &str,
        connected: bool,
        reason: Option<String>,
    ) {
        if generation != self.rooms.ws_generation
            || self.rooms.active_id.as_deref() != Some(room_id)
        {
            return;
        }
        if connected {
            self.rooms.connection = Connection::Online;
            self.rooms.connect_watchdog = None;
            self.rooms.reconnect_at = None;
            self.rooms.reconnect_attempts = 0;
            self.rooms.reconnect_deadline = None;
            self.rooms.pending_pings.clear();
            self.rooms.last_pong = Instant::now();
            self.rooms.last_error = None;
        } else {
            self.rooms.connection = Connection::Offline;
            self.rooms.ws_tx = None;
            self.rooms.connect_watchdog = None;
            // No server authority while offline: drop the armed sync event.
            self.rooms.pending_snap = false;
            self.rooms.load_issued_at = None;
            if let Some(reason) = reason {
                if !self.rooms.did_notify_unavailable {
                    self.rooms.did_notify_unavailable = true;
                    self.show_toast(reason, true);
                }
            }
        }
    }

    fn room_force_disconnect(&mut self, reason: &str) {
        self.rooms.connection = Connection::Offline;
        self.rooms.connect_watchdog = None;
        self.rooms.ws_tx = None;
        self.rooms.ws_generation = self.rooms.ws_generation.wrapping_add(1);
        self.rooms.pending_snap = false;
        self.rooms.load_issued_at = None;
        if !self.rooms.did_notify_unavailable {
            self.rooms.did_notify_unavailable = true;
            self.show_toast(reason, true);
        }
        self.rooms.reconnect_at = None;
    }

    pub fn tick_rooms(&mut self, now: Instant) {
        if self.rooms.active_room().is_none() {
            return;
        }
        if self.rooms.connection == Connection::Connecting {
            if let Some(watchdog) = self.rooms.connect_watchdog {
                if now >= watchdog {
                    self.room_force_disconnect("Сервер комнаты не отвечает");
                }
            }
        }
        if self.rooms.connection == Connection::Offline && self.rooms.ws_tx.is_none() {
            if let Some(at) = self.rooms.reconnect_at {
                if now >= at {
                    self.rooms.reconnect_at = None;
                    self.room_connect_socket();
                }
            } else {
                if self.rooms.reconnect_deadline.is_none() {
                    self.rooms.reconnect_deadline = Some(now + Duration::from_secs(120));
                }
                let deadline = self.rooms.reconnect_deadline.unwrap_or(now);
                if self.rooms.reconnect_attempts >= 6 || now >= deadline {
                    self.rooms.reconnect_deadline = None;
                    if self.rooms.last_error.as_deref() != Some("offline") {
                        self.rooms.last_error = Some("offline".into());
                        self.show_toast(
                            "Комната офлайн: сервер не отвечает. Проверьте соединение и нажмите «Переподключиться»",
                            true,
                        );
                    }
                } else {
                    self.rooms.reconnect_attempts += 1;
                    let delay = rooms::reconnect_delay(self.rooms.reconnect_attempts);
                    self.rooms.reconnect_at = Some(now + Duration::from_secs_f64(delay));
                }
            }
        }

        if self.rooms.connection == Connection::Online {
            // Pings whose pong never arrived must not pile up on a live connection:
            // drop entries older than the timeout the watchdog already uses.
            self.rooms
                .pending_pings
                .retain(|_, sent_at| sent_at.elapsed() < Duration::from_secs(60));
            if now.duration_since(self.rooms.last_ping) >= Duration::from_secs(15) {
                self.rooms.last_ping = now;
                if now.duration_since(self.rooms.last_pong) > Duration::from_secs(60) {
                    self.rooms.pending_pings.clear();
                    self.room_force_disconnect("Соединение с комнатой потеряно");
                } else {
                    let client_time = chrono::Utc::now().timestamp_millis();
                    self.rooms.pending_pings.insert(client_time, now);
                    self.room_send_raw(json!({"type": "ping", "clientTime": client_time}));
                }
            }
            if now.duration_since(self.rooms.last_reconcile) >= Duration::from_secs(1) {
                self.rooms.last_reconcile = now;
                self.room_reconcile();
            }
        }
    }

    /// The live server position plus this client's measured startup latency:
    /// aiming a load here makes the first audible frame land *on* the shared
    /// playhead, not a full ticket-fetch-and-buffer pipeline behind it.
    pub fn room_start_target(&self) -> f64 {
        let lead = self.rooms.startup_ewma.clamp(0.0, 3.0);
        self.rooms.live_position() + lead
    }

    /// Fetch the *next* track's ticket into the cache while the current one
    /// plays, so an automatic or manual track change opens the stream
    /// immediately instead of first waiting a ticket round-trip. This is what
    /// keeps switches from visibly stalling on "loading".
    pub fn room_prewarm_next_ticket(&mut self) {
        let Some(current) = self
            .rooms
            .snapshot
            .as_ref()
            .and_then(|s| s.playback.track_id.clone())
        else {
            return;
        };
        let Some(next) = self.rooms.next_playback_track(&current) else {
            return;
        };
        let now = Instant::now();
        if let Some((_, expiry)) = self.rooms.tickets.get(&next.id) {
            if *expiry > now + Duration::from_secs(30) {
                return; // already fresh
            }
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        let next_id = next.id;
        let room_id = room.id.clone();
        let base = room.base();
        let token = room.token_for_control();
        let track_server_id = next.server_id();
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let Ok((url, expires_in)) =
                resolve_room_ticket(&net, &base, &room_id, &token, &track_server_id, false).await
            else {
                return;
            };
            let expiry = Instant::now() + Duration::from_secs_f64((expires_in - 30.0).max(15.0));
            net.ui(move |app| {
                // Only keep the ticket if we are still in the same room.
                if app.rooms.active_id.as_deref() == Some(room_id.as_str()) {
                    app.rooms.tickets.insert(next_id, (url, expiry));
                }
            });
        });
    }

    /// Event-driven room sync. Alignment happens at join/reconnect/resume/track
    /// switch: each event aims its load at `live + startup_ewma` once, and the
    /// user never hears a second correction. This one-per-second tick only
    /// 1. silently measures how long the event actually took to go audible
    ///    (updating `startup_ewma`, so the next join aims closer), and
    /// 2. rescues a truly collapsed pipeline (long stall, machine sleep) with a
    ///    cooled seek.
    /// No post-start snap by design: a corrective seek re-opens the stream, and
    /// that audible freeze is exactly the stutter users reported — a small
    /// residual offset right after a rejoin is the deliberate trade for clean
    /// audio, and the next track change re-anchors everyone on the same server
    /// snapshot. A steady client plays at 1x and is never disturbed.
    fn room_reconcile(&mut self) {
        let room_active = self.rooms.connection == Connection::Online
            && self.playback.mode == PlaybackMode::Room
            && self.playback.playing
            && !self.playback.loading;
        let server_playing = self
            .rooms
            .snapshot
            .as_ref()
            .map(|s| s.playback.status == "playing")
            .unwrap_or(false);
        if !room_active || !server_playing {
            return;
        }

        if self.rooms.pending_snap {
            self.rooms.pending_snap = false;
            if let Some(issued) = self.rooms.load_issued_at.take() {
                let latency = issued.elapsed().as_secs_f64();
                if latency < 15.0 {
                    self.rooms.startup_ewma = if self.rooms.startup_ewma == 0.0 {
                        latency
                    } else {
                        self.rooms.startup_ewma * 0.5 + latency * 0.5
                    };
                }
            }
            return;
        }

        let server_position = self.rooms.live_position();
        let drift = server_position - self.player_snapshot.position;
        let cooled = self
            .rooms
            .last_correction_seek
            .map_or(true, |at| at.elapsed() >= Duration::from_secs(5));
        if drift.abs() > rooms::SYNC_RESCUE_SECS && cooled {
            // Only a genuine collapse earns a seek; its cost is a known gap.
            self.rooms.last_correction_seek = Some(Instant::now());
            self.rooms.load_issued_at = Some(Instant::now());
            self.rooms.pending_snap = true;
            self.sync_position(self.room_start_target());
        }
    }

    fn room_send_raw(&mut self, value: Value) {
        // P5: bounded outbox (256). A rejected message means the writer task
        // is behind or gone — mark the connection stale, drop the socket and
        // let the regular reconnect policy take over (this mirrors the server
        // kicking slow clients rather than buffering without a bound).
        let had_socket = self.rooms.ws_tx.is_some();
        let outcome = self.rooms.ws_tx.as_ref().map(|outbox| outbox.send(value));
        if had_socket && matches!(outcome, Some(rooms::OutboxEvent::Stale)) {
            self.room_force_disconnect(
                "Сервер комнаты не успевает получать сообщения — переподключаемся",
            );
        }
    }

    pub fn room_socket_message(&mut self, generation: u64, room_id: &str, value: Value) {
        if generation != self.rooms.ws_generation
            || self.rooms.active_id.as_deref() != Some(room_id)
        {
            return;
        }
        let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "welcome" => {
                if let Some(role) = value.get("role").and_then(|v| v.as_str()) {
                    self.rooms.role = role.to_string();
                }
                if let Some(room_value) = value.get("room") {
                    if let Ok(room) = serde_json::from_value::<RoomPublic>(room_value.clone()) {
                        if let Some(rev) = value.get("queueRev").and_then(|v| v.as_i64()) {
                            self.rooms.last_queue_rev = Some(rev);
                        }
                        let playback = room.playback.clone();
                        self.rooms.snapshot = Some(room);
                        self.rooms.invalidate_queue();
                        self.rooms.reconcile_removing();
                        let server_time = msg_server_time(&value);
                        self.rooms.note_playback_anchor(&playback, server_time);
                        self.apply_room_playback(&playback, true);
                    }
                }
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.rooms.listeners = listeners as usize;
                }
                self.room_prune_selection();
                // Kick the ping cycle right away so the RTT estimate behind the
                // anchor's transit term lands within a round trip instead of up
                // to 15 s after the join.
                if self
                    .rooms
                    .snapshot
                    .as_ref()
                    .map(|s| s.playback.status == "playing")
                    .unwrap_or(false)
                {
                    self.rooms.last_ping = Instant::now() - Duration::from_secs(15);
                }
            }
            "state" => {
                let rev = value.get("queueRev").and_then(|v| v.as_i64());
                if let (Some(rev), Some(last)) = (rev, self.rooms.last_queue_rev) {
                    if rev < last {
                        return;
                    }
                }
                if let Some(rev) = rev {
                    self.rooms.last_queue_rev = Some(rev);
                }
                let Some(mut snapshot) = self.rooms.snapshot.clone() else {
                    return;
                };
                let mut changed = false;
                if let Some(playback) = value
                    .get("playback")
                    .and_then(|v| serde_json::from_value::<RoomPlayback>(v.clone()).ok())
                {
                    snapshot.playback = playback.clone();
                    if let Some(queue) = value
                        .get("queue")
                        .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                    {
                        snapshot.queue = queue;
                    }
                    self.rooms.snapshot = Some(snapshot);
                    self.rooms.invalidate_queue();
                    self.rooms.reconcile_removing();
                    let server_time = msg_server_time(&value);
                    self.rooms.note_playback_anchor(&playback, server_time);
                    changed = true;
                    self.apply_room_playback(&playback, false);
                }
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.rooms.listeners = listeners as usize;
                }
                if changed {
                    self.room_prune_selection();
                }
            }
            "queue" => {
                let rev = value.get("queueRev").and_then(|v| v.as_i64());
                if let (Some(rev), Some(last)) = (rev, self.rooms.last_queue_rev) {
                    if rev < last {
                        return;
                    }
                }
                if let Some(rev) = rev {
                    self.rooms.last_queue_rev = Some(rev);
                }
                let Some(mut snapshot) = self.rooms.snapshot.clone() else {
                    return;
                };
                if let Ok(tracks) = serde_json::from_value::<Vec<Track>>(
                    value.get("tracks").cloned().unwrap_or(Value::Null),
                ) {
                    snapshot.tracks = tracks;
                }
                if let Ok(queue) = serde_json::from_value::<Vec<String>>(
                    value.get("queue").cloned().unwrap_or(Value::Null),
                ) {
                    snapshot.queue = queue;
                }
                let playback = value
                    .get("playback")
                    .and_then(|v| serde_json::from_value::<RoomPlayback>(v.clone()).ok());
                if let Some(playback) = playback.clone() {
                    snapshot.playback = playback;
                }
                self.rooms.snapshot = Some(snapshot);
                self.rooms.invalidate_queue();
                self.rooms.reconcile_removing();
                let queue_tracks = self.rooms.queue_tracks();
                self.sync_room_queue(queue_tracks);
                self.room_prune_selection();
                if let Some(playback) = playback {
                    self.rooms
                        .note_playback_anchor(&playback, msg_server_time(&value));
                    self.apply_room_playback(&playback, false);
                }
            }
            "presence" => {
                if let Some(listeners) = value.get("listeners").and_then(|v| v.as_u64()) {
                    self.rooms.listeners = listeners as usize;
                }
            }
            "pong" => {
                self.rooms.last_pong = Instant::now();
                let client_time = value
                    .get("clientTime")
                    .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)));
                let server_time = value
                    .get("serverTime")
                    .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)));
                if let (Some(client_time), Some(server_time)) = (client_time, server_time) {
                    if let Some(sent_at) = self.rooms.pending_pings.remove(&(client_time as i64)) {
                        let rtt = sent_at.elapsed().as_secs_f64();
                        // The smoothed RTT feeds the anchor's one-way transit term.
                        // `clock_offset` stays a diagnostic: the playhead formula no
                        // longer reads any wall clock, so a bad estimate is harmless.
                        self.rooms.rtt_ewma = if self.rooms.rtt_ewma == 0.0 {
                            rtt
                        } else {
                            self.rooms.rtt_ewma * 0.7 + rtt * 0.3
                        };
                        let now_local = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
                        let offset = server_time / 1000.0 - (now_local - rtt / 2.0);
                        self.rooms.clock_offset = if self.rooms.clock_offset == 0.0 {
                            offset
                        } else {
                            self.rooms.clock_offset * 0.7 + offset * 0.3
                        };
                    }
                }
            }
            "ack" => {}
            "error" => {
                let code = value.get("code").and_then(|v| v.as_str()).unwrap_or("");
                if code == "room_deleted" {
                    self.show_toast("Комната удалена сервером", true);
                    if let Some(id) = self.rooms.active_id.clone() {
                        self.rooms.saved.retain(|r| r.id != id);
                        self.rooms.persist();
                    }
                    self.rooms.deactivate();
                    self.exit_room_mode();
                    self.open_room(None);
                    return;
                }
                if let Some(message) = value.get("message").and_then(|v| v.as_str()) {
                    if !message.is_empty() {
                        self.show_toast(message, true);
                    }
                }
            }
            _ => {}
        }
    }

    fn room_prune_selection(&mut self) {
        // Selection lives on RoomsState; prune it against the rebuilt queue.
        let visible: HashSet<Uuid> = self
            .rooms
            .queue_tracks()
            .into_iter()
            .map(|t| t.id)
            .collect();
        self.rooms.selected.retain(|id| visible.contains(id));
        if let Some(anchor) = self.rooms.anchor {
            if !visible.contains(&anchor) {
                self.rooms.anchor = None;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Transport commands
    // -----------------------------------------------------------------------

    fn room_send_command(&mut self, name: &str, args: Value) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        if self.rooms.ws_tx.is_some() && self.rooms.connection == Connection::Online {
            self.room_send_raw(json!({
                "type": "cmd",
                "ref": Uuid::new_v4().to_string(),
                "name": name,
                "args": args
            }));
            return;
        }
        let net = self.net.clone();
        let path = if name == "addTracks" {
            "/tracks/add".to_string()
        } else {
            format!("/{name}")
        };
        let token = room.token_for_control();
        let server = room.base();
        let room_id = room.id.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::rest(
                &net,
                "POST",
                &server,
                &format!("/api/v1/rooms/{room_id}{path}"),
                Some(&token),
                Some(args),
                None,
            )
            .await;
            if let Err(error) = result {
                net.ui(move |app| {
                    app.show_toast(error.message, true);
                });
            }
        });
    }

    pub fn room_play_track(&mut self, track_id: Uuid) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        let Some(track) = self
            .rooms
            .snapshot
            .as_ref()
            .and_then(|s| s.tracks.iter().find(|t| t.id == track_id).cloned())
        else {
            return;
        };
        self.room_send_command("play", json!({"trackID": track.server_id()}));
        if let Some(snapshot) = self.rooms.snapshot.as_mut() {
            snapshot.playback = RoomPlayback {
                track_id: Some(track.server_id()),
                status: "playing".into(),
                position: 0.0,
                updated_at_ms: chrono::Utc::now().timestamp_millis(),
                repeat_one: snapshot.playback.repeat_one,
                shuffle_order: Vec::new(),
            };
        }
        // The optimistic write becomes the monotonic anchor immediately: the local
        // playhead must not depend on the wall clock afterwards.
        self.rooms.note_current_playback_anchor();
        self.rooms.invalidate_queue();
        self.enter_room_mode();
        let queue = self.rooms.queue_tracks();
        self.play_room_track(track, queue, 0.0, true, false);
    }

    pub fn room_toggle_play_pause(&mut self) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        let playing = self
            .rooms
            .snapshot
            .as_ref()
            .map(|s| s.playback.status == "playing")
            .unwrap_or(false);
        self.room_send_command(if playing { "pause" } else { "resume" }, json!({}));
        if self.playback.current.is_some() {
            if playing {
                self.pause_from_room();
            } else {
                self.resume_from_room();
            }
        }
        // Freeze the extrapolated position first, otherwise pausing rewinds the
        // playhead to whatever the server reported last.
        let frozen_position = self.rooms.live_position();
        if let Some(snapshot) = self.rooms.snapshot.as_mut() {
            snapshot.playback.status = if playing { "paused" } else { "playing" }.into();
            snapshot.playback.position = frozen_position;
            snapshot.playback.updated_at_ms = chrono::Utc::now().timestamp_millis();
        }
        self.rooms.note_current_playback_anchor();
    }

    pub fn room_seek(&mut self, seconds: f64) {
        if !self.rooms.can_control() {
            return;
        }
        self.room_send_command("seek", json!({"position": seconds}));
        if let Some(snapshot) = self.rooms.snapshot.as_mut() {
            snapshot.playback.position = seconds;
            snapshot.playback.updated_at_ms = chrono::Utc::now().timestamp_millis();
        }
        self.rooms.note_current_playback_anchor();
        self.rooms.load_issued_at = Some(Instant::now());
        self.rooms.pending_snap = true;
        self.sync_position(seconds);
    }

    pub fn room_next(&mut self) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        self.room_send_command("next", json!({}));
    }

    pub fn room_previous(&mut self) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        self.room_send_command("prev", json!({}));
    }

    pub fn room_toggle_repeat(&mut self) {
        if !self.rooms.can_control() {
            return;
        }
        let Some(snapshot) = self.rooms.snapshot.as_ref() else {
            return;
        };
        let enabled = !snapshot.playback.repeat_one;
        self.room_send_command("repeat", json!({"enabled": enabled}));
        if let Some(snapshot) = self.rooms.snapshot.as_mut() {
            snapshot.playback.repeat_one = enabled;
        }
        self.set_repeat_silently(enabled);
    }

    pub fn room_shuffle(&mut self) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        let Some(mut snapshot) = self.rooms.snapshot.clone() else {
            return;
        };
        if snapshot.queue.is_empty() {
            return;
        }
        let order =
            RoomsState::shuffled_order(&snapshot.queue, snapshot.playback.track_id.as_deref());
        let Some(pick) = order.first().cloned() else {
            return;
        };
        let previous_playback = snapshot.playback.clone();
        let previous_position = self.rooms.live_position();
        snapshot.playback = RoomPlayback {
            track_id: Some(pick.clone()),
            status: "playing".into(),
            position: 0.0,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            repeat_one: snapshot.playback.repeat_one,
            shuffle_order: order,
        };
        self.rooms.snapshot = Some(snapshot);
        self.rooms.invalidate_queue();
        self.rooms.note_current_playback_anchor();
        if let Some(track) = self
            .rooms
            .queue_tracks()
            .into_iter()
            .find(|t| t.server_id() == pick)
        {
            self.enter_room_mode();
            let queue = self.rooms.queue_tracks();
            self.play_room_track(track, queue, 0.0, true, false);
        }

        let net = self.net.clone();
        let token = room.token_for_control();
        let server = room.base();
        let room_id = room.id.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::rest(
                &net,
                "POST",
                &server,
                &format!("/api/v1/rooms/{room_id}/shuffle"),
                Some(&token),
                Some(json!({"trackID": pick})),
                None,
            )
            .await;
            net.ui(move |app| {
                if app.rooms.active_id.as_deref() != Some(room_id.as_str()) {
                    return;
                }
                match result {
                    Ok(response) => {
                        if let Some(queue) = response
                            .get("queue")
                            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                        {
                            if let Some(snapshot) = app.rooms.snapshot.as_mut() {
                                snapshot.queue = queue;
                            }
                            app.rooms.invalidate_queue();
                            app.rooms.reconcile_removing();
                            let queue_tracks = app.rooms.queue_tracks();
                            app.sync_room_queue(queue_tracks);
                        }
                        if let Some(playback) = response
                            .get("playback")
                            .and_then(|v| serde_json::from_value::<RoomPlayback>(v.clone()).ok())
                        {
                            app.rooms
                                .note_playback_anchor(&playback, msg_server_time(&response));
                            app.apply_room_playback(&playback, false);
                        }
                    }
                    Err(error) => {
                        let mut restored = previous_playback;
                        if restored.status == "playing" {
                            restored.position = previous_position;
                            restored.updated_at_ms = chrono::Utc::now().timestamp_millis();
                        }
                        if let Some(snapshot) = app.rooms.snapshot.as_mut() {
                            snapshot.playback = restored.clone();
                        }
                        // Locally restamped for the rollback: anchor without any
                        // transit term.
                        app.rooms.note_current_playback_anchor();
                        app.apply_room_playback(&restored, true);
                        app.show_toast(error.message, true);
                    }
                }
            });
        });
    }

    pub fn room_add_link(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() || !self.rooms.can_control() {
            return;
        }
        if RoomLink::looks_like_room_link(&text) {
            self.show_toast("Это ссылка на комнату — подключитесь к ней отдельно", true);
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        self.rooms.busy = true;
        let net = self.net.clone();
        let token = room.token_for_control();
        let server = room.base();
        let room_id = room.id.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::rest(
                &net,
                "POST",
                &server,
                &format!("/api/v1/rooms/{room_id}/tracks/addURL"),
                Some(&token),
                Some(json!({"url": text})),
                None,
            )
            .await;
            net.ui(move |app| {
                app.rooms.busy = false;
                if let Err(error) = result {
                    app.show_toast(error.message, true);
                }
            });
        });
    }

    pub fn room_remove_track(&mut self, track_id: Uuid) {
        if !self.rooms.can_control() {
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        // Optimistic UI: the track disappears at once and only comes back if the
        // server rejects the deletion, which is reported as an error toast.
        self.rooms.mark_removing(track_id);
        let net = self.net.clone();
        let token = room.token_for_control();
        let server = room.base();
        let room_id = room.id.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::rest(
                &net,
                "DELETE",
                &server,
                &format!("/api/v1/rooms/{room_id}/tracks/{}", track_id.to_string()),
                Some(&token),
                None,
                None,
            )
            .await;
            net.ui(move |app| {
                if app.rooms.active_id.as_deref() != Some(room_id.as_str()) {
                    return;
                }
                match result {
                    // The authoritative queue event still follows; the marker only
                    // covers the window in between.
                    Ok(_) => app.rooms.clear_removing(&track_id),
                    // 404: the track is already gone server-side, nothing to undo.
                    Err(error) if error.http_status == Some(404) => {
                        app.rooms.clear_removing(&track_id)
                    }
                    Err(error) => {
                        app.rooms.clear_removing(&track_id);
                        app.show_toast(format!("Не удалось удалить трек: {}", error.message), true);
                    }
                }
            });
        });
    }

    /// Adds the picked playlists' tracks to the room queue as one list: local
    /// files upload, remote links go through a batched `/tracks/add` (the same
    /// seeding as at room creation, without the autoplay kick).
    pub fn room_add_playlists(&mut self, playlist_ids: Vec<Uuid>) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        if playlist_ids.is_empty() {
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };

        let mut tracks: Vec<Track> = Vec::new();
        let mut local_files: HashMap<Uuid, std::path::PathBuf> = HashMap::new();
        let mut seen = HashSet::new();
        let mut skipped_local = 0usize;
        for playlist in self
            .library
            .playlists
            .iter()
            .filter(|p| playlist_ids.contains(&p.id))
        {
            for track_id in &playlist.track_ids {
                let Some(track) = self.track(*track_id).cloned() else {
                    continue;
                };
                if !seen.insert(track.id) {
                    continue;
                }
                if crate::library::is_local_track(&track) {
                    match crate::library::local_file_path(&track) {
                        Some(file) if file.is_file() => {
                            local_files.insert(track.id, file);
                            tracks.push(track);
                        }
                        _ => skipped_local += 1,
                    }
                } else {
                    tracks.push(track);
                }
            }
        }
        if tracks.is_empty() {
            self.show_toast(
                if skipped_local > 0 {
                    "Локальные файлы плейлистов не найдены на диске — добавлять нечего"
                } else {
                    "В выбранных плейлистах нет треков"
                },
                true,
            );
            return;
        }
        self.rooms.busy = true;
        let added_count = tracks.len();
        let net = self.net.clone();
        let server = room.base();
        let room_id = room.id.clone();
        let token = room.token_for_control();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let mut limits = HashMap::new();
            let result = rooms::seed_room(
                &net,
                &server,
                &room_id,
                &token,
                &[],
                &tracks,
                &local_files,
                &mut limits,
                false,
            )
            .await;
            net.ui(move |app| {
                app.rooms.busy = false;
                for (base, limit) in limits {
                    app.rooms.upload_limits.insert(base, limit);
                }
                match result {
                    Ok(warning) => {
                        let mut message = format!(
                            "В очередь комнаты добавлено: {} {}",
                            added_count,
                            tracks_word(added_count as i64)
                        );
                        if skipped_local > 0 {
                            message.push_str(&format!(", без локальных файлов: {skipped_local}"));
                        }
                        match warning {
                            Some(warning) => app.show_toast(format!("{message}. {warning}"), true),
                            None => app.show_toast(message, false),
                        }
                    }
                    Err(error) => app.show_toast(
                        format!("Не удалось добавить плейлисты: {}", error.message),
                        true,
                    ),
                }
            });
        });
    }

    // -----------------------------------------------------------------------
    // Bulk removals (shared rooms): delete the selected tracks / the whole
    // queue on the server. Same optimistic pattern as [`room_remove_track`]:
    // tracks vanish immediately and reappear only if the request fails.
    // -----------------------------------------------------------------------

    pub fn room_remove_tracks(&mut self, ids: Vec<Uuid>) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        if ids.is_empty() {
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        for id in &ids {
            self.rooms.mark_removing(*id);
        }
        self.rooms.clear_selection();
        let track_ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let net = self.net.clone();
        let token = room.token_for_control();
        let server = room.base();
        let room_id = room.id.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::rest(
                &net,
                "POST",
                &server,
                &format!("/api/v1/rooms/{room_id}/removeTracks"),
                Some(&token),
                Some(json!({ "trackIDs": track_ids })),
                None,
            )
            .await;
            net.ui(move |app| {
                if app.rooms.active_id.as_deref() != Some(room_id.as_str()) {
                    return;
                }
                if let Err(error) = result {
                    for id in &ids {
                        app.rooms.clear_removing(id);
                    }
                    app.show_toast(format!("Не удалось удалить треки: {}", error.message), true);
                }
            });
        });
    }

    pub fn room_clear_queue(&mut self) {
        if !self.rooms.can_control() {
            self.show_toast("Недостаточно прав: комната управляется только хостом", true);
            return;
        }
        let Some(room) = self.rooms.active_room().cloned() else {
            return;
        };
        let ids: Vec<Uuid> = self
            .rooms
            .queue_tracks()
            .into_iter()
            .map(|t| t.id)
            .collect();
        if ids.is_empty() {
            self.show_toast("Очередь уже пуста", false);
            return;
        }
        for id in &ids {
            self.rooms.mark_removing(*id);
        }
        self.rooms.clear_selection();
        let net = self.net.clone();
        let token = room.token_for_control();
        let server = room.base();
        let room_id = room.id.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = rooms::rest(
                &net,
                "POST",
                &server,
                &format!("/api/v1/rooms/{room_id}/clearQueue"),
                Some(&token),
                Some(json!({})),
                None,
            )
            .await;
            net.ui(move |app| {
                if app.rooms.active_id.as_deref() != Some(room_id.as_str()) {
                    return;
                }
                match result {
                    Ok(_) => app.show_toast("Очередь комнаты очищена", false),
                    Err(error) => {
                        for id in &ids {
                            app.rooms.clear_removing(id);
                        }
                        app.show_toast(
                            format!("Не удалось очистить очередь: {}", error.message),
                            true,
                        );
                    }
                }
            });
        });
    }

    // -----------------------------------------------------------------------
    // Player projection
    // -----------------------------------------------------------------------

    pub fn apply_room_playback(&mut self, playback: &RoomPlayback, _force: bool) {
        self.enter_room_mode();
        if playback.repeat_one != self.playback.repeat {
            self.set_repeat_silently(playback.repeat_one);
        }
        let target_id = playback
            .track_id
            .as_ref()
            .and_then(|id| Uuid::parse_str(id).ok());
        let target = target_id.and_then(|id| {
            self.rooms
                .snapshot
                .as_ref()
                .and_then(|snap| snap.tracks.iter().find(|t| t.id == id).cloned())
        });

        if let Some(target) = target {
            if self.playback.current.as_ref().map(|t| t.id) != Some(target.id) {
                self.enter_room_mode();
                let queue = self.rooms.queue_tracks();
                // Start at the live position plus the measured startup lead (the
                // anchor folds in the transit since the server stamped the
                // snapshot): the first audible frame should land on the shared
                // playhead; the residual is accepted (no snap) in favour of
                // gapless audio and re-anchors on the next track change.
                let position = self.room_start_target();
                self.play_room_track(target, queue, position, playback.status == "playing", false);
                return;
            }
        } else {
            if self.playback.current.is_some() {
                self.stop_playback();
            }
            return;
        }
        self.enter_room_mode();
        let queue = self.rooms.queue_tracks();
        self.sync_room_queue(queue);
        let server_position = if playback.status == "playing" {
            self.rooms.live_position()
        } else {
            playback.position
        };
        match playback.status.as_str() {
            "playing" => {
                if self.playback.loading {
                    return;
                }
                if !self.playback.playing {
                    // Resume is a sync event: aim at the live position with the
                    // startup lead and record the issue time for measurement.
                    self.rooms.load_issued_at = Some(Instant::now());
                    self.rooms.pending_snap = true;
                    self.sync_position(self.room_start_target());
                    self.resume_from_room();
                } else if (self.player_snapshot.position - server_position).abs()
                    > rooms::SYNC_RESCUE_SECS
                    && self
                        .rooms
                        .last_correction_seek
                        .map_or(true, |at| at.elapsed() >= Duration::from_secs(5))
                {
                    // Same-track echo while playing: only a gross mismatch earns
                    // a seek; anything smaller is the normal pipeline depth.
                    self.rooms.last_correction_seek = Some(Instant::now());
                    self.rooms.load_issued_at = Some(Instant::now());
                    self.rooms.pending_snap = true;
                    self.sync_position(self.room_start_target());
                }
            }
            "stopped" => {
                if self.playback.playing {
                    self.pause_from_room();
                }
                self.sync_position(0.0);
            }
            _ => {
                if self.playback.playing {
                    self.pause_from_room();
                }
                if (self.player_snapshot.position - playback.position).abs() > 2.5 {
                    self.sync_position(playback.position);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Selection → library
    // -----------------------------------------------------------------------

    pub fn add_room_tracks_to_library(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        let mut skipped = 0;
        let mut new_count = 0;
        for track in tracks {
            let link = track.source_url.trim().to_string();
            if link.is_empty()
                || !link.contains("://")
                || track
                    .source
                    .as_deref()
                    .map(|s| s.eq_ignore_ascii_case("upload"))
                    .unwrap_or(false)
            {
                skipped += 1;
                continue;
            }
            let extracted = crate::model::ExtractedTrack {
                title: track.title.clone(),
                artist: track.artist.clone(),
                duration: track.duration,
                source_url: link,
                stream_url: track.stream_url.clone(),
                thumbnail_url: track.thumbnail_url.clone(),
                source: track.source.clone(),
                is_direct: track.is_direct,
                artwork_data: None,
            };
            let (added, is_new) = self.add_extracted_track(&extracted);
            if is_new {
                new_count += 1;
            }
            if seen.insert(added.id) {
                ids.push(added.id);
            }
        }
        if ids.is_empty() {
            self.show_toast(
                "Загруженные в комнату файлы нельзя добавить в библиотеку",
                true,
            );
            return;
        }
        self.request_save();
        self.flush_save();
        let skipped_note = if skipped > 0 {
            format!(", пропущено загрузок: {skipped}")
        } else {
            String::new()
        };
        if ids.len() == 1 {
            if let Some(track) = self.track(ids[0]) {
                if new_count == 0 {
                    self.show_toast(
                        format!("Этот трек уже есть в библиотеке{skipped_note}"),
                        false,
                    );
                } else {
                    self.show_toast(
                        format!("Добавлено: {}{skipped_note}", track.display_title()),
                        false,
                    );
                }
            }
        } else if new_count == 0 {
            self.show_toast(
                format!("Эти треки уже есть в библиотеке{skipped_note}"),
                false,
            );
        } else {
            self.show_toast(
                format!(
                    "Добавлено: {} {}{skipped_note}",
                    ids.len(),
                    tracks_word(ids.len() as i64)
                ),
                false,
            );
        }
        self.present_playlist_picker(ids, String::new());
    }
}

/// `serverTime` of a WS/REST payload (server wall clock at generation). Absent
/// in some `queue` messages; the anchor then trusts the snapshot as fresh.
fn msg_server_time(value: &Value) -> Option<i64> {
    value
        .get("serverTime")
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

pub async fn resolve_room_ticket(
    net: &Net,
    base: &str,
    room_id: &str,
    token: &str,
    track_id: &str,
    fresh: bool,
) -> Result<(String, f64), AppError> {
    let query = if fresh { "&fresh=1" } else { "" };
    let response = rooms::rest(
        net,
        "GET",
        base,
        &format!("/api/v1/rooms/{room_id}/ticket?trackID={track_id}{query}"),
        Some(token),
        None,
        None,
    )
    .await?;
    let path = response
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::new("Сервер не выдал билет на поток"))?;
    let expires = response
        .get("expiresIn")
        .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)))
        .unwrap_or(900.0);
    Ok((format!("{}{path}", base.trim_end_matches('/')), expires))
}
