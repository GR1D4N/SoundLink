//! Opt-in development hooks (same environment variables as the macOS client)
//! used by headless smoke scripts. A normal launch takes the early return.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::{App, Sheet};

pub struct DevState {
    pub startup_done: bool,
    pub actions: Vec<(Instant, String)>,
    pub pending_stream_nick: Option<String>,
    pub pending_stream_message: Option<String>,
    pub pending_autostream: bool,
    pub pending_autoplay: bool,
}

impl DevState {
    pub fn new() -> Self {
        Self {
            startup_done: false,
            actions: Vec::new(),
            pending_stream_nick: None,
            pending_stream_message: None,
            pending_autostream: false,
            pending_autoplay: false,
        }
    }

    fn env(key: &str) -> Option<String> {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    pub fn run_startup(&mut self, app: &mut App) {
        if self.startup_done {
            return;
        }
        self.startup_done = true;
        app.suppress_playlist_prompt = Self::env("LINKPLAY_NO_PROMPT").as_deref() == Some("1");

        if let Some(raw) = Self::env("SOUNDLINK_ROOM_URL") {
            if let Some(link) = crate::links::RoomLink::parse(&raw) {
                app.join_room_link(link);
            }
        }
        if let Some(raw) = Self::env("SOUNDLINK_STREAM_URL") {
            if let Some(link) = crate::links::StreamLink::parse(&raw) {
                self.pending_stream_nick = Self::env("SOUNDLINK_STREAM_NICK");
                self.pending_stream_message = Self::env("SOUNDLINK_STREAM_MESSAGE");
                app.join_stream_link(link, raw);
            }
        }
        if Self::env("SOUNDLINK_DEV_OPEN_CREATE").as_deref() == Some("1") {
            app.ui.sheet = Sheet::StreamCreate;
        }
        if Self::env("SOUNDLINK_DEV_AUTOSTREAM").as_deref() == Some("1") {
            self.pending_autostream = true;
        }
        if let Some(server) = Self::env("SOUNDLINK_DEV_CREATE_ROOM") {
            app.ui.room_form = Default::default();
            app.ui.room_form.name = "Вечер".into();
            app.ui.room_form.server = server;
            app.ui.room_form.collaborative = true;
            if let Some(playlist) = app.library.playlists.first() {
                app.ui.room_form.selected_playlists.insert(playlist.id);
            }
            app.start_create_room();
            app.ui.sheet = Sheet::RoomCreate;
        }
        if let Some(server) = Self::env("SOUNDLINK_DEV_CREATE_STREAM") {
            app.refresh_audio_sources();
            app.ui.stream_form = Default::default();
            app.ui.stream_form.name = "Auto Stream Test".into();
            app.ui.stream_form.server = server;
            app.ui.stream_form.source_id = app.streams.selected_source_id.clone();
            app.start_new_stream();
        }
        if let Some(sheet) = Self::env("SOUNDLINK_DEV_OPEN_SHEET") {
            match sheet.as_str() {
                "playlist" => {
                    app.ui.playlist_create = crate::app::PlaylistCreateState {
                        name: String::new(),
                        focus: true,
                    };
                    app.ui.sheet = Sheet::PlaylistCreate;
                }
                "room" => {
                    app.ui.room_form = Default::default();
                    app.ui.sheet = Sheet::RoomCreate;
                }
                "stream" => {
                    app.ui.stream_form = Default::default();
                    app.ui.stream_form.source_id = app.streams.selected_source_id.clone();
                    app.ui.stream_create_focus = true;
                    app.ui.sheet = Sheet::StreamCreate;
                }
                "picker" => {
                    let ids: Vec<uuid::Uuid> =
                        app.visible_tracks().iter().take(2).map(|t| t.id).collect();
                    if !ids.is_empty() {
                        app.present_playlist_picker(ids, "1437".into());
                    }
                }
                "edit" => {
                    if let Some(track) = app.visible_tracks().first().cloned() {
                        app.present_track_editor(track.id);
                    }
                }
                "rename" => {
                    if let Some(playlist) = app.library.playlists.first().cloned() {
                        app.ui.rename = Some((playlist.id, playlist.name.clone()));
                        app.ui.rename_focus = true;
                        app.ui.sheet = Sheet::RenamePlaylist(playlist.id);
                    }
                }
                "roomplaylists" => {
                    app.ui.room_picker = Some(HashSet::new());
                    app.ui.sheet = Sheet::RoomPlaylistPicker;
                }
                "confirmqueue" => {
                    app.ui.sheet = Sheet::ConfirmClearQueue;
                }
                "control" => {
                    let saved = crate::model::SavedStream {
                        id: "AbCdEf012345".into(),
                        name: "Auto Stream Test".into(),
                        server_url: "http://127.0.0.1:8090".into(),
                        share_url: "http://127.0.0.1:8090/s/AbCdEf012345#guest".into(),
                        host_token: Some("host".into()),
                        added_at: crate::model::now(),
                        last_joined_at: None,
                    };
                    app.streams.saved.push(saved);
                    app.streams.control_id = Some("AbCdEf012345".into());
                    app.streams.info = Some(crate::model::StreamPublic {
                        id: "AbCdEf012345".into(),
                        name: "Auto Stream Test".into(),
                        created_at: None,
                        live: true,
                        listeners: 4,
                    });
                    app.streams.listeners = 4;
                    app.streams.live = true;
                    app.streams.is_capturing = true;
                    app.streams.is_broadcasting = true;
                    app.streams.level = 0.42;
                    app.streams.bitrate_kbps = 128;
                    app.refresh_audio_sources();
                    app.ui.sheet = Sheet::StreamControl("AbCdEf012345".into());
                }
                "roomview" => {
                    if let Some(room_id) = app
                        .library
                        .tracks
                        .first()
                        .map(|_| "AbCdEf012345".to_string())
                    {
                        let playlist_tracks: Vec<crate::model::Track> = app.visible_tracks();
                        let saved = crate::model::SavedRoom {
                            id: room_id.clone(),
                            name: "Вечер".into(),
                            server_url: "http://127.0.0.1:8090".into(),
                            share_url: format!("http://127.0.0.1:8090/r/{room_id}#guest"),
                            host_token: Some("host".into()),
                            collaborative: true,
                            added_at: crate::model::now(),
                            last_joined_at: None,
                        };
                        app.rooms.saved.push(saved);
                        app.rooms.active_id = Some(room_id.clone());
                        app.rooms.role = "host".into();
                        app.rooms.connection = crate::rooms::Connection::Online;
                        app.rooms.listeners = 3;
                        app.rooms.snapshot = Some(crate::model::RoomPublic {
                            id: room_id.clone(),
                            name: "Вечер".into(),
                            created_at: None,
                            collaborative: true,
                            tracks: playlist_tracks.clone(),
                            queue: playlist_tracks.iter().map(|t| t.server_id()).collect(),
                            playback: crate::model::RoomPlayback {
                                track_id: playlist_tracks.first().map(|t| t.server_id()),
                                status: "playing".into(),
                                position: 12.0,
                                updated_at_ms: chrono::Utc::now().timestamp_millis(),
                                repeat_one: false,
                                shuffle_order: vec![],
                            },
                        });
                        app.rooms.invalidate_queue();
                        app.playback.mode = crate::app::PlaybackMode::Room;
                        app.playback.current = playlist_tracks.first().cloned();
                        app.playback.playing = true;
                        app.playback.loading = false;
                        app.player_snapshot.playing = true;
                        app.player_snapshot.duration = playlist_tracks
                            .first()
                            .and_then(|t| t.duration)
                            .unwrap_or(0.0);
                        app.player_snapshot.position = 12.0;
                        app.open_room(Some(room_id));
                    }
                }
                "streamview" => {
                    let saved = crate::model::SavedStream {
                        id: "AbCdEf012345".into(),
                        name: "Ночной эфир".into(),
                        server_url: "http://127.0.0.1:8090".into(),
                        share_url: "http://127.0.0.1:8090/s/AbCdEf012345#guest".into(),
                        host_token: None,
                        added_at: crate::model::now(),
                        last_joined_at: None,
                    };
                    app.streams.saved.push(saved);
                    app.streams.active_id = Some("AbCdEf012345".into());
                    app.streams.listening_id = Some("AbCdEf012345".into());
                    app.streams.info = Some(crate::model::StreamPublic {
                        id: "AbCdEf012345".into(),
                        name: "Ночной эфир".into(),
                        created_at: None,
                        live: true,
                        listeners: 12,
                    });
                    app.streams.live = true;
                    app.streams.listeners = 12;
                    app.streams.connection = crate::streams::StreamConnection::Online;
                    app.streams.login_nick = Some("слушатель".into());
                    app.streams.user_token = Some("token".into());
                    let now = chrono::Utc::now().timestamp_millis();
                    app.streams.chat = vec![
                        crate::model::StreamChatMessage {
                            id: "1".into(),
                            nick: "Ночной эфир".into(),
                            text: "Добрый вечер! Начинаем.".into(),
                            at: now,
                            host: true,
                        },
                        crate::model::StreamChatMessage {
                            id: "2".into(),
                            nick: "аня".into(),
                            text: "привет".into(),
                            at: now + 1000,
                            host: false,
                        },
                        crate::model::StreamChatMessage {
                            id: "3".into(),
                            nick: "слушатель".into(),
                            text: "Отличный трек".into(),
                            at: now + 2000,
                            host: false,
                        },
                    ];
                    app.open_stream(Some("AbCdEf012345".into()));
                }
                _ => {}
            }
        }

        let mut links: Vec<String> = Vec::new();
        if let Some(list) = Self::env("LINKPLAY_TEST_LINKS") {
            links.extend(
                list.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            );
        } else if let Some(single) = Self::env("LINKPLAY_TEST_LINK") {
            links.push(single);
        }
        for link in links {
            app.submit_input(link);
        }

        if let Some(name) = Self::env("LINKPLAY_SELECT_PLAYLIST") {
            app.selected_playlist = app
                .library
                .playlists
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.id);
        }
        if let Some(names) = Self::env("LINKPLAY_SELECT_PLAYLISTS") {
            app.clear_playlist_selection();
            for raw in names.split(';') {
                if let Some(playlist) = app.library.playlists.iter().find(|p| p.name == raw.trim())
                {
                    app.toggle_playlist_selection(playlist.id);
                }
            }
        }
        if let Some(raw) = Self::env("LINKPLAY_DROP_PATHS") {
            let paths: Vec<String> = raw
                .split(';')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            app.accept_dropped_paths(paths);
        }
        if let Some(search) = Self::env("LINKPLAY_SEARCH") {
            app.search_text = search;
            app.apply_search_now();
        }
        if let Some(list) = Self::env("LINKPLAY_SELECT_INDEXES") {
            let indexes: HashSet<usize> = list
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            let ids: HashSet<uuid::Uuid> = app
                .visible_tracks()
                .iter()
                .enumerate()
                .filter(|(index, _)| indexes.contains(index))
                .map(|(_, track)| track.id)
                .collect();
            app.select_tracks(ids);
        }
        if let Some(list) = Self::env("LINKPLAY_PICKER_INDEXES") {
            let indexes: HashSet<usize> = list
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            let ids: Vec<uuid::Uuid> = app
                .visible_tracks()
                .iter()
                .enumerate()
                .filter(|(index, _)| indexes.contains(index))
                .map(|(_, track)| track.id)
                .collect();
            app.present_playlist_picker(ids, String::new());
        }
        if let Some(choice) = Self::env("LINKPLAY_PICKER_CHOICE") {
            if let Some(prompt) = app.ui.picker.clone() {
                let mut selected = HashSet::new();
                let mut new_name = prompt.suggested_name.clone();
                let mut force_no_new = false;
                for raw in choice.split(';') {
                    let token = raw.trim();
                    if token == "nonew" {
                        force_no_new = true;
                    } else if let Some(value) = token.strip_prefix("new:") {
                        new_name = if value.is_empty() {
                            prompt.suggested_name.clone()
                        } else {
                            value.to_string()
                        };
                    } else if let Some(name) = token.strip_prefix("existing:") {
                        if let Some(playlist) =
                            app.library.playlists.iter().find(|p| p.name == name)
                        {
                            selected.insert(playlist.id);
                        }
                    }
                }
                if force_no_new {
                    new_name.clear();
                }
                app.apply_playlist_picker(&prompt.track_ids, &selected, &new_name);
                app.ui.picker = None;
                app.ui.sheet = Sheet::None;
            }
        }
        if let Some(raw) = Self::env("LINKPLAY_EDIT_INDEX") {
            if let Ok(index) = raw.parse::<usize>() {
                let view = app.visible_tracks();
                if let Some(track) = view.get(index) {
                    if Self::env("LINKPLAY_EDIT_TITLE").is_none()
                        && Self::env("LINKPLAY_EDIT_ARTIST").is_none()
                    {
                        app.present_track_editor(track.id);
                    } else {
                        let title =
                            Self::env("LINKPLAY_EDIT_TITLE").unwrap_or_else(|| track.title.clone());
                        let artist = Self::env("LINKPLAY_EDIT_ARTIST")
                            .unwrap_or_else(|| track.artist.clone());
                        if let Some(updated) = app.update_track_metadata(track.id, &title, &artist)
                        {
                            app.apply_metadata_update(&updated);
                        }
                    }
                }
            }
        }
        if Self::env("LINKPLAY_AUTOPLAY").as_deref() == Some("1") {
            self.pending_autoplay = true;
        }
        // Debug-only: these hooks write files to arbitrary paths taken from the
        // environment, so the shipped release binary never touches the disk
        // here. Smoke scripts run against the debug build.
        #[cfg(debug_assertions)]
        if let Some(path) = Self::env("LINKPLAY_EXPORT_CONFIG") {
            let spec = Self::env("LINKPLAY_EXPORT_CONFIG_KIND").unwrap_or_else(|| "library".into());
            let data: Option<Vec<u8>> = if spec == "library" {
                crate::library::encode_config(
                    crate::library::ConfigKind::Library,
                    &app.library.tracks,
                    &app.library.playlists,
                )
                .ok()
            } else if spec == "playlists" {
                let ids: Vec<uuid::Uuid> = app
                    .selected_playlists_in_order()
                    .iter()
                    .map(|p| p.id)
                    .collect();
                if ids.is_empty() {
                    None
                } else {
                    app.export_playlists_data(&ids)
                }
            } else if let Some(names) = spec.strip_prefix("playlists:") {
                let ids: Vec<uuid::Uuid> = names
                    .split(';')
                    .filter_map(|name| {
                        app.library
                            .playlists
                            .iter()
                            .find(|p| p.name == name.trim())
                            .map(|p| p.id)
                    })
                    .collect();
                if ids.is_empty() {
                    None
                } else {
                    app.export_playlists_data(&ids)
                }
            } else if let Some(name) = spec.strip_prefix("playlist:") {
                let ids: Vec<uuid::Uuid> = app
                    .library
                    .playlists
                    .iter()
                    .filter(|p| p.name == name)
                    .map(|p| p.id)
                    .collect();
                if ids.is_empty() {
                    None
                } else {
                    app.export_playlists_data(&ids)
                }
            } else if spec == "selection" {
                let ids = app.ordered_selected_track_ids();
                let tracks: Vec<crate::model::Track> = ids
                    .iter()
                    .filter_map(|id| app.track(*id).cloned())
                    .collect();
                crate::library::encode_config(crate::library::ConfigKind::Tracks, &tracks, &[]).ok()
            } else {
                None
            };
            if let Some(data) = data {
                let _ = std::fs::write(&path, data);
            }
        }
        if Self::env("LINKPLAY_UI_EXPORT").as_deref() == Some("selected-playlists") {
            app.export_selected_playlists_to_file();
        }
        #[cfg(debug_assertions)]
        if let Some(path) = Self::env("LINKPLAY_EXPORT_LIBRARY") {
            app.flush_save();
            if let Ok(data) = std::fs::read(crate::paths::library_url()) {
                let _ = std::fs::write(&path, data);
            }
        }
        if let Some(actions) = Self::env("LINKPLAY_ACTION") {
            let delay = Self::env("LINKPLAY_ACTION_DELAY")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(2.0);
            let mut when = Instant::now();
            for raw in actions.split(',') {
                when += Duration::from_secs_f64(delay);
                self.actions.push((when, raw.trim().to_string()));
            }
        }
    }

