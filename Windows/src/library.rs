//! Disk-facing half of the local library: reading/repairing `library.json`,
//! canonical link identity and atomic writes, plus `.link` config transfer.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::model::{Library, Playlist, Track};
use crate::util::{canonical_link_key, local_path_from_text};

pub struct LoadedLibrary {
    pub library: Library,
    pub changed: bool,
    pub missing_local: usize,
    pub had_nested_playlists: bool,
    pub did_load: bool,
    /// The file exists but could not be read/decoded. The caller must
    /// [`quarantine`] it before anything is written: a plain empty-default
    /// would let the next save destroy possibly recoverable bytes.
    pub corrupted: bool,
}

impl LoadedLibrary {
    fn damaged() -> Self {
        Self {
            library: Library::default(),
            changed: false,
            missing_local: 0,
            had_nested_playlists: false,
            did_load: false,
            corrupted: true,
        }
    }
}

/// Reads and repairs `library.json`. A missing file is the normal first-run
/// case (`corrupted = false`); a file that exists but cannot be parsed is
/// reported via `corrupted` so the caller can keep the bytes around.
pub fn load(path: &Path) -> LoadedLibrary {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LoadedLibrary {
                library: Library::default(),
                changed: false,
                missing_local: 0,
                had_nested_playlists: false,
                did_load: false,
                corrupted: false,
            }
        }
        Err(error) => {
            log::error!("failed to read library.json: {error}");
            return LoadedLibrary::damaged();
        }
    };
    let had_nested_playlists = data.windows(10).any(|w| w == b"\"parentID\"");
    match serde_json::from_slice::<Library>(&data) {
        Ok(decoded) => {
            let result = sanitize(decoded);
            LoadedLibrary {
                library: result.library,
                changed: result.changed,
                missing_local: result.missing_local,
                had_nested_playlists,
                did_load: true,
                corrupted: false,
            }
        }
        Err(error) => {
            log::error!("failed to decode library.json: {error}");
            LoadedLibrary::damaged()
        }
    }
}

/// Moves a damaged file aside to `<name>.corrupt-<unix-time>` so the next save
/// starts from a clean file without overwriting the old bytes. Returns the new
/// path, or `None` when the rename failed.
pub fn quarantine(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let stamp = chrono::Utc::now().timestamp();
    let target = path.with_file_name(format!("{name}.corrupt-{stamp}"));
    match std::fs::rename(path, &target) {
        Ok(()) => Some(target),
        Err(error) => {
            log::error!("failed to quarantine {}: {error}", path.display());
            None
        }
    }
}

pub struct SanitizedLibrary {
    pub library: Library,
    pub changed: bool,
    pub missing_local: usize,
}

/// Repairs a loaded library: merges duplicates that point to the same link
/// (remapping playlist references) and drops dangling or repeated playlist
/// references. Local tracks whose file is currently missing are **kept** and
/// only counted in `missing_local` — the drive may simply be unmounted or the
/// network share offline. They are pruned for real when playback hits the
/// missing file (`App::remove_broken_local_track`).
pub fn sanitize(input: Library) -> SanitizedLibrary {
    let mut library = input;
    let mut changed = false;
    let mut missing_local = 0;

    let mut key_to_index: HashMap<String, usize> = HashMap::new();
    let mut remap: HashMap<Uuid, Uuid> = HashMap::new();
    let mut unique_tracks: Vec<Track> = Vec::with_capacity(library.tracks.len());
    let mut valid_ids: HashSet<Uuid> = HashSet::with_capacity(library.tracks.len());

    for mut track in std::mem::take(&mut library.tracks) {
        if is_local_track(&track) && !local_file_exists(&track) {
            // Count it, keep it: no `changed`, no removal.
            missing_local += 1;
        }
        if track.is_direct && track.stream_url.is_some() {
            track.stream_url = None;
            changed = true;
        }
        let key = canonical_link_key(&track.source_url);
        if let Some(&index) = key_to_index.get(&key) {
            changed = true;
            let kept = &mut unique_tracks[index];
            if (kept.title.trim().is_empty() || kept.title == "Без названия")
                && !track.title.trim().is_empty()
                && track.title != "Без названия"
            {
                kept.title = track.title.clone();
            }
            if kept.artist.trim().is_empty() {
                kept.artist = track.artist.clone();
            }
            if kept.duration.is_none() {
                kept.duration = track.duration;
            }
            if kept.thumbnail_url.is_none() {
                kept.thumbnail_url = track.thumbnail_url.clone();
            }
            if kept.stream_url.is_none() {
                kept.stream_url = track.stream_url.clone();
            }
            if kept.source.is_none() {
                kept.source = track.source.clone();
            }
            remap.insert(track.id, kept.id);
        } else {
            key_to_index.insert(key, unique_tracks.len());
            valid_ids.insert(track.id);
            unique_tracks.push(track);
        }
    }
    library.tracks = unique_tracks;

    for playlist in &mut library.playlists {
        let mut seen = HashSet::new();
        let mut ids = Vec::with_capacity(playlist.track_ids.len());
        for id in &playlist.track_ids {
            let mapped = remap.get(id).copied().unwrap_or(*id);
            if valid_ids.contains(&mapped) && seen.insert(mapped) {
                ids.push(mapped);
            }
        }
        if ids != playlist.track_ids {
            playlist.track_ids = ids;
            changed = true;
        }
    }

    SanitizedLibrary {
        library,
        changed,
        missing_local,
    }
}

