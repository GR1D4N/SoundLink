//! Application state and the single-threaded UI update loop. Async jobs report
//! back through `Event::Ui` closures applied here, so all library and playback
//! state stays on the UI thread (same ownership model as the SwiftUI client).

mod dev;
mod import;
mod playback;
mod room_impl;
mod stream_impl;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use egui::{ColorImage, TextureHandle, TextureOptions};
use tokio::sync::mpsc::UnboundedReceiver;
use uuid::Uuid;

use crate::events::Event;
use crate::library::{self, ConfigKind, ImportedConfig};
use crate::links::{RoomLink, StreamLink};
use crate::model::{ExtractedTrack, Library, Playlist, Track};
use crate::net::Net;
use crate::paths;
use crate::rooms::RoomsState;
use crate::services::artwork;
use crate::services::capture::CaptureHandle;
use crate::services::player::{PlayerHandle, PlayerSnapshot};
use crate::streams::StreamConnection;
use crate::streams::StreamsState;
use crate::util::{canonical_link_key, tracks_word, TimeFormat};

pub use import::ImportOutcome;
pub use playback::{PlaybackMode, PlaybackState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sheet {
    None,
    PlaylistPicker,
    TrackEditor(Uuid),
    PlaylistCreate,
    RoomCreate,
    StreamCreate,
    StreamControl(String),
    RenamePlaylist(Uuid),
    /// Confirmation before clearing the whole server-side room queue.
    ConfirmClearQueue,
    /// Pick local playlists to push into the active room's queue.
    RoomPlaylistPicker,
}

#[derive(Clone)]
pub struct Toast {
    pub text: String,
    pub is_error: bool,
    pub created: Instant,
    pub duration: Duration,
}

#[derive(Clone)]
pub struct PickerState {
    pub track_ids: Vec<Uuid>,
    pub suggested_name: String,
    pub selected: HashSet<Uuid>,
    pub new_name: String,
    pub focus_name: bool,
}

#[derive(Clone)]
pub struct EditState {
    pub track_id: Uuid,
    pub title: String,
    pub artist: String,
}

#[derive(Default, Clone)]
pub struct PlaylistCreateState {
    pub name: String,
    pub focus: bool,
}

#[derive(Clone)]
pub struct ServerStatus {
    pub text: String,
    pub success: bool,
}

#[derive(Clone)]
pub struct RoomCreateState {
    pub name: String,
    pub server: String,
    pub sources: String,
    pub selected_playlists: HashSet<Uuid>,
    pub collaborative: bool,
    pub creating: bool,
    pub error: Option<String>,
    pub server_checking: bool,
    pub server_status: Option<ServerStatus>,
    pub created_share: Option<String>,
}

impl Default for RoomCreateState {
    fn default() -> Self {
        Self {
            name: String::new(),
            server: String::new(),
            sources: String::new(),
            selected_playlists: HashSet::new(),
            collaborative: true,
            creating: false,
            error: None,
            server_checking: false,
            server_status: None,
            created_share: None,
        }
    }
}

#[derive(Clone)]
pub struct StreamCreateState {
    pub name: String,
    pub server: String,
    pub source_id: Option<String>,
    pub creating: bool,
    pub error: Option<String>,
    pub server_checking: bool,
    pub server_status: Option<ServerStatus>,
}

impl Default for StreamCreateState {
    fn default() -> Self {
        // Never enumerate CoreAudio devices here: this runs on the UI thread
        // and can stall while audio sessions change. Sources are filled in
        // asynchronously by App::refresh_audio_sources.
        Self {
            name: String::new(),
            server: String::new(),
            source_id: None,
            creating: false,
            error: None,
            server_checking: false,
            server_status: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DragPayload {
    Tracks(Vec<Uuid>),
    Playlist(Uuid),
}

pub struct UiState {
    pub sheet: Sheet,
    pub picker: Option<PickerState>,
    pub edit: Option<EditState>,
    pub playlist_create: PlaylistCreateState,
    pub room_form: RoomCreateState,
    pub stream_form: StreamCreateState,
    pub rename: Option<(Uuid, String)>,
    pub drag: Option<DragPayload>,
    pub playlist_row_rects: Vec<(Uuid, egui::Rect)>,
    pub link_focus_request: u64,
    pub version_reveal: bool,
    pub title_clicks: u8,
    pub title_click_at: Option<Instant>,
    pub scroll_content_top: bool,
    pub link_has_focus: bool,
    pub search_has_focus: bool,
    pub path_menu_open: bool,
    pub path_menu_pos: Option<egui::Pos2>,
    pub path_menu_skip_outside: bool,
    pub last_link_focus_request: u64,
    pub picker_came_from_selection: bool,
    pub track_edit_focus: bool,
    pub stream_create_focus: bool,
    pub rename_focus: bool,
    pub nick_focus: bool,
    pub chat_focus: bool,
    pub control_chat_focus: bool,
    pub room_add_text: String,
    pub room_add_focus: bool,
    /// Multi-selection for the "add playlists to queue" sheet (room view).
    pub room_picker: Option<HashSet<Uuid>>,
    pub stream_login_nick: String,
    pub stream_login_focus: bool,
    pub stream_chat_draft: String,
    pub stream_chat_focus: bool,
    pub control_chat_draft: String,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            sheet: Sheet::None,
            picker: None,
            edit: None,
            playlist_create: PlaylistCreateState::default(),
            room_form: RoomCreateState::default(),
            stream_form: StreamCreateState::default(),
            rename: None,
            drag: None,
            playlist_row_rects: Vec::new(),
            link_focus_request: 0,
            version_reveal: false,
            title_clicks: 0,
            title_click_at: None,
            scroll_content_top: false,
            link_has_focus: false,
            search_has_focus: false,
            path_menu_open: false,
            path_menu_pos: None,
            path_menu_skip_outside: false,
            last_link_focus_request: 0,
            picker_came_from_selection: false,
            track_edit_focus: false,
            stream_create_focus: false,
            rename_focus: false,
            nick_focus: false,
            chat_focus: false,
            control_chat_focus: false,
            room_add_text: String::new(),
            room_add_focus: false,
            room_picker: None,
            stream_login_nick: String::new(),
            stream_login_focus: false,
            stream_chat_draft: String::new(),
            stream_chat_focus: false,
            control_chat_draft: String::new(),
        }
    }
}

pub struct App {
    pub net: Net,
    pub events: UnboundedReceiver<Event>,
    pub player: PlayerHandle,
    pub capture: CaptureHandle,

    pub library: Library,
    pub library_loaded: bool,
    pub selected_playlist: Option<Uuid>,
    pub selected_room: Option<String>,
    pub selected_stream: Option<String>,
    pub search_text: String,
    pub applied_search: String,
    pub search_debounce_at: Option<Instant>,
    pub selected_tracks: HashSet<Uuid>,
    pub selection_anchor: Option<Uuid>,
    pub selected_playlists: HashSet<Uuid>,

    pub link_input: String,
    pub is_adding: bool,
    pub import_queue: VecDeque<String>,
    pub suppress_playlist_prompt: bool,

    pub toast: Option<Toast>,

    pub rooms: RoomsState,
    pub streams: StreamsState,
    pub playback: PlaybackState,
    pub ui: UiState,

    pub volume: f64,
    pub last_nonzero_volume: f64,
    pub player_snapshot: PlayerSnapshot,

    pub artwork_textures: HashMap<String, TextureHandle>,
    pub artwork_pending: HashSet<String>,
    /// key -> when the fetch failed. A repeat is allowed after 15 minutes; the
    /// key is dropped on success.
    pub artwork_failed: HashMap<String, Instant>,

    pub pending_save: bool,
    pub save_at: Option<Instant>,
    pub pending_save_inflight: bool,
    pub save_requested_after_inflight: bool,

    /// Debounced `settings.json` volume write (V15): set on every slider tick,
    /// flushed from `tick()`; `flush_save_immediate` writes it on exit.
    pub volume_save_at: Option<Instant>,

    /// Last surfaced engine output error (К2 UI-стык): the audio callback can
    /// re-report the same failure every tick, so `tick_player` toasts only on
    /// a change.
    pub last_output_error: Option<String>,

    /// Guard so the async save panel is not spawned twice (V11).
    pub export_dialog_open: bool,

    pub startup_links: Vec<String>,
    pub last_frame: Instant,
    /// IPC queue is polled at most every 200 ms instead of every frame (M10).
    pub last_ipc_poll: Instant,
    pub titlebar_styled: bool,
    pub dev: dev::DevState,
}

impl App {
    pub fn new(
        net: Net,
        events: UnboundedReceiver<Event>,
        player: PlayerHandle,
        capture: CaptureHandle,
        ingest_sink: std::sync::Arc<crate::streams::IngestSink>,
        startup_links: Vec<String>,
    ) -> Self {
        paths::ensure_directories();
        let volume = Self::load_volume().unwrap_or(0.8).clamp(0.0, 1.0);
        let last_nonzero = if volume > 0.001 { volume } else { 0.8 };
        let mut app = Self {
            net,
            events,
            player,
            capture,
            library: Library::default(),
            library_loaded: false,
            selected_playlist: None,
            selected_room: None,
            selected_stream: None,
            search_text: String::new(),
            applied_search: String::new(),
            search_debounce_at: None,
            selected_tracks: HashSet::new(),
            selection_anchor: None,
            selected_playlists: HashSet::new(),
            link_input: String::new(),
            is_adding: false,
            import_queue: VecDeque::new(),
            suppress_playlist_prompt: false,
            toast: None,
            rooms: RoomsState::new(),
            streams: StreamsState::new(),
            playback: PlaybackState::default(),
            ui: UiState::default(),
            volume,
            last_nonzero_volume: last_nonzero,
            player_snapshot: PlayerSnapshot::default(),
            artwork_textures: HashMap::new(),
            artwork_pending: HashSet::new(),
            artwork_failed: HashMap::new(),
            pending_save: false,
            save_at: None,
            pending_save_inflight: false,
            save_requested_after_inflight: false,
            volume_save_at: None,
            last_output_error: None,
            export_dialog_open: false,
            startup_links,
            last_frame: Instant::now(),
            last_ipc_poll: Instant::now()
                .checked_sub(Duration::from_millis(200))
                .unwrap_or_else(Instant::now),
            titlebar_styled: false,
            dev: dev::DevState::new(),
        };
        // P5: the capture encoder thread was given this exact sink in
        // `main()`; `StreamsState::new` could not know it, so the Arcs are
        // unified here before any broadcast can start.
        app.streams.ingest = ingest_sink;
        app.player.set_volume(app.volume as f32);
        if let Some(notice) = app.streams.startup_notice.take() {
            app.show_toast(notice, true);
        }
        if let Some(notice) = app.rooms.startup_notice.take() {
            app.show_toast(notice, true);
        }
        app.start_library_load();
        app
    }

    fn settings_path() -> std::path::PathBuf {
        paths::support_dir().join("settings.json")
    }

    fn load_volume() -> Option<f64> {
        let data = std::fs::read(Self::settings_path()).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&data).ok()?;
        value.get("volume").and_then(|v| v.as_f64())
    }

    fn persist_volume(&self) {
        let data = serde_json::json!({ "volume": self.volume });
        if let Ok(bytes) = serde_json::to_vec_pretty(&data) {
            let _ = library::write_atomic(&Self::settings_path(), &bytes);
        }
    }

    /// В15: the slider fires `set_volume` on every drag tick — write with a
    /// 400 ms debounce instead of hammering the disk.
    fn schedule_volume_save(&mut self) {
        self.volume_save_at = Some(Instant::now() + Duration::from_millis(400));
    }

    fn start_library_load(&mut self) {
        let net = self.net.clone();
        let path = paths::library_url();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let loaded = tokio::task::spawn_blocking(move || library::load(&path))
                .await
                .unwrap_or_else(|_| library::LoadedLibrary {
                    library: Library::default(),
                    changed: false,
                    missing_local: 0,
                    had_nested_playlists: false,
                    did_load: false,
                    corrupted: false,
                });
            net.ui(move |app| app.finish_loading_library(loaded));
        });
    }

    fn finish_loading_library(&mut self, loaded: library::LoadedLibrary) {
        if loaded.corrupted {
            // К3: the file exists but does not parse. Move the damaged bytes
            // aside first — the next save creates a fresh file and the copy
            // stays recoverable. Everything else proceeds with an empty
            // library.
            let path = paths::library_url();
            let text = match library::quarantine(&path) {
                Some(moved) => format!(
                    "Библиотека повреждена — копия сохранена как {}, создана новая",
                    moved
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                None => "Библиотека повреждена — копию сохранить не удалось, запись на диск может не сработать; библиотеку удалось начать заново"
                    .to_string(),
            };
            self.show_toast(text, true);
            self.library = Library::default();
            self.library_loaded = true;
            self.after_library_loaded();
            return;
        }
        if !loaded.did_load {
            self.library_loaded = true;
            self.after_library_loaded();
            return;
        }
        self.library = loaded.library;
        self.library_loaded = true;
        self.prune_artwork_cache();
        if loaded.changed || loaded.had_nested_playlists {
            self.request_save();
        }
        if loaded.missing_local > 0 {
            // М7: entries survive a detached disk/offline share; they are
            // pruned only when playback actually hits the missing file.
            self.show_toast(
                format!(
                    "Недоступных локальных треков: {} — они останутся в библиотеке, проверка при воспроизведении",
                    loaded.missing_local
                ),
                true,
            );
        }
        self.after_library_loaded();
    }

    fn after_library_loaded(&mut self) {
        // В12: source enumeration is deferred off `StreamsState::new` (it used
        // to block the UI thread in WASAPI); the list fills in from a background
        // job once the library is ready.
        self.refresh_audio_sources();
        let links = std::mem::take(&mut self.startup_links);
        for link in links {
            self.submit_input(link);
        }
        let mut dev = std::mem::replace(&mut self.dev, dev::DevState::new());
        dev.run_startup(self);
        self.dev = dev;
    }

    // -----------------------------------------------------------------------
    // Library mutations
    // -----------------------------------------------------------------------

    pub fn request_save(&mut self) {
        self.pending_save = true;
        self.save_at = Some(Instant::now() + Duration::from_millis(350));
    }

    pub fn flush_save(&mut self) {
        self.save_at = None;
        if !self.pending_save {
            return;
        }
        self.pending_save = false;
        if self.pending_save_inflight {
            self.save_requested_after_inflight = true;
            return;
        }
        self.pending_save_inflight = true;
        let net = self.net.clone();
        let snapshot = self.library.clone();
        let path = paths::library_url();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let _ = tokio::task::spawn_blocking(move || library::write(&snapshot, &path)).await;
            net.ui(|app| {
                app.pending_save_inflight = false;
                if app.save_requested_after_inflight {
                    app.save_requested_after_inflight = false;
                    app.request_save();
                    app.flush_save();
                }
            });
        });
    }

    pub fn track(&self, id: Uuid) -> Option<&Track> {
        self.library.tracks.iter().find(|t| t.id == id)
    }

    pub fn track_mut(&mut self, id: Uuid) -> Option<&mut Track> {
        self.library.tracks.iter_mut().find(|t| t.id == id)
    }

    pub fn selected_playlist_ref(&self) -> Option<&Playlist> {
        let id = self.selected_playlist?;
        self.library.playlists.iter().find(|p| p.id == id)
    }

    pub fn current_title(&self) -> String {
        self.selected_playlist_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "ALL TRACK’S".to_string())
    }

    /// Tracks in the current view (playlist order or newest first), filtered by
    /// the applied search query.
    pub fn visible_tracks(&self) -> Vec<Track> {
        let base: Vec<Track> = if let Some(playlist) = self.selected_playlist_ref() {
            playlist
                .track_ids
                .iter()
                .filter_map(|id| self.track(*id).cloned())
                .collect()
        } else {
            let mut tracks = self.library.tracks.clone();
            tracks.sort_by(|a, b| b.added_at.cmp(&a.added_at));
            tracks
        };
        if self.applied_search.is_empty() {
            return base;
        }
        let needle = self.applied_search.to_lowercase();
        base.into_iter()
            .filter(|track| {
                let key = format!(
                    "{}\n{}",
                    track.display_title().to_lowercase(),
                    track.artist.to_lowercase()
                );
                key.contains(&needle)
            })
            .collect()
    }

    pub fn toggle_track_selection(&mut self, track_id: Uuid, extend: bool) {
        let tracks = self.visible_tracks();
        if extend {
            if let Some(anchor) = self.selection_anchor {
                if let (Some(from), Some(to)) = (
                    tracks.iter().position(|t| t.id == anchor),
                    tracks.iter().position(|t| t.id == track_id),
                ) {
                    let (start, end) = if from <= to { (from, to) } else { (to, from) };
                    for track in &tracks[start..=end] {
                        self.selected_tracks.insert(track.id);
                    }
                    return;
                }
            }
        }
        if self.selected_tracks.contains(&track_id) {
            self.selected_tracks.remove(&track_id);
            if self.selection_anchor == Some(track_id) {
                self.selection_anchor = None;
            }
        } else {
            self.selected_tracks.insert(track_id);
            self.selection_anchor = Some(track_id);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_tracks.clear();
        self.selection_anchor = None;
    }

    pub fn ordered_selected_track_ids(&self) -> Vec<Uuid> {
        self.visible_tracks()
            .into_iter()
            .map(|t| t.id)
            .filter(|id| self.selected_tracks.contains(id))
            .collect()
    }

    pub fn select_tracks(&mut self, ids: HashSet<Uuid>) {
        self.selected_tracks = ids;
        self.selection_anchor = None;
    }

    pub fn ordered_playlists(&self) -> Vec<Playlist> {
        self.library.playlists.clone()
    }

    pub fn create_playlist(&mut self, name: &str) -> Playlist {
        let mut base = name.trim().to_string();
        if base.is_empty() {
            base = "Новый плейлист".into();
        }
        let name = self.unique_playlist_name(&base);
        let playlist = Playlist::new(name);
        self.library.playlists.push(playlist.clone());
        self.selected_playlist = Some(playlist.id);
        self.selected_room = None;
        self.selected_stream = None;
        self.clear_selection();
        self.clear_playlist_selection();
        self.request_save();
        playlist
    }

    fn unique_playlist_name(&self, base: &str) -> String {
        let names: HashSet<&str> = self
            .library
            .playlists
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        if !names.contains(base) {
            return base.to_string();
        }
        let mut index = 2;
        loop {
            let candidate = format!("{base} {index}");
            if !names.contains(candidate.as_str()) {
                return candidate;
            }
            index += 1;
        }
    }

    pub fn create_playlist_and_add(&mut self, name: &str, track_ids: &[Uuid]) -> Playlist {
        let playlist = self.create_playlist(name);
        self.add_tracks_to_playlist(track_ids, playlist.id);
        playlist
    }

    pub fn rename_playlist(&mut self, id: Uuid, new_name: &str) {
        let name = new_name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(playlist) = self.library.playlists.iter_mut().find(|p| p.id == id) {
            playlist.name = name.to_string();
            self.request_save();
        }
    }

    pub fn delete_playlist(&mut self, id: Uuid) {
        self.library.playlists.retain(|p| p.id != id);
        self.selected_playlists.remove(&id);
        if self.selected_playlist == Some(id) {
            self.selected_playlist = None;
        }
        self.request_save();
        self.show_toast("Плейлист удалён", false);
    }

    /// Deletes the playlist together with every track it contained — the full
    /// "remove from library" action from the sidebar context menu.
    pub fn delete_playlist_from_library(&mut self, id: Uuid) {
        let Some(playlist) = self.library.playlists.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let track_ids: HashSet<Uuid> = playlist.track_ids.iter().copied().collect();
        if let Some(current) = self.playback.current.as_ref() {
            if track_ids.contains(&current.id) {
                self.stop_playback();
            }
        }
        self.delete_playlist(id);
        // `remove_tracks_from_library` reports its own count; the playlist toast
        // is replaced by the combined summary below.
        self.remove_tracks_from_library(&track_ids);
        if track_ids.is_empty() {
            self.show_toast(
                format!("Плейлист «{}» удалён из библиотеки", playlist.name),
                false,
            );
        } else {
            self.show_toast(
                format!(
                    "Плейлист «{}» и его треки ({}) удалены из библиотеки",
                    playlist.name,
                    track_ids.len()
                ),
                false,
            );
        }
    }

    /// Reorders playlists by dropping the dragged playlist onto another row.
    pub fn move_playlist(&mut self, id: Uuid, target: Uuid) {
        if id == target {
            return;
        }
        let Some(from) = self.library.playlists.iter().position(|p| p.id == id) else {
            return;
        };
        let Some(to) = self.library.playlists.iter().position(|p| p.id == target) else {
            return;
        };
        let moved = self.library.playlists.remove(from);
        self.library.playlists.insert(to, moved);
        self.request_save();
    }

    pub fn add_tracks_to_playlist(&mut self, track_ids: &[Uuid], playlist_id: Uuid) {
        let Some(index) = self
            .library
            .playlists
            .iter()
            .position(|p| p.id == playlist_id)
        else {
            return;
        };
        let known: HashSet<Uuid> = self.library.tracks.iter().map(|t| t.id).collect();
        let mut seen: HashSet<Uuid> = self.library.playlists[index]
            .track_ids
            .iter()
            .copied()
            .collect();
        let mut added = 0;
        for id in track_ids {
            if known.contains(id) && seen.insert(*id) {
                self.library.playlists[index].track_ids.push(*id);
                added += 1;
            }
        }
        if added == 0 {
            let name = self.library.playlists[index].name.clone();
            self.show_toast(format!("Уже в плейлисте «{name}»"), false);
            return;
        }
        let name = self.library.playlists[index].name.clone();
        self.request_save();
        self.show_toast(format!("Добавлено в «{name}»: {added}"), false);
    }

    pub fn remove_tracks_from_playlist(&mut self, track_ids: &HashSet<Uuid>, playlist_id: Uuid) {
        if track_ids.is_empty() {
            return;
        }
        if let Some(index) = self
            .library
            .playlists
            .iter()
            .position(|p| p.id == playlist_id)
        {
            let before = self.library.playlists[index].track_ids.len();
            self.library.playlists[index]
                .track_ids
                .retain(|id| !track_ids.contains(id));
            let removed = before - self.library.playlists[index].track_ids.len();
            if removed > 0 {
                let name = self.library.playlists[index].name.clone();
                self.request_save();
                if removed > 1 {
                    self.show_toast(format!("Убрано из «{name}»: {removed}"), false);
                }
            }
        }
    }

    pub fn move_track_in_playlist(&mut self, playlist_id: Uuid, index: usize, offset: isize) {
        let Some(pl_index) = self
            .library
            .playlists
            .iter()
            .position(|p| p.id == playlist_id)
        else {
            return;
        };
        let ids = &mut self.library.playlists[pl_index].track_ids;
        let Some(target) = index.checked_add_signed(offset) else {
            return;
        };
        if index < ids.len() && target < ids.len() {
            ids.swap(index, target);
            self.request_save();
        }
    }

    pub fn add_extracted_track(&mut self, extracted: &ExtractedTrack) -> (Track, bool) {
        let key = canonical_link_key(&extracted.source_url);
        if let Some(index) = self
            .library
            .tracks
            .iter()
            .position(|t| canonical_link_key(&t.source_url) == key)
        {
            let mut existing = self.library.tracks[index].clone();
            let previous_thumbnail = existing.thumbnail_url.clone();
            if (existing.title.trim().is_empty() || existing.title == "Без названия")
                && !extracted.title.trim().is_empty()
            {
                existing.title = extracted.title.clone();
            }
            if existing.artist.trim().is_empty() && !extracted.artist.trim().is_empty() {
                existing.artist = extracted.artist.clone();
            }
            if existing.duration.is_none() {
                existing.duration = extracted.duration;
            }
            if existing.thumbnail_url.is_none() {
                existing.thumbnail_url = extracted.thumbnail_url.clone();
            }
            if existing.source.is_none() {
                existing.source = extracted.source.clone();
            }
            if existing.stream_url.is_none() {
                existing.stream_url = extracted.stream_url.clone();
            }
            if crate::services::vk::is_vk_track_link(&extracted.source_url)
                && existing.source_url.len() < extracted.source_url.len()
            {
                existing.source_url = extracted.source_url.clone();
            }
            self.library.tracks[index] = existing.clone();
            if existing.thumbnail_url != previous_thumbnail {
                let mut previous = existing.clone();
                previous.thumbnail_url = previous_thumbnail;
                artwork::remove(&previous);
            }
            return (existing, false);
        }
        let track = extracted.make_track();
        if let Some(data) = extracted.artwork_data.as_ref() {
            if track.thumbnail_url.is_none() {
                artwork::save_embedded(&track, data);
            }
        }
        self.library.tracks.push(track.clone());
        (track, true)
    }

    pub fn remove_tracks_from_library(&mut self, ids: &HashSet<Uuid>) {
        if ids.is_empty() {
            return;
        }
        let removed_artwork: Vec<Track> = self
            .library
            .tracks
            .iter()
            .filter(|t| ids.contains(&t.id))
            .cloned()
            .collect();
        self.library.tracks.retain(|t| !ids.contains(&t.id));
        for playlist in &mut self.library.playlists {
            playlist.track_ids.retain(|id| !ids.contains(id));
        }
        self.selected_tracks.retain(|id| !ids.contains(id));
        if let Some(anchor) = self.selection_anchor {
            if ids.contains(&anchor) {
                self.selection_anchor = None;
            }
        }
        for track in removed_artwork {
            artwork::remove(&track);
        }
        self.prune_artwork_cache();
        self.request_save();
        if ids.len() == 1 {
            self.show_toast("Трек удалён из библиотеки", false);
        } else {
            self.show_toast(
                format!(
                    "Удалено {} {} из библиотеки",
                    ids.len(),
                    tracks_word(ids.len() as i64)
                ),
                false,
            );
        }
    }

    pub fn remove_broken_local_track(&mut self, track_id: Uuid) {
        if let Some(track) = self.track(track_id).cloned() {
            let mut ids = HashSet::new();
            ids.insert(track_id);
            self.library.tracks.retain(|t| t.id != track_id);
            for playlist in &mut self.library.playlists {
                playlist.track_ids.retain(|id| *id != track_id);
            }
            artwork::remove(&track);
            self.request_save();
            self.show_toast(
                format!(
                    "Файл не найден — «{}» удалён из библиотеки",
                    track.display_title()
                ),
                true,
            );
        }
    }

    pub fn update_track_metadata(
        &mut self,
        track_id: Uuid,
        title: &str,
        artist: &str,
    ) -> Option<Track> {
        let track = self.track_mut(track_id)?;
        let new_title = title.trim().to_string();
        let new_artist = artist.trim().to_string();
        if track.title == new_title && track.artist == new_artist {
            return None;
        }
        track.title = new_title;
        track.artist = new_artist;
        let updated = track.clone();
        self.request_save();
        self.show_toast("Трек обновлён", false);
        Some(updated)
    }

    fn prune_artwork_cache(&mut self) {
        let keeping: HashSet<String> = self.library.tracks.iter().map(artwork::cache_key).collect();
        // Drop failed-key entries for tracks no longer in the library, so the
        // TTL map does not grow across deletes/imports.
        self.artwork_failed.retain(|key, _| keeping.contains(key));
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let _net = net_task;
            let _ = tokio::task::spawn_blocking(move || artwork::prune_orphans(&keeping)).await;
        });
    }

    pub fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            is_error,
            created: Instant::now(),
            duration: Duration::from_secs_f32(if is_error { 6.0 } else { 3.2 }),
        });
    }

    // -----------------------------------------------------------------------
    // Playlist picker
    // -----------------------------------------------------------------------

    pub fn present_playlist_picker(&mut self, track_ids: Vec<Uuid>, suggested_name: String) {
        if self.suppress_playlist_prompt || track_ids.is_empty() {
            return;
        }
        self.ui.picker = Some(PickerState {
            track_ids,
            suggested_name: suggested_name.clone(),
            selected: HashSet::new(),
            new_name: suggested_name,
            focus_name: true,
        });
        self.ui.sheet = Sheet::PlaylistPicker;
    }

    pub fn present_track_editor(&mut self, track_id: Uuid) {
        let Some(track) = self.track(track_id) else {
            return;
        };
        self.ui.edit = Some(EditState {
            track_id,
            title: track.title.clone(),
            artist: track.artist.clone(),
        });
        self.ui.track_edit_focus = true;
        self.ui.sheet = Sheet::TrackEditor(track_id);
    }

    pub fn apply_playlist_picker(
        &mut self,
        track_ids: &[Uuid],
        selected_playlist_ids: &HashSet<Uuid>,
        new_playlist_name: &str,
    ) {
        let known: HashSet<Uuid> = self.library.tracks.iter().map(|t| t.id).collect();
        let valid: Vec<Uuid> = track_ids
            .iter()
            .copied()
            .filter(|id| known.contains(id))
            .collect();
        if valid.is_empty() {
            return;
        }
        let name = new_playlist_name.trim();
        let created = if !name.is_empty() {
            let unique = self.unique_playlist_name(name);
            let playlist = Playlist::new(unique);
            self.library.playlists.push(playlist.clone());
            Some(playlist)
        } else {
            None
        };
        let mut targets: Vec<Uuid> = self
            .library
            .playlists
            .iter()
            .filter(|p| selected_playlist_ids.contains(&p.id))
            .map(|p| p.id)
            .collect();
        if let Some(created) = &created {
            targets.push(created.id);
        }
        if targets.is_empty() {
            self.show_toast(
                if valid.len() == 1 {
                    "Трек остался в библиотеке"
                } else {
                    "Треки остались в библиотеке"
                },
                false,
            );
            return;
        }
        let mut total_added = 0;
        let mut names: Vec<String> = Vec::new();
        for target in &targets {
            if let Some(index) = self.library.playlists.iter().position(|p| p.id == *target) {
                let mut seen: HashSet<Uuid> = self.library.playlists[index]
                    .track_ids
                    .iter()
                    .copied()
                    .collect();
                let before = self.library.playlists[index].track_ids.len();
                for id in &valid {
                    if seen.insert(*id) {
                        self.library.playlists[index].track_ids.push(*id);
                    }
                }
                let added = self.library.playlists[index].track_ids.len() - before;
                if added > 0 {
                    total_added += added;
                    names.push(self.library.playlists[index].name.clone());
                }
            }
        }
        if let Some(created) = &created {
            // Keep the current selection if the user is already inside a room
            // or a stream view; otherwise switch to the newly created playlist.
            if self.selected_room.is_none() && self.selected_stream.is_none() {
                self.selected_playlist = Some(created.id);
            }
        }
        self.request_save();
        if let Some(created) = &created {
            if names.len() > 1 {
                self.show_toast(
                    format!(
                        "Плейлист «{}» и ещё {}: {} {}",
                        created.name,
                        names.len() - 1,
                        total_added,
                        tracks_word(total_added as i64)
                    ),
                    false,
                );
            } else {
                self.show_toast(
                    format!(
                        "Плейлист «{}»: {} {}",
                        created.name,
                        total_added,
                        tracks_word(total_added as i64)
                    ),
                    false,
                );
            }
        } else if names.len() > 1 {
            self.show_toast(
                format!("Добавлено в плейлисты ({}): {}", names.len(), total_added),
                false,
            );
        } else if let Some(only) = names.first() {
            self.show_toast(format!("Добавлено в «{only}»: {total_added}"), false);
        } else {
            self.show_toast("Уже в выбранных плейлистах", false);
        }
    }

    // -----------------------------------------------------------------------
    // Navigation / selection of playlists
    // -----------------------------------------------------------------------

    pub fn handle_playlist_click(&mut self, id: Uuid, toggle_selection: bool) {
        if !self.library.playlists.iter().any(|p| p.id == id) {
            return;
        }
        if toggle_selection {
            self.toggle_playlist_selection(id);
        } else {
            self.selected_room = None;
            self.selected_stream = None;
            self.clear_playlist_selection();
            self.selected_playlist = Some(id);
            self.selected_tracks.clear();
            self.selection_anchor = None;
            self.ui.scroll_content_top = true;
        }
    }

    pub fn open_room(&mut self, id: Option<String>) {
        if id.is_some() {
            self.clear_selection();
            self.clear_playlist_selection();
            self.selected_playlist = None;
        }
        if id.is_some() {
            self.selected_stream = None;
        }
        self.selected_room = id;
        if self.selected_room.is_none() {
            self.selected_stream = None;
        }
    }

    pub fn open_stream(&mut self, id: Option<String>) {
        if id.is_some() {
            self.clear_selection();
            self.clear_playlist_selection();
            self.selected_playlist = None;
            self.selected_room = None;
        }
        self.selected_stream = id;
    }

    pub fn toggle_playlist_selection(&mut self, id: Uuid) {
        if self.selected_playlists.contains(&id) {
            self.selected_playlists.remove(&id);
        } else {
            self.selected_playlists.insert(id);
        }
    }

    pub fn clear_playlist_selection(&mut self) {
        self.selected_playlists.clear();
    }

    pub fn selected_playlists_in_order(&self) -> Vec<Playlist> {
        self.library
            .playlists
            .iter()
            .filter(|p| self.selected_playlists.contains(&p.id))
            .cloned()
            .collect()
    }

    // -----------------------------------------------------------------------
    // Import
    // -----------------------------------------------------------------------

    pub fn import_link(&mut self, input: String) {
        if input.trim().is_empty() || self.is_adding {
            return;
        }
        self.is_adding = true;
        let net = self.net.clone();
        let net_task = net.clone();
        net.spawn(async move {
            let net = net_task;
            let result = import::resolve_import(&net, input).await;
            net.ui(move |app| {
                app.is_adding = false;
                app.apply_import_outcome(result);
            });
        });
    }

    fn apply_import_outcome(&mut self, outcome: Result<ImportOutcome, String>) {
        match outcome {
            Err(message) => self.show_toast(message, true),
            Ok(ImportOutcome::Extracted(result)) => self.apply_extract_result(result),
            Ok(ImportOutcome::Config(config)) => self.import_config(config),
            Ok(ImportOutcome::Directory {
                configs,
                audio,
                folder_name,
            }) => self.import_directory(configs, audio, folder_name),
        }
    }

    pub fn apply_extract_result(&mut self, result: crate::model::ExtractResult) {
        match result {
            crate::model::ExtractResult::Track(extracted) => {
                let (track, is_new) = self.add_extracted_track(&extracted);
                self.request_save();
                self.flush_save();
                self.show_toast(
                    if is_new {
                        format!("Добавлено: {}", track.display_title())
                    } else {
                        "Этот трек уже есть в библиотеке".to_string()
                    },
                    false,
                );
                self.present_playlist_picker(vec![track.id], String::new());
            }
            crate::model::ExtractResult::Playlist { name, tracks } => {
                if tracks.is_empty() {
                    self.show_toast("В плейлисте нет треков", true);
                    return;
                }
                let mut ids = Vec::new();
                let mut seen = HashSet::new();
                for item in &tracks {
                    let (track, _) = self.add_extracted_track(item);
                    if seen.insert(track.id) {
                        ids.push(track.id);
                    }
                }
                self.request_save();
                self.flush_save();
                self.show_toast(
                    format!(
                        "Треки из «{name}»: {} {}",
                        ids.len(),
                        tracks_word(ids.len() as i64)
                    ),
                    false,
                );
                if self.suppress_playlist_prompt {
                    self.create_playlist_and_add(&name, &ids);
                } else {
                    self.present_playlist_picker(ids, name);
                }
            }
        }
    }

    fn import_config(&mut self, config: ImportedConfig) {
        let auto = matches!(
            config.kind,
            Some(ConfigKind::Library) | Some(ConfigKind::Playlist)
        );
        let result = self.apply_configs(&[config.clone()]);
        self.request_save();
        self.flush_save();
        let skipped_text = if result.skipped > 0 {
            format!(", пропущено битых ссылок: {}", result.skipped)
        } else {
            String::new()
        };
        if auto {
            if !result.changed {
                if result.skipped > 0 {
                    self.show_toast(
                        format!(
                            "Новых треков нет, пропущено битых ссылок: {}",
                            result.skipped
                        ),
                        true,
                    );
                } else {
                    self.show_toast("Конфиг уже в библиотеке — дубликаты не добавлены", false);
                }
                return;
            }
            let playlist_text = if config.playlists.is_empty() {
                String::new()
            } else {
                format!(", плейлистов: {}", config.playlists.len())
            };
            self.show_toast(
                format!(
                    "Импортировано: {} {}{}{}",
                    result.resolved_ids.len(),
                    tracks_word(result.resolved_ids.len() as i64),
                    playlist_text,
                    skipped_text
                ),
                false,
            );
            return;
        }
        if result.resolved_ids.is_empty() {
            if result.skipped > 0 {
                self.show_toast("Файлы не найдены — импортировать нечего", true);
            } else {
                self.show_toast("В конфиге нет треков", true);
            }
            return;
        }
        self.show_toast(
            format!(
                "Импортировано: {} {}{}",
                result.resolved_ids.len(),
                tracks_word(result.resolved_ids.len() as i64),
                skipped_text
            ),
            false,
        );
        self.present_playlist_picker(result.resolved_ids, String::new());
    }

    fn import_directory(
        &mut self,
        configs: Vec<ImportedConfig>,
        audio: Vec<ExtractedTrack>,
        folder_name: String,
    ) {
        let mut result = self.apply_configs(&configs);
        let mut resolved_set: HashSet<Uuid> = result.resolved_ids.iter().copied().collect();
        let mut audio_ids = Vec::new();
        let mut seen_audio = HashSet::new();
        for item in &audio {
            let (track, is_new) = self.add_extracted_track(item);
            if is_new {
                result.new_tracks += 1;
                result.changed = true;
            }
            if seen_audio.insert(track.id) {
                audio_ids.push(track.id);
                if resolved_set.insert(track.id) {
                    result.resolved_ids.push(track.id);
                }
            }
        }
        self.request_save();
        self.flush_save();

        let had_auto = result.configs_with_auto_playlists > 0;
        let mut picker_tracks = Vec::new();
        let mut suggested = String::new();
        if !result.picker_ids.is_empty() {
            let mut seen: HashSet<Uuid> = result.picker_ids.iter().copied().collect();
            picker_tracks = result.picker_ids.clone();
            for id in &audio_ids {
                if seen.insert(*id) {
                    picker_tracks.push(*id);
                }
            }
        } else if !had_auto {
            picker_tracks = audio_ids;
            suggested = folder_name;
        }

        let skipped_text = if result.skipped > 0 {
            format!(", пропущено битых ссылок: {}", result.skipped)
        } else {
            String::new()
        };
        if !result.changed {
            if result.skipped > 0 {
                self.show_toast(
                    format!(
                        "Новых треков нет, пропущено битых ссылок: {}",
                        result.skipped
                    ),
                    true,
                );
            } else {
                self.show_toast("Папка уже в библиотеке — дубликаты не добавлены", false);
            }
        } else {
            let mut parts = vec![format!(
                "Импортировано: {} {}",
                result.resolved_ids.len(),
                tracks_word(result.resolved_ids.len() as i64)
            )];
            if result.playlists_touched > 0 {
                parts.push(format!("плейлистов: {}", result.playlists_touched));
            }
            parts.push(format!("конфигов: {}", configs.len()));
            self.show_toast(format!("{}{}", parts.join(", "), skipped_text), false);
        }
        if !picker_tracks.is_empty() {
            self.present_playlist_picker(picker_tracks, suggested);
        }
    }

    fn apply_configs(&mut self, configs: &[ImportedConfig]) -> import::ConfigBatchResult {
        let mut result = import::ConfigBatchResult::default();
        let mut seen_resolved = HashSet::new();
        let mut seen_picker = HashSet::new();

        for config in configs {
            let mut id_map: HashMap<Uuid, Uuid> = HashMap::new();
            let mut config_resolved = Vec::new();
            let mut seen_config = HashSet::new();
            for item in &config.tracks {
                if library::is_local_track(item) && !library::local_file_exists(item) {
                    result.skipped += 1;
                    continue;
                }
                let extracted = ExtractedTrack {
                    title: item.title.clone(),
                    artist: item.artist.clone(),
                    duration: item.duration,
                    source_url: item.source_url.clone(),
                    stream_url: item.stream_url.clone(),
                    thumbnail_url: item.thumbnail_url.clone(),
                    source: item.source.clone(),
                    is_direct: item.is_direct,
                    artwork_data: None,
                };
                let (track, is_new) = self.add_extracted_track(&extracted);
                if is_new {
                    result.new_tracks += 1;
                    result.changed = true;
                }
                id_map.insert(item.id, track.id);
                if seen_config.insert(track.id) {
                    config_resolved.push(track.id);
                }
                if seen_resolved.insert(track.id) {
                    result.resolved_ids.push(track.id);
                }
            }

            let auto = matches!(
                config.kind,
                Some(ConfigKind::Library) | Some(ConfigKind::Playlist)
            );
            if auto {
                result.configs_with_auto_playlists += 1;
                for imported in &config.playlists {
                    let trimmed = imported.name.trim();
                    let name = if trimmed.is_empty() {
                        "Импортированный плейлист".to_string()
                    } else {
                        trimmed.to_string()
                    };
                    let mut mapped = Vec::new();
                    let mut seen = HashSet::new();
                    for old in &imported.track_ids {
                        if let Some(new) = id_map.get(old) {
                            if seen.insert(*new) {
                                mapped.push(*new);
                            }
                        }
                    }
                    if let Some(index) = self.library.playlists.iter().position(|p| p.name == name)
                    {
                        let mut existing: HashSet<Uuid> = self.library.playlists[index]
                            .track_ids
                            .iter()
                            .copied()
                            .collect();
                        let mut merged = false;
                        for id in mapped {
                            if existing.insert(id) {
                                self.library.playlists[index].track_ids.push(id);
                                merged = true;
                            }
                        }
                        if merged {
                            result.playlists_touched += 1;
                            result.changed = true;
                        }
                    } else {
                        self.library.playlists.push(Playlist {
                            id: Uuid::new_v4(),
                            name,
                            track_ids: mapped,
                            created_at: crate::model::now(),
                        });
                        result.playlists_touched += 1;
                        result.changed = true;
                    }
                }
            } else {
                for id in config_resolved {
                    if seen_picker.insert(id) {
                        result.picker_ids.push(id);
                    }
                }
            }
        }
        result
    }

    // -----------------------------------------------------------------------
    // Export
    // -----------------------------------------------------------------------

    fn encode_export(
        &self,
        kind: ConfigKind,
        tracks: Vec<Track>,
        playlists: Vec<Playlist>,
    ) -> Option<Vec<u8>> {
        library::encode_config(kind, &tracks, &playlists).ok()
    }

    pub fn export_library_to_file(&mut self) {
        let data = self.encode_export(
            ConfigKind::Library,
            self.library.tracks.clone(),
            self.library.playlists.clone(),
        );
        if let Some(data) = data {
            self.present_export_save_panel(data, "SoundLink.link".to_string(), None);
        } else {
            self.show_toast("Не удалось подготовить конфиг", true);
        }
    }

    pub fn export_playlist_to_file(&mut self, playlist_id: Uuid) {
        let Some(playlist) = self
            .library
            .playlists
            .iter()
            .find(|p| p.id == playlist_id)
            .cloned()
        else {
            return;
        };
        let data = self.export_playlists_data(&[playlist.id]);
        match data {
            Some(data) => {
                let suggested = crate::util::export_file_name(&playlist.name);
                self.present_export_save_panel(data, suggested, None);
            }
            None => self.show_toast("Не удалось подготовить конфиг", true),
        }
    }

    pub fn export_selected_playlists_to_file(&mut self) {
        let selected = self.selected_playlists_in_order();
        if selected.is_empty() {
            self.show_toast("Не удалось подготовить конфиг", true);
            return;
        }
        let ids: Vec<Uuid> = selected.iter().map(|p| p.id).collect();
        let suggested = if selected.len() == 1 {
            crate::util::export_file_name(&selected[0].name)
        } else {
            "SoundLink — Выбранные плейлисты.link".to_string()
        };
        if let Some(data) = self.export_playlists_data(&ids) {
            self.present_export_save_panel(data, suggested, Some(()));
        } else {
            self.show_toast("Не удалось подготовить конфиг", true);
        }
    }

    pub(crate) fn export_playlists_data(&self, playlist_ids: &[Uuid]) -> Option<Vec<u8>> {
        let mut seen_playlists = HashSet::new();
        let mut playlists_out = Vec::new();
        let mut tracks_out = Vec::new();
        let mut seen_tracks = HashSet::new();
        for id in playlist_ids {
            if !seen_playlists.insert(*id) {
                continue;
            }
            let Some(playlist) = self.library.playlists.iter().find(|p| p.id == *id) else {
                continue;
            };
            let mut seen_ids = HashSet::new();
            let ids: Vec<Uuid> = playlist
                .track_ids
                .iter()
                .copied()
                .filter(|id| seen_ids.insert(*id))
                .collect();
            let playlist_tracks: Vec<Track> = ids
                .iter()
                .filter_map(|id| self.track(*id).cloned())
                .collect();
            for track in &playlist_tracks {
                if seen_tracks.insert(track.id) {
                    tracks_out.push(track.clone());
                }
            }
            playlists_out.push(Playlist {
                id: playlist.id,
                name: playlist.name.clone(),
                track_ids: playlist_tracks.iter().map(|t| t.id).collect(),
                created_at: playlist.created_at,
            });
        }
        if playlists_out.is_empty() {
            return None;
        }
        self.encode_export(ConfigKind::Playlist, tracks_out, playlists_out)
    }

    pub fn export_tracks_to_file(&mut self, track_ids: &[Uuid]) {
        if track_ids.is_empty() {
            return;
        }
        let requested: HashSet<Uuid> = track_ids.iter().copied().collect();
        let mut seen = HashSet::new();
        let tracks: Vec<Track> = track_ids
            .iter()
            .filter(|id| seen.insert(**id))
            .filter(|id| requested.contains(id))
            .filter_map(|id| self.track(*id).cloned())
            .collect();
        if let Some(data) = self.encode_export(ConfigKind::Tracks, tracks, Vec::new()) {
            self.present_export_save_panel(
                data,
                "SoundLink — Выбранные треки.link".to_string(),
                None,
            );
        }
    }

    fn present_export_save_panel(
        &mut self,
        data: Vec<u8>,
        suggested: String,
        clear_playlists: Option<()>,
    ) {
        // Keep the synchronous override for headless smoke tests.
        let override_path = std::env::var("LINKPLAY_SAVE_PANEL_PATH")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        if let Some(override_path) = override_path {
            let path = normalize_export_path(std::path::PathBuf::from(override_path));
            self.finish_export(path, data, clear_playlists);
            return;
        }
        // В11: async dialog — the blocking one froze the UI for the whole time
        // the panel was open.
        if self.export_dialog_open {
            return;
        }
        self.export_dialog_open = true;
        let net = self.net.clone();
        let net_task = net.clone();
        let initial_dir = dirs::download_dir().or_else(dirs::document_dir);
        net.spawn(async move {
            let net = net_task;
            let mut dialog = rfd::AsyncFileDialog::new()
                .set_title("Поделиться")
                .set_file_name(&suggested)
                .add_filter("SoundLink config", &["link", "lp", "json"])
                .add_filter("JSON", &["json"]);
            if let Some(dir) = initial_dir {
                dialog = dialog.set_directory(dir);
            }
            let chosen = dialog
                .save_file()
                .await
                .map(|handle| normalize_export_path(handle.path().to_path_buf()));
            net.ui(move |app| {
                app.export_dialog_open = false;
                if let Some(path) = chosen {
                    app.finish_export(path, data, clear_playlists);
                }
            });
        });
    }

    fn finish_export(
        &mut self,
        path: std::path::PathBuf,
        data: Vec<u8>,
        clear_playlists: Option<()>,
    ) {
        match std::fs::write(&path, data) {
            Ok(()) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.show_toast(format!("Сохранено: {name}"), false);
                if clear_playlists.is_some() {
                    self.clear_playlist_selection();
                }
            }
            Err(error) => self.show_toast(format!("Не удалось сохранить файл: {error}"), true),
        }
    }

    // -----------------------------------------------------------------------
    // Artwork
    // -----------------------------------------------------------------------

    pub fn artwork_texture(
        &mut self,
        _ctx: &egui::Context,
        track: &Track,
    ) -> Option<TextureHandle> {
        let key = artwork::cache_key(track);
        if let Some(texture) = self.artwork_textures.get(&key) {
            return Some(texture.clone());
        }
        // М13-остаток: failures used to be permanent for the session. A flaky
        // CDN or a cache file written by another path must get a retry after
        // 15 minutes.
        if let Some(failed_at) = self.artwork_failed.get(&key) {
            if failed_at.elapsed() < Duration::from_secs(900) {
                return None;
            }
            self.artwork_failed.remove(&key);
        }
        if self.artwork_pending.insert(key.clone()) {
            let net = self.net.clone();
            let track_clone = track.clone();
            let net_task = net.clone();
            net.spawn(async move {
                let net = net_task;
                let data = artwork::load_bytes(&track_clone).await;
                if let Some(bytes) = data {
                    if let Some(decoded) = artwork::decode_image(&bytes) {
                        let _ = net.events.send(Event::Artwork { key, data: decoded });
                        return;
                    }
                }
                net.ui(move |app| {
                    let key = artwork::cache_key(&track_clone);
                    app.artwork_pending.remove(&key);
                    app.artwork_failed.insert(key, Instant::now());
                });
            });
        }
        None
    }

    fn handle_artwork(&mut self, ctx: &egui::Context, key: String, data: artwork::ArtworkData) {
        self.artwork_pending.remove(&key);
        self.artwork_failed.remove(&key);
        let image = ColorImage::from_rgba_unmultiplied(
            [data.width as usize, data.height as usize],
            &data.rgba,
        );
        let texture = ctx.load_texture(format!("artwork-{key}"), image, TextureOptions::LINEAR);
        self.artwork_textures.insert(key, texture);
    }

    // -----------------------------------------------------------------------
    // Update loop
    // -----------------------------------------------------------------------

    pub fn update(&mut self, ctx: &egui::Context) {
        self.drain_events(ctx);
        self.tick(ctx);

        // Files dropped from Explorer anywhere in the window fill the link field.
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|file| file.path.as_ref().map(|p| p.to_string_lossy().to_string()))
                .collect()
        });
        if !dropped.is_empty() {
            self.accept_dropped_paths(dropped);
        }

        self.handle_keyboard(ctx);
        crate::ui::root::draw(self, ctx);
        self.finish_drag(ctx);

        // М10: 33 ms only while something actually animates or waits; a plain
        // idle window repaints at 4 Hz. Instant-deadline jobs (rooms/streams
        // ticks, saves) then land with up to a quarter-second of latency,
        // which their second-scale retries tolerate.
        let busy = self.playback.playing
            || self.playback.loading
            || self.toast.is_some()
            || self.ui.sheet != Sheet::None
            || self.ui.drag.is_some()
            || self.is_adding
            || !self.library_loaded
            || self.rooms.busy
            || self.rooms.connection == crate::rooms::Connection::Connecting
            || self.rooms.reconnect_at.is_some()
            || self.rooms.reconnect_deadline.is_some()
            || self.rooms.connect_watchdog.is_some()
            || self.streams.busy
            || self.streams.is_logging_in
            || self.streams.is_switching_source
            || self.streams.connection == StreamConnection::Connecting
            || self.streams.chat_reconnect_at.is_some()
            // §2.2: the cooldown countdown under the chat input repaints.
            || self.streams.chat_retry_at.is_some()
            || self.streams.ingest_reconnect_at.is_some();
        ctx.request_repaint_after(Duration::from_millis(if busy { 33 } else { 250 }));
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        loop {
            match self.events.try_recv() {
                Ok(Event::Ui(job)) => job(self),
                Ok(Event::Artwork { key, data }) => self.handle_artwork(ctx, key, data),
                Ok(Event::Capture(event)) => self.handle_capture_event(event),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
    }

    fn tick(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.last_frame = now;

        // М10: the IPC queue only needs to be polled a few times a second;
        // a per-frame read hit the disk every repaint.
        if now.duration_since(self.last_ipc_poll) >= Duration::from_millis(200) {
            self.last_ipc_poll = now;
            for link in crate::platform::poll_ipc() {
                if link == "__activate__" {
                    crate::platform::activate_window();
                } else {
                    self.submit_input(link);
                }
            }
        }

        if self.library_loaded {
            if let Some(deadline) = self.search_debounce_at {
                if now >= deadline {
                    self.search_debounce_at = None;
                    self.apply_search_now();
                }
            }
        }
        if let Some(deadline) = self.save_at {
            if now >= deadline {
                self.flush_save();
            }
        }
        if let Some(deadline) = self.volume_save_at {
            if now >= deadline {
                self.volume_save_at = None;
                self.persist_volume();
            }
        }
        if let Some(toast) = &self.toast {
            if now.duration_since(toast.created) >= toast.duration {
                self.toast = None;
            }
        }

        self.tick_player(now);
        self.tick_rooms(now);
        self.tick_streams(now);
        let mut dev = std::mem::replace(&mut self.dev, dev::DevState::new());
        dev.tick(self, now);
        self.dev = dev;

        if self.toast.is_some() {
            ctx.request_repaint();
        }
    }

    fn handle_keyboard(&mut self, ctx: &egui::Context) {
        let wants_keyboard = ctx.wants_keyboard_input();
        let (space, delete, escape, prev, next) = ctx.input(|i| {
            let modifiers = i.modifiers;
            (
                i.key_pressed(egui::Key::Space) && !modifiers.any(),
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::ArrowLeft) && (modifiers.command || modifiers.ctrl),
                i.key_pressed(egui::Key::ArrowRight) && (modifiers.command || modifiers.ctrl),
            )
        });
        if space && !wants_keyboard && self.ui.sheet == Sheet::None {
            self.toggle_play_pause();
        }
        if prev && !wants_keyboard && self.ui.sheet == Sheet::None {
            self.previous_track();
        }
        if next && !wants_keyboard && self.ui.sheet == Sheet::None {
            self.next_track();
        }
        if delete && !wants_keyboard && self.ui.sheet == Sheet::None && self.selected_room.is_none()
        {
            if !self.selected_tracks.is_empty() {
                self.delete_selected_tracks();
            }
        }
        if escape && self.ui.sheet == Sheet::None {
            if !self.selected_tracks.is_empty() || !self.selected_playlists.is_empty() {
                self.clear_selection();
                self.clear_playlist_selection();
            }
            self.rooms.clear_selection();
        }
    }

    pub fn delete_selected_tracks(&mut self) {
        let ids = self.selected_tracks.clone();
        if ids.is_empty() {
            return;
        }
        if let Some(playlist_id) = self.selected_playlist {
            self.remove_tracks_from_playlist(&ids, playlist_id);
            self.clear_selection();
        } else {
            if let Some(current) = self.playback.current.as_ref() {
                if ids.contains(&current.id) {
                    self.stop_playback();
                }
            }
            self.remove_tracks_from_library(&ids);
        }
    }

    pub fn accept_dropped_paths(&mut self, paths: Vec<String>) {
        let added = self.append_link_lines(paths);
        if added > 1 {
            self.show_toast(
                format!(
                    "В поле ссылки добавлено путей: {}. Нажмите + или Enter",
                    added
                ),
                false,
            );
        }
    }

    /// Appends link lines to the sticky link field without clobbering what the
    /// user already typed (В14). Empty or duplicate lines are skipped; returns
    /// how many lines were actually added.
    pub fn append_link_lines(&mut self, lines: Vec<String>) -> usize {
        let mut seen: HashSet<String> = crate::util::link_input_items(&self.link_input)
            .into_iter()
            .collect();
        let mut fresh: Vec<String> = Vec::new();
        for line in lines {
            let line = line.trim().to_string();
            if line.is_empty() || !seen.insert(line.clone()) {
                continue;
            }
            fresh.push(line);
        }
        if fresh.is_empty() {
            return 0;
        }
        if !self.link_input.trim().is_empty() {
            self.link_input.push('\n');
        }
        self.link_input.push_str(&fresh.join("\n"));
        self.ui.link_focus_request = self.ui.link_focus_request.wrapping_add(1);
        fresh.len()
    }

    /// Splits the sticky link field into inputs and starts processing.
    pub fn submit_link_field(&mut self) {
        let raw = std::mem::take(&mut self.link_input);
        for item in crate::util::link_input_items(&raw) {
            self.submit_input(item);
        }
    }

    pub fn submit_input(&mut self, item: String) {
        let item = item.trim().to_string();
        if item.is_empty() {
            return;
        }
        // Live-stream invites join STREAM'S; checked before rooms because both
        // /r/ and /s/ links end with a 12-char id.
        if let Some(link) = StreamLink::parse(&item) {
            if link.server_is_plain_http() && self.reject_plain_http(&link.server_url) {
                return;
            }
            self.join_stream_link(link, item);
            return;
        }
        if let Some(link) = RoomLink::parse(&item) {
            if !link.server_url.is_empty() {
                if link.server_is_plain_http() && self.reject_plain_http(&link.server_url) {
                    return;
                }
                self.join_room_link(link);
                return;
            }
        }
        self.import_link(item);
    }

    /// К5: plain-HTTP invites are only trusted for local endpoints. Remote
    /// servers must use https:// so tokens and audio never travel in clear
    /// text. Deep links (`soundlink://`) take this path too — they are routed
    /// here through IPC/startup. Returns true (after toasting) when the join
    /// must not proceed.
    fn reject_plain_http(&mut self, server_url: &str) -> bool {
        let host_is_local = url::Url::parse(server_url)
            .ok()
            .and_then(|parsed| {
                parsed
                    .host_str()
                    .map(|host| crate::util::ServerAddress::is_local_host(host))
            })
            .unwrap_or(false);
        if host_is_local {
            return false;
        }
        self.show_toast(
            "Подключение по http:// к внешнему серверу запрещено — используйте https://…",
            true,
        );
        true
    }

    fn finish_drag(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_released()) {
            if let Some(payload) = self.ui.drag.take() {
                let pointer = ctx.pointer_latest_pos();
                let target_playlist = pointer.and_then(|pos| {
                    self.ui
                        .playlist_row_rects
                        .iter()
                        .find(|(_, rect)| rect.contains(pos))
                        .map(|(id, _)| *id)
                });
                match payload {
                    DragPayload::Tracks(ids) => {
                        if let Some(playlist_id) = target_playlist {
                            self.add_tracks_to_playlist(&ids, playlist_id);
                        } else if let Some(playlist_id) = self.selected_playlist {
                            self.add_tracks_to_playlist(&ids, playlist_id);
                        } else {
                            self.present_playlist_picker(ids, String::new());
                        }
                    }
                    DragPayload::Playlist(id) => {
                        if let Some(target) = target_playlist {
                            self.move_playlist(id, target);
                        }
                    }
                }
            }
        }
    }

    pub fn apply_search_now(&mut self) {
        let query = self.search_text.trim().to_string();
        if query != self.applied_search {
            self.applied_search = query;
            self.clear_selection();
            self.ui.scroll_content_top = true;
        }
    }

    pub fn on_search_changed(&mut self) {
        self.clear_selection();
        if self.search_text.trim().is_empty() {
            self.apply_search_now();
        } else {
            self.search_debounce_at = Some(Instant::now() + Duration::from_millis(180));
        }
    }

    pub fn current_meta_text(&self, tracks: &[Track]) -> String {
        let total: f64 = tracks.iter().map(|t| t.duration.unwrap_or(0.0)).sum();
        if !self.applied_search.is_empty() {
            format!("Найдено: {}", TimeFormat::tracks_meta(tracks.len(), total))
        } else {
            TimeFormat::tracks_meta(tracks.len(), total)
        }
    }

    pub fn flush_on_exit(&mut self) {
        self.terminate_host_broadcast();
        self.flush_save_immediate();
        self.streams.persist();
        self.rooms.persist();
    }

    /// Best-effort DELETE of the broadcaster's stream room on quit, so listeners
    /// see it end immediately instead of waiting for the ingest timeout.
    ///
    /// P5: the blocking HTTP call used to run on the UI thread inside
    /// `on_exit`, freezing the window for up to the client timeout. Local
    /// state is torn down synchronously (capture stop, sink detach, saved-list
    /// removal — the save is flushed by `flush_on_exit` afterwards), and the
    /// DELETE itself runs on a detached thread with a hard 2 s budget. The UI
    /// exits without waiting; the request is best-effort by construction.
    fn terminate_host_broadcast(&mut self) {
        let Some(stream) = self.streams.control_stream().cloned() else {
            return;
        };
        let Some(token) = stream.host_token.clone().filter(|t| !t.is_empty()) else {
            return;
        };
        self.capture.stop();
        self.capture.set_monitoring(false);
        self.streams.set_broadcasting(false);
        self.streams.clear_ingest();
        let url = format!("{}/api/v1/streams/{}", stream.base(), stream.id);
        let detached = std::thread::Builder::new()
            .name("soundlink-exit-stop".into())
            .spawn(move || {
                // `reqwest::blocking` brings its own tiny runtime; the 2 s
                // request timeout is the overall budget. If the process dies
                // first, the server's ingest grace handles it.
                if let Ok(client) = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(2))
                    .build()
                {
                    let _ = client.delete(&url).bearer_auth(token).send();
                }
            });
        if detached.is_err() {
            log::warn!("could not spawn the detached stream-stop request");
        }
        self.streams.remove_saved(&stream.id);
    }

    fn flush_save_immediate(&mut self) {
        self.save_at = None;
        // В15: the debounced volume write must not be lost on exit.
        self.volume_save_at = None;
        self.persist_volume();
        if !self.pending_save {
            return;
        }
        self.pending_save = false;
        let _ = library::write(&self.library, &paths::library_url());
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.titlebar_styled {
            self.titlebar_styled = true;
            crate::platform::style_window(frame);
        }
        App::update(self, ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_on_exit();
    }
}

fn normalize_export_path(mut path: std::path::PathBuf) -> std::path::PathBuf {
    let expected = "link";
    if path.extension().is_none() {
        path.set_extension(expected);
        return path;
    }
    let original_extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_string())
        .unwrap_or_default();
    if !original_extension.eq_ignore_ascii_case(expected) {
        return path;
    }
    let mut stem = path.clone();
    stem.set_extension("");
    while stem
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(expected))
        .unwrap_or(false)
    {
        stem.set_extension("");
    }
    stem.set_extension(&original_extension);
    stem
}