    pub fn tick(&mut self, app: &mut App, now: Instant) {
        if self.pending_autoplay && !app.is_adding && app.import_queue.is_empty() {
            let queue = app.visible_tracks();
            if let Some(first) = queue.first().cloned() {
                self.pending_autoplay = false;
                app.play_track(first, queue);
            }
        }
        if self.pending_autostream {
            self.pending_autostream = false;
            app.refresh_audio_sources();
            app.ui.stream_form.name = "Auto Stream Test".into();
            app.ui.stream_form.server = "http://127.0.0.1:8090".into();
            app.ui.stream_form.source_id = app
                .streams
                .selected_source_id
                .clone()
                .or_else(|| app.streams.sources.first().map(|s| s.id.clone()));
            app.start_new_stream();
        }

        if let Some(nick) = self.pending_stream_nick.clone() {
            if app.streams.active_id.is_some()
                && app.streams.user_token.is_none()
                && !app.streams.is_logging_in
            {
                self.pending_stream_nick = None;
                app.login_stream(nick);
            }
        }
        if let Some(message) = self.pending_stream_message.clone() {
            if app.streams.user_token.is_some() {
                self.pending_stream_message = None;
                app.send_chat(message);
            }
        }

        let due: Vec<String> = self
            .actions
            .iter()
            .filter(|(when, _)| *when <= now)
            .map(|(_, action)| action.clone())
            .collect();
        if !due.is_empty() {
            self.actions.retain(|(when, _)| *when > now);
            for action in due {
                match action.as_str() {
                    "pause" => app.toggle_play_pause(),
                    "resume" => app.toggle_play_pause(),
                    "next" => app.next_track(),
                    "prev" => app.previous_track(),
                    "repeat" => app.toggle_repeat(),
                    "mute" => app.toggle_mute(),
                    "playall" => {
                        let queue = app.visible_tracks();
                        app.play_all(queue);
                    }
                    "shuffle" => {
                        let queue = app.visible_tracks();
                        app.shuffle_and_play(queue);
                    }
                    "delselection" => app.delete_selected_tracks(),
                    other if other.starts_with("seek:") => {
                        if let Ok(seconds) = other[5..].parse::<f64>() {
                            app.seek_to(seconds);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