pub fn write(library: &Library, path: &Path) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(library)?;
    write_atomic(path, &data)
}

pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from: Vec<u16> = temp
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let to: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let result = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    #[cfg(not(windows))]
    {
        match std::fs::rename(&temp, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = std::fs::remove_file(&temp);
                Err(error)
            }
        }
    }
}

/// Returns the local path for a track when its link points at the file system.
pub fn local_file_path(track: &Track) -> Option<PathBuf> {
    for raw in [Some(&track.source_url), track.stream_url.as_ref()]
        .into_iter()
        .flatten()
    {
        if let Some(path) = local_path_from_text(raw) {
            return Some(path);
        }
    }
    None
}

pub fn is_local_track(track: &Track) -> bool {
    if local_file_path(track).is_some() {
        return true;
    }
    track
        .source
        .as_deref()
        .map(|s| s.to_lowercase().contains("local"))
        .unwrap_or(false)
}

/// True when the track is local and its file is still present on disk.
pub fn local_file_exists(track: &Track) -> bool {
    match local_file_path(track) {
        Some(path) => path.is_file(),
        None => !track
            .source
            .as_deref()
            .map(|s| s.to_lowercase().contains("local"))
            .unwrap_or(false),
    }
}

// ---------------------------------------------------------------------------
// Config transfer (.link / legacy .lp / .json)
// ---------------------------------------------------------------------------

pub const MAX_CONFIG_SIZE: u64 = 64 * 1024 * 1024;

pub fn supported_config_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .as_deref(),
        Some("link") | Some("lp") | Some("json")
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigKind {
    Library,
    Playlist,
    Tracks,
}

impl ConfigKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ConfigKind::Library => "library",
            ConfigKind::Playlist => "playlist",
            ConfigKind::Tracks => "tracks",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "library" => Some(Self::Library),
            "playlist" => Some(Self::Playlist),
            "tracks" => Some(Self::Tracks),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImportedConfig {
    /// `library` / `playlist` are auto-added with their playlists; `None` / `tracks`
    /// is a plain track list that goes through the playlist picker.
    pub kind: Option<ConfigKind>,
    pub tracks: Vec<Track>,
    pub playlists: Vec<Playlist>,
}

#[derive(Serialize)]
struct EncodedEnvelope<'a> {
    format: &'static str,
    version: i32,
    #[serde(rename = "exportKind")]
    export_kind: &'static str,
    tracks: &'a [Track],
    playlists: &'a [Playlist],
}

#[derive(Deserialize)]
struct RawEnvelope {
    /// Envelope schema fields: accepted and documented, intentionally not
    /// validated (old exports with other format/version values still parse).
    #[allow(dead_code)]
    #[serde(default)]
    format: Option<String>,
    #[allow(dead_code)]
    #[serde(default)]
    version: Option<i32>,
    #[serde(rename = "exportKind", default)]
    export_kind: Option<String>,
    tracks: Vec<Track>,
    #[serde(default)]
    playlists: Option<Vec<Playlist>>,
}

pub fn encode_config(
    kind: ConfigKind,
    tracks: &[Track],
    playlists: &[Playlist],
) -> anyhow::Result<Vec<u8>> {
    let envelope = EncodedEnvelope {
        format: "soundlink",
        version: 1,
        export_kind: kind.as_str(),
        tracks,
        playlists,
    };
    Ok(serde_json::to_vec_pretty(&envelope)?)
}

pub fn decode_config(data: &[u8]) -> Result<ImportedConfig, ConfigError> {
    if let Ok(raw) = serde_json::from_slice::<RawEnvelope>(data) {
        let playlists = raw.playlists.unwrap_or_default();
        let kind = raw
            .export_kind
            .as_deref()
            .and_then(ConfigKind::parse)
            .or(Some(ConfigKind::Library));
        return Ok(ImportedConfig {
            kind,
            tracks: raw.tracks,
            playlists,
        });
    }
    if let Ok(tracks) = serde_json::from_slice::<Vec<Track>>(data) {
        return Ok(ImportedConfig {
            kind: None,
            tracks,
            playlists: Vec::new(),
        });
    }
    Err(ConfigError::InvalidFormat)
}

#[derive(Debug)]
pub enum ConfigError {
    FileNotFound,
    TransferFailed(String),
    TooLarge,
    InvalidFormat,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::FileNotFound => write!(f, "Файл конфига не найден"),
            ConfigError::TransferFailed(message) => {
                write!(f, "Не удалось загрузить конфиг: {message}")
            }
            ConfigError::TooLarge => write!(f, "Файл конфига слишком большой"),
            ConfigError::InvalidFormat => write!(f, "Неподдерживаемый формат"),
        }
    }
}

impl std::error::Error for ConfigError {}

pub fn read_local_config(path: &Path) -> Result<Vec<u8>, ConfigError> {
    if !path.is_file() {
        return Err(ConfigError::FileNotFound);
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > MAX_CONFIG_SIZE {
        return Err(ConfigError::TooLarge);
    }
    std::fs::read(path).map_err(|e| ConfigError::TransferFailed(e.to_string()))
}

/// Every `.link` / legacy `.lp` / `.json` file inside the directory (recursively,
/// hidden files skipped), sorted by path.
pub fn config_files_in(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(directory)
        .into_iter()
        .filter_entry(|e| !is_hidden(e.path()))
        .flatten()
    {
        if entry.file_type().is_file() && supported_config_extension(entry.path()) {
            files.push(entry.path().to_path_buf());
        }
    }
    files.sort_by(|a, b| {
        a.to_string_lossy()
            .to_lowercase()
            .cmp(&b.to_string_lossy().to_lowercase())
    });
    files
}

/// Decodes all valid configs in the directory; invalid files are ignored so a
/// mixed folder of audio and other files still imports cleanly.
pub fn load_local_configs(directory: &Path) -> Vec<ImportedConfig> {
    config_files_in(directory)
        .into_iter()
        .filter_map(|path| read_local_config(&path).ok())
        .filter_map(|data| decode_config(&data).ok())
        .collect()
}

pub fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.starts_with('.') || name.eq_ignore_ascii_case("System Volume Information"))
        .unwrap_or(false)
}

pub fn mime_for_audio(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        Some("m4a") | Some("m4b") | Some("mp4") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("ogg") | Some("oga") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("aiff") | Some("aif") | Some("aifc") => "audio/aiff",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::now;

    fn track(title: &str, url: &str) -> Track {
        Track {
            title: title.into(),
            source_url: url.into(),
            ..Track::new(title, url)
        }
    }

    #[test]
    fn sanitize_merges_duplicate_links() {
        let mut first = track("Song", "https://youtu.be/abc");
        first.title = "Без названия".into();
        first.artist = String::new();
        first.duration = None;
        let second = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            duration: Some(180.0),
            source_url: "https://www.youtube.com/watch?v=abc&si=x".into(),
            ..Track::new("Song", "https://www.youtube.com/watch?v=abc&si=x")
        };
        let playlist = Playlist {
            id: Uuid::new_v4(),
            name: "p".into(),
            track_ids: vec![first.id, second.id, second.id, Uuid::new_v4()],
            created_at: now(),
        };
        let library = Library {
            version: 1,
            tracks: vec![first.clone(), second.clone()],
            playlists: vec![playlist],
        };
        let result = sanitize(library);
        assert_eq!(result.library.tracks.len(), 1);
        assert_eq!(result.library.tracks[0].title, "Song");
        assert_eq!(result.library.tracks[0].artist, "Artist");
        assert_eq!(result.library.playlists[0].track_ids.len(), 1);
        assert!(result.changed);
    }

    #[test]
    fn direct_stream_url_is_cleared() {
        let mut t = track("A", "https://cdn.example/a.mp3");
        t.is_direct = true;
        t.stream_url = Some("https://cdn.example/a.mp3".into());
        let result = sanitize(Library {
            version: 1,
            tracks: vec![t],
            playlists: vec![],
        });
        assert!(result.library.tracks[0].stream_url.is_none());
        assert!(result.changed);
    }

    #[test]
    fn config_roundtrip_and_kinds() {
        let t = track("Song", "https://example.com/song");
        let p = Playlist {
            id: Uuid::new_v4(),
            name: "Mix".into(),
            track_ids: vec![t.id],
            created_at: now(),
        };
        let data = encode_config(ConfigKind::Playlist, &[t.clone()], &[p.clone()]).unwrap();
        let decoded = decode_config(&data).unwrap();
        assert_eq!(decoded.kind, Some(ConfigKind::Playlist));
        assert_eq!(decoded.tracks.len(), 1);
        assert_eq!(decoded.playlists.len(), 1);
        let text = String::from_utf8(data).unwrap();
        assert!(text.contains("\"exportKind\": \"playlist\""));
        assert!(text.contains("\"sourceURL\""));
    }

    #[test]
    fn bare_array_is_track_list() {
        let t = track("Song", "https://example.com/song");
        let data = serde_json::to_vec(&vec![t]).unwrap();
        let decoded = decode_config(&data).unwrap();
        assert_eq!(decoded.kind, None);
        assert_eq!(decoded.tracks.len(), 1);
    }

    #[test]
    fn raw_library_without_export_kind_imports_as_library() {
        let data = br#"{"version":1,"tracks":[],"playlists":[]}"#;
        let decoded = decode_config(data).unwrap();
        assert_eq!(decoded.kind, Some(ConfigKind::Library));
    }

    #[test]
    fn invalid_json_is_rejected() {
        assert!(matches!(
            decode_config(b"{ not json"),
            Err(ConfigError::InvalidFormat)
        ));
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use crate::model::{now, Library, Playlist, Track};

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("soundlink-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_and_load_roundtrip() {
        let dir = temp_dir();
        let path = dir.join("library.json");
        let track = Track {
            title: "Песня".into(),
            artist: "Артист".into(),
            duration: Some(123.0),
            ..Track::new("Песня", "https://example.com/a.mp3")
        };
        let playlist = Playlist {
            name: "Микс".into(),
            track_ids: vec![track.id],
            created_at: now(),
            ..Playlist::new("Микс")
        };
        let library = Library {
            version: 1,
            tracks: vec![track.clone()],
            playlists: vec![playlist.clone()],
        };
        write(&library, &path).unwrap();
        let loaded = load(&path);
        assert!(loaded.did_load);
        assert_eq!(loaded.library.tracks.len(), 1);
        assert_eq!(loaded.library.tracks[0].title, "Песня");
        assert_eq!(loaded.library.playlists[0].name, "Микс");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"sourceURL\""));
        assert!(text.contains("2026-") || text.contains("2027-") || text.contains("T"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_missing_local() {
        let dir = temp_dir();
        let path = dir.join("library.json");
        let missing = Track::new("Нет файла", format!("file://{}/missing.mp3", dir.display()));
        let library = Library {
            version: 1,
            tracks: vec![missing],
            playlists: vec![],
        };
        write(&library, &path).unwrap();
        let loaded = load(&path);
        assert!(loaded.did_load);
        assert!(!loaded.corrupted);
        assert_eq!(loaded.missing_local, 1);
        // A detached drive must not erase entries on load: the track stays and
        // `changed` is not set, so no rewrite is scheduled.
        assert_eq!(loaded.library.tracks.len(), 1);
        assert!(!loaded.changed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_file_is_not_corrupted() {
        let dir = temp_dir();
        let path = dir.join("no-such-library.json");
        let loaded = load(&path);
        assert!(!loaded.did_load);
        assert!(!loaded.corrupted);
        assert!(loaded.library.tracks.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupted_file_is_flagged_then_quarantined() {
        let dir = temp_dir();
        let path = dir.join("library.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let loaded = load(&path);
        assert!(loaded.corrupted);
        assert!(!loaded.did_load);
        assert!(loaded.library.tracks.is_empty());
        // The bytes stay untouched until quarantine runs.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        let moved = quarantine(&path).expect("quarantine renames the file");
        assert!(!path.exists());
        assert!(moved.exists());
        let name = moved.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("library.json.corrupt-"), "got {name}");
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "{ not json");
        // With the copy out of the way a fresh save works (load of a missing
        // file is the ordinary empty-default path).
        assert!(!load(&path).corrupted);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn config_scan_ignores_invalid_files() {
        let dir = temp_dir();
        let track = Track::new("A", "https://example.com/a.mp3");
        let data = encode_config(ConfigKind::Tracks, &[track], &[]).unwrap();
        std::fs::write(dir.join("a.link"), data).unwrap();
        std::fs::write(dir.join("b.json"), b"{ broken").unwrap();
        std::fs::write(dir.join("c.txt"), b"not a config").unwrap();
        let configs = load_local_configs(&dir);
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].tracks.len(), 1);
        let cleanup = dir.clone();
        let _ = std::fs::remove_dir_all(cleanup);
    }
}
