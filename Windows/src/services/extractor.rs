//! Link parsing and metadata extraction: VK Music, direct audio URLs, local
//! files/folders and anything yt-dlp understands.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::Accessor;
use serde_json::Value;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use url::Url;

use super::http_reader::HttpRangeReader;
use super::{binary, process, vk, AppError, AppResult};
use crate::model::{ExtractResult, ExtractedTrack};
use crate::util::local_path_from_text;

/// Known audio extensions (M16): everything that is recognisably audio,
/// including containers the built-in Symphonia decoder cannot open. Kept for
/// callers that only need to classify "this path looks like an audio file"
/// (e.g. `app::import` skipping the config-sniffing step). For anything that
/// reaches the player use [`PLAYABLE_EXTENSIONS`] instead.
pub const DIRECT_EXTENSIONS: [&str; 14] = [
    "mp3", "m4a", "m4b", "aac", "flac", "wav", "aiff", "aif", "aifc", "mp4", "caf", "opus", "ogg",
    "oga",
];

/// Extensions the native decoder (Symphonia, features "all") can actually
/// play. This is [`DIRECT_EXTENSIONS`] minus `opus`/`oga`: Symphonia has no
/// Opus codec, so a "direct" Opus track would import fine and then fail
/// guaranteed at playback. `ogg` stays because it is almost always Vorbis,
/// which Symphonia decodes. Opus links are routed through yt-dlp instead,
/// which can rewrap them; local Opus files surface a clear error.
pub const PLAYABLE_EXTENSIONS: [&str; 12] = [
    "mp3", "m4a", "m4b", "aac", "flac", "wav", "aiff", "aif", "aifc", "mp4", "caf", "ogg",
];

fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default()
}

fn is_known_audio_extension(ext: &str) -> bool {
    DIRECT_EXTENSIONS.contains(&ext)
}

fn is_playable_extension(ext: &str) -> bool {
    PLAYABLE_EXTENSIONS.contains(&ext)
}

#[derive(Clone, Debug)]
pub enum Target {
    Local(PathBuf),
    Url(Url),
}

pub fn extract_url(input: &str) -> Option<Target> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(path) = local_path_from_text(text) {
        return Some(Target::Local(path));
    }
    if let Some(url) = detect_url(text) {
        return Some(Target::Url(url));
    }
    if !text.contains(char::is_whitespace) && text.contains('.') {
        return Url::parse(&format!("https://{text}")).ok().map(Target::Url);
    }
    None
}

fn detect_url(text: &str) -> Option<Url> {
    if let Ok(url) = Url::parse(text) {
        if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() {
            return Some(url);
        }
    }
    let re = regex::Regex::new(r#"https?://[^\s<>"'«»]+"#).ok()?;
    let found = re.find(text)?;
    let candidate = found
        .as_str()
        .trim_end_matches(|c: char| ").,;:!?»\"".contains(c));
    Url::parse(candidate).ok()
}

pub fn is_direct_audio_url(url: &Url) -> bool {
    path_extension(url.path())
        .map(|ext| is_playable_extension(&ext))
        .unwrap_or(false)
}

fn path_extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let ext = name.rsplit_once('.')?.1;
    if ext.is_empty() {
        None
    } else {
        Some(ext.to_lowercase())
    }
}

pub fn audio_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(directory)
        .into_iter()
        .filter_entry(|e| !crate::library::is_hidden(e.path()))
        .flatten()
    {
        if entry.file_type().is_file()
            // Opus files (.opus/.oga) are skipped silently: the native decoder
            // cannot play them and folder import must not fail because of one.
            && entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| is_playable_extension(&e.to_lowercase()))
                .unwrap_or(false)
        {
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

pub fn title_from_path(path: &Path) -> String {
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let decoded = percent_encoding::percent_decode_str(&name)
        .decode_utf8_lossy()
        .replace('_', " ");
    let cleaned = decoded.trim();
    if cleaned.is_empty() {
        "Аудио".to_string()
    } else {
        cleaned.to_string()
    }
}

pub fn title_from_url(url: &Url) -> String {
    let name = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("");
    let name = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    let decoded = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
    let cleaned = decoded.replace('_', " ");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "Аудио".to_string()
    } else {
        cleaned.to_string()
    }
}

pub async fn fetch(target: &Target) -> AppResult<ExtractResult> {
    match target {
        Target::Local(path) => fetch_local(path).await,
        Target::Url(url) => {
            if vk::parse(url).is_some() {
                return vk::client().fetch(url).await;
            }
            if is_direct_audio_url(url) {
                let probe = probe_remote(url.to_string(), Vec::new()).await;
                return Ok(ExtractResult::Track(make_direct_track(
                    &url.to_string(),
                    &title_from_url(url),
                    &probe,
                    "Direct",
                )));
            }
            match fetch_with_ytdlp(url).await {
                Ok(result) => {
                    if let ExtractResult::Track(extracted) = &result {
                        let source = extracted.source.clone().unwrap_or_default().to_lowercase();
                        if !extracted.is_direct && source.contains("generic") {
                            // yt-dlp's generic extractor accepts extensionless
                            // direct links but gives no duration; probe natively.
                            let probe = probe_remote(url.to_string(), Vec::new()).await;
                            if probe.duration.is_some() || probe.playable || probe.title.is_some() {
                                let mut direct = make_direct_track(
                                    &url.to_string(),
                                    &title_from_url(url),
                                    &probe,
                                    "Direct",
                                );
                                if direct.title == title_from_url(url)
                                    && extracted.title != "Без названия"
                                {
                                    direct.title = extracted.title.clone();
                                }
                                if direct.artist.is_empty() {
                                    direct.artist = extracted.artist.clone();
                                }
                                if direct.duration.is_none() {
                                    direct.duration = extracted.duration;
                                }
                                if direct.thumbnail_url.is_none() {
                                    direct.thumbnail_url = extracted.thumbnail_url.clone();
                                }
                                return Ok(ExtractResult::Track(direct));
                            }
                        }
                    }
                    Ok(result)
                }
                Err(error) => {
                    let probe = probe_remote(url.to_string(), Vec::new()).await;
                    if probe.duration.is_some() || probe.playable {
                        Ok(ExtractResult::Track(make_direct_track(
                            &url.to_string(),
                            &title_from_url(url),
                            &probe,
                            "Direct",
                        )))
                    } else {
                        Err(error)
                    }
                }
            }
        }
    }
}

async fn fetch_local(path: &Path) -> AppResult<ExtractResult> {
    if !path.exists() {
        return Err(AppError::new("Файл или папка не найдены"));
    }
    if path.is_dir() {
        let files = audio_files(path);
        if files.is_empty() {
            return Err(AppError::new("В папке нет аудиофайлов"));
        }
        let tracks = probe_files(files, "Local").await;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Локальная папка".to_string());
        return Ok(ExtractResult::Playlist { name, tracks });
    }
    let extension = extension_of(path);
    if !is_known_audio_extension(&extension) {
        return Err(AppError::new("Поддерживаются только аудиофайлы"));
    }
    if !is_playable_extension(&extension) {
        // Known audio, but the built-in Symphonia decoder has no Opus codec.
        return Err(AppError::new(
            "Opus не поддерживается встроенным декодером — сконтируйте файл в MP3/FLAC \
             (или добавьте ссылку, которую разберёт yt-dlp)",
        ));
    }
    let title = title_from_path(path);
    let probe = tokio::task::spawn_blocking({
        let path = path.to_path_buf();
        move || probe_local_file(&path)
    })
    .await
    .unwrap_or_default();
    Ok(ExtractResult::Track(make_direct_track(
        &crate::util::path_to_file_url(path),
        &title,
        &probe,
        "Local",
    )))
}

async fn probe_files(files: Vec<PathBuf>, source: &str) -> Vec<ExtractedTrack> {
    let source = source.to_string();
    let tasks = futures_util::stream::iter(files.into_iter().enumerate().map(|(index, path)| {
        let source = source.clone();
        async move {
            let path_clone = path.clone();
            let probe = tokio::task::spawn_blocking(move || probe_local_file(&path_clone))
                .await
                .unwrap_or_default();
            let title = title_from_path(&path);
            (
                index,
                make_direct_track(
                    &crate::util::path_to_file_url(&path),
                    &title,
                    &probe,
                    &source,
                ),
            )
        }
    }))
    .buffer_unordered(4);
    let mut results: Vec<(usize, ExtractedTrack)> = tasks.collect().await;
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, track)| track).collect()
}

fn make_direct_track(
    url: &str,
    fallback_title: &str,
    probe: &Probe,
    source: &str,
) -> ExtractedTrack {
    let probed_title = probe.title.clone().unwrap_or_default();
    let title = if probed_title.trim().is_empty() {
        fallback_title.to_string()
    } else {
        probed_title.trim().to_string()
    };
    ExtractedTrack {
        title,
        artist: probe.artist.clone().unwrap_or_default().trim().to_string(),
        duration: probe.duration,
        source_url: url.to_string(),
        stream_url: None,
        thumbnail_url: None,
        source: Some(source.to_string()),
        is_direct: true,
        artwork_data: probe.artwork.clone(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration: Option<f64>,
    pub artwork: Option<Vec<u8>>,
    pub playable: bool,
}

fn probe_local_file(path: &Path) -> Probe {
    let mut probe = Probe::default();
    if let Ok(tagged) = lofty::read_from_path(path) {
        probe.playable = true;
        let duration = tagged.properties().duration().as_secs_f64();
        if duration.is_finite() && duration > 0.0 {
            probe.duration = Some(duration);
        }
        let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
        if let Some(tag) = tag {
            if let Some(title) = tag
                .title()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
            {
                probe.title = Some(title);
            }
            if let Some(artist) = tag
                .artist()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
            {
                probe.artist = Some(artist);
            }
            if let Some(picture) = tag.pictures().first() {
                let data = picture.data().to_vec();
                if !data.is_empty() {
                    probe.artwork = Some(data);
                }
            }
        }
    }
    if probe.duration.is_none() {
        if let Ok(file) = std::fs::File::open(path) {
            let info = probe_source(Box::new(file), path.extension().and_then(|e| e.to_str()));
            if probe.duration.is_none() {
                probe.duration = info.duration;
            }
            if probe.title.is_none() {
                probe.title = info.title;
            }
            if probe.artist.is_none() {
                probe.artist = info.artist;
            }
            probe.playable = probe.playable || info.playable;
        }
    }
    probe
}

struct ProbeInfo {
    title: Option<String>,
    artist: Option<String>,
    duration: Option<f64>,
    playable: bool,
}

fn probe_source(source: Box<dyn MediaSource>, extension: Option<&str>) -> ProbeInfo {
    let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(extension) = extension {
        hint.with_extension(extension);
    }
    let probed = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions {
            enable_gapless: true,
            ..Default::default()
        },
        &MetadataOptions::default(),
    );
    let Ok(probed) = probed else {
        return ProbeInfo {
            title: None,
            artist: None,
            duration: None,
            playable: false,
        };
    };
    let mut format = probed.format;
    let Some(track) = format.default_track() else {
        return ProbeInfo {
            title: None,
            artist: None,
            duration: None,
            playable: false,
        };
    };
    let params = &track.codec_params;
    let mut duration = None;
    if let (Some(n_frames), Some(sample_rate)) = (params.n_frames, params.sample_rate) {
        if sample_rate > 0 {
            duration = Some(n_frames as f64 / sample_rate as f64);
        }
    }
    if duration.is_none() {
        if let (Some(time_base), Some(n_frames)) = (params.time_base, params.n_frames) {
            let time = time_base.calc_time(n_frames);
            duration = Some(time.seconds as f64 + time.frac);
        }
    }
    // A decode of the first packet proves the stream opens in the native decoder.
    let mut playable = true;
    if let Ok(mut decoder) = symphonia::default::get_codecs().make(
        &params.clone(),
        &DecoderOptions {
            verify: false,
            ..Default::default()
        },
    ) {
        if let Ok(packet) = format.next_packet() {
            if decoder.decode(&packet).is_err() {
                playable = false;
            }
        }
    } else {
        playable = false;
    }
    ProbeInfo {
        title: None,
        artist: None,
        duration,
        playable,
    }
}

/// Probes a remote direct link for duration and tags using a ranged reader.
async fn probe_remote(url: String, headers: Vec<(String, String)>) -> Probe {
    tokio::task::spawn_blocking(move || {
        let mut probe = Probe::default();
        if let Ok(reader) = HttpRangeReader::open(&url, headers.clone()) {
            let mut reader = reader;
            if let Some(tagged) = lofty::probe::Probe::new(&mut reader)
                .guess_file_type()
                .ok()
                .and_then(|probe| probe.read().ok())
            {
                probe.playable = true;
                let duration = tagged.properties().duration().as_secs_f64();
                if duration.is_finite() && duration > 0.0 {
                    probe.duration = Some(duration);
                }
                let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
                if let Some(tag) = tag {
                    probe.title = tag
                        .title()
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty());
                    probe.artist = tag
                        .artist()
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty());
                }
            }
            if probe.duration.is_none() {
                if let Ok(reader) = HttpRangeReader::open(&url, headers.clone()) {
                    let info = probe_source(Box::new(reader), None);
                    probe.duration = info.duration;
                    probe.playable = probe.playable || info.playable;
                }
            }
            if probe.title.is_none() {
                // Some servers need the first bytes re-read for ID3 detection.
                if let Ok(mut reader) = HttpRangeReader::open(&url, headers.clone()) {
                    let mut head = vec![0u8; 512 * 1024];
                    let read = std::io::Read::read(&mut reader, &mut head).unwrap_or(0);
                    head.truncate(read);
                    if let Some(tagged) = lofty::probe::Probe::new(Cursor::new(head))
                        .guess_file_type()
                        .ok()
                        .and_then(|probe| probe.read().ok())
                    {
                        probe.playable = true;
                        let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
                        if let Some(tag) = tag {
                            probe.title = probe.title.or_else(|| {
                                tag.title()
                                    .map(|t| t.trim().to_string())
                                    .filter(|t| !t.is_empty())
                            });
                            probe.artist = probe.artist.or_else(|| {
                                tag.artist()
                                    .map(|a| a.trim().to_string())
                                    .filter(|a| !a.is_empty())
                            });
                        }
                    }
                }
            }
        }
        probe
    })
    .await
    .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// yt-dlp metadata
// ---------------------------------------------------------------------------

async fn fetch_with_ytdlp(url: &Url) -> AppResult<ExtractResult> {
    let ytdlp = binary::yt_dlp()?;
    let arguments = vec![
        "-J".to_string(),
        "--flat-playlist".to_string(),
        "--no-playlist".to_string(),
        "--no-warnings".to_string(),
        "--no-progress".to_string(),
        url.to_string(),
    ];
    let result = process::run(&ytdlp, &arguments, Duration::from_secs(120)).await?;
    if result.exit_code != 0 {
        return Err(AppError::new(error_message(&result)));
    }
    let json: Value = serde_json::from_slice(&result.stdout)
        .map_err(|_| AppError::new("Некорректный ответ yt-dlp"))?;
    let kind = json
        .get("_type")
        .and_then(|v| v.as_str())
        .unwrap_or("video");
    if kind == "playlist" || kind == "multi_video" {
        let entries = json
            .get("entries")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut tracks: Vec<ExtractedTrack> = Vec::new();
        let mut incomplete: Vec<usize> = Vec::new();
        for entry in entries {
            if entry.is_null() {
                continue;
            }
            if let Some(track) = parse_entry(&entry) {
                if track.title == "Без названия" || track.duration.is_none() {
                    incomplete.push(tracks.len());
                }
                tracks.push(track);
            }
        }
        if tracks.is_empty() {
            return Err(AppError::new("В ссылке нет треков"));
        }
        if !incomplete.is_empty() {
            enrich_incomplete_tracks(&mut tracks, &incomplete, &ytdlp).await;
        }
        let raw_name = json
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Плейлист")
            .trim()
            .to_string();
        return Ok(ExtractResult::Playlist {
            name: if raw_name.is_empty() {
                "Плейлист".into()
            } else {
                raw_name
            },
            tracks,
        });
    }
    let track =
        parse_entry(&json).ok_or_else(|| AppError::new("Не удалось получить метаданные трека"))?;
    Ok(ExtractResult::Track(track))
}

async fn enrich_incomplete_tracks(tracks: &mut [ExtractedTrack], indices: &[usize], ytdlp: &Path) {
    let deadline = Instant::now() + Duration::from_secs(75);
    let sources: Vec<(usize, String)> = indices
        .iter()
        .map(|&idx| (idx, tracks[idx].source_url.clone()))
        .collect();
    let ytdlp = ytdlp.to_path_buf();
    let results = futures_util::stream::iter(sources.into_iter().map(|(idx, source)| {
        let ytdlp = ytdlp.clone();
        async move {
            if Instant::now() >= deadline {
                return (idx, None);
            }
            let arguments = vec![
                "-J".to_string(),
                "--no-playlist".to_string(),
                "--no-warnings".to_string(),
                "--no-progress".to_string(),
                source,
            ];
            let Ok(result) = process::run(&ytdlp, &arguments, Duration::from_secs(20)).await else {
                return (idx, None);
            };
            if result.exit_code != 0 {
                return (idx, None);
            }
            let Ok(json) = serde_json::from_slice::<Value>(&result.stdout) else {
                return (idx, None);
            };
            (idx, parse_entry(&json))
        }
    }))
    .buffer_unordered(6)
    .collect::<Vec<_>>()
    .await;

    for (idx, meta) in results {
        let Some(meta) = meta else {
            continue;
        };
        let mut merged = meta;
        if merged.title == "Без названия" {
            merged.title = tracks[idx].title.clone();
        }
        if merged.artist.trim().is_empty() {
            merged.artist = tracks[idx].artist.clone();
        }
        if merged.duration.is_none() {
            merged.duration = tracks[idx].duration;
        }
        if merged.thumbnail_url.is_none() {
            merged.thumbnail_url = tracks[idx].thumbnail_url.clone();
        }
        tracks[idx] = merged;
    }
    for idx in indices {
        if tracks
            .get(*idx)
            .map(|t| t.title == "Без названия")
            .unwrap_or(false)
        {
            if let Ok(url) = Url::parse(&tracks[*idx].source_url) {
                tracks[*idx].title = title_from_url(&url);
            }
        }
    }
}

fn parse_entry(entry: &Value) -> Option<ExtractedTrack> {
    let mut page = entry
        .get("webpage_url")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string());
    if page.is_none() {
        if let Some(url) = entry.get("url").and_then(|v| v.as_str()) {
            if url.to_lowercase().starts_with("http") {
                page = Some(url.trim().to_string());
            }
        }
    }
    if page.is_none() {
        let key = entry
            .get("ie_key")
            .or_else(|| entry.get("extractor_key"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if key == "Youtube" {
            if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                page = Some(format!("https://www.youtube.com/watch?v={id}"));
            }
        }
    }
    let mut source_url = page?;
    if !source_url.to_lowercase().starts_with("http") {
        return None;
    }
    if let Ok(url) = Url::parse(&source_url) {
        if url
            .host_str()
            .map(|h| h.to_lowercase().contains("youtube.com"))
            .unwrap_or(false)
            && url.path() == "/watch"
        {
            if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
                source_url = format!("https://www.youtube.com/watch?v={v}");
            }
        }
    }
    let mut title = entry
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        title = "Без названия".into();
    }
    let mut artist = artist_string(entry);
    if artist.is_empty() {
        if let Some(uploader) = entry
            .get("uploader")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
        {
            artist = uploader.to_string();
        }
    }
    if let Some(stripped) = artist.strip_suffix(" - Topic") {
        artist = stripped.trim().to_string();
    }
    let duration = number(entry.get("duration")).filter(|d| *d > 0.0);
    let thumbnail = thumbnail_url(entry);
    let source = entry
        .get("extractor_key")
        .or_else(|| entry.get("ie_key"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            Url::parse(&source_url)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.to_string()))
        });
    Some(ExtractedTrack {
        title,
        artist,
        duration,
        source_url,
        stream_url: None,
        thumbnail_url: thumbnail,
        source,
        is_direct: false,
        artwork_data: None,
    })
}

fn artist_string(entry: &Value) -> String {
    if let Some(artist) = entry
        .get("artist")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return artist.to_string();
    }
    if let Some(list) = entry.get("artists").and_then(|v| v.as_array()) {
        let joined: Vec<String> = list
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join(", ");
        }
    }
    for key in ["creator", "uploader", "channel"] {
        if let Some(value) = entry.get(key) {
            if let Some(text) = value.as_str() {
                let text = text.trim();
                if !text.is_empty() {
                    return text.to_string();
                }
            }
            if let Some(list) = value.as_array() {
                let joined: Vec<String> = list
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !joined.is_empty() {
                    return joined.join(", ");
                }
            }
        }
    }
    String::new()
}

fn thumbnail_url(entry: &Value) -> Option<String> {
    if let Some(list) = entry.get("thumbnails").and_then(|v| v.as_array()) {
        for item in list.iter().rev() {
            if let Some(url) = item
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(url.to_string());
            }
        }
    }
    entry
        .get("thumbnail")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

pub fn error_message(result: &process::ProcessResult) -> String {
    let text = String::from_utf8_lossy(&result.stderr);
    let lines: Vec<&str> = text
        .split(['\n', '\r'])
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    let raw = if let Some(error_line) = lines
        .iter()
        .rev()
        .find(|line| line.to_uppercase().starts_with("ERROR:"))
    {
        error_line["ERROR:".len()..].trim().to_string()
    } else if let Some(last) = lines.last() {
        last.to_string()
    } else {
        return format!("yt-dlp завершился с кодом {}", result.exit_code);
    };
    friendly_tool_error(&raw)
}

/// Translates the most common yt-dlp / YouTube failures into short Russian
/// explanations, keeping the original text as a fallback for unfamiliar errors.
pub fn friendly_tool_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let update_hint = "Обновите yt-dlp: yt-dlp -U";
    if lower.contains("requested format is not available")
        || lower.contains("no video formats found")
    {
        return format!("Источник не отдал аудиопоток в поддерживаемом формате. {update_hint}");
    }
    if lower.contains("not a bot") {
        return format!("YouTube требует подтвердить, что запрос сделан не ботом. {update_hint} или попробуйте позже");
    }
    if lower.contains("private video") || lower.contains("this video is private") {
        return "Видео недоступно: это приватный ролик".into();
    }
    if lower.contains("age")
        && (lower.contains("restrict")
            || lower.contains("confirm your age")
            || lower.contains("inappropriate"))
    {
        return "Видео имеет возрастное ограничение и недоступно без входа в аккаунт".into();
    }
    if lower.contains("not available in your country")
        || lower.contains("geo restrict")
        || lower.contains("blocked it in your country")
    {
        return "Видео недоступно в вашем регионе".into();
    }
    if lower.contains("members-only") || lower.contains("join this channel") {
        return "Видео доступно только участникам канала".into();
    }
    if lower.contains("video unavailable")
        || lower.contains("video is not available")
        || lower.contains("has been removed")
        || lower.contains("account associated with this video has been terminated")
    {
        return "Видео недоступно: удалено, скрыто или ограничено на источнике".into();
    }
    if lower.contains("http error 403") || lower.contains("403: forbidden") {
        return format!("Источник отклонил доступ (HTTP 403). {update_hint}");
    }
    if lower.contains("http error 429") || lower.contains("too many requests") {
        return "Источник временно ограничил запросы (HTTP 429). Попробуйте позже".into();
    }
    if lower.contains("unsupported url") {
        return "Ссылка не поддерживается загрузчиком потоков".into();
    }
    let short: String = raw.chars().take(280).collect();
    short
}

/// Resolves a playable stream URL for a stored track.
pub async fn resolve_stream_url(track: &crate::model::Track) -> AppResult<String> {
    if vk::is_vk_track_link(&track.source_url) {
        return vk::client().resolve_stream_url(track).await;
    }
    if track.is_direct {
        let raw = track
            .stream_url
            .clone()
            .unwrap_or_else(|| track.source_url.clone());
        if raw.starts_with("http") || crate::util::local_path_from_text(&raw).is_some() {
            return Ok(raw);
        }
    }
    let page =
        Url::parse(&track.source_url).map_err(|_| AppError::new("Не удалось распознать ссылку"))?;
    if !matches!(page.scheme(), "http" | "https") {
        return Err(AppError::new("Не удалось распознать ссылку"));
    }
    let ytdlp = binary::yt_dlp()?;
    let format = "bestaudio[ext=m4a]/bestaudio[ext=mp3]/bestaudio[protocol^=http]/bestaudio/best";
    let mut arguments = vec![
        "-f".to_string(),
        format.to_string(),
        "-g".to_string(),
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "--no-progress".to_string(),
    ];
    let host = page.host_str().unwrap_or("").to_lowercase();
    if host.contains("youtube.com") || host.contains("youtu.be") {
        arguments.push("--extractor-args".into());
        arguments.push("youtube:player_client=visionos".into());
    }
    arguments.push(page.to_string());
    let result = process::run(&ytdlp, &arguments, Duration::from_secs(45)).await?;
    if result.exit_code != 0 {
        return Err(AppError::new(error_message(&result)));
    }
    let text = String::from_utf8_lossy(&result.stdout);
    for line in text.lines() {
        let line = line.trim();
        if line.to_lowercase().starts_with("http") {
            return Ok(line.to_string());
        }
    }
    Err(AppError::new("Не удалось получить аудиопоток"))
}

/// Additional browser-like headers some CDNs require (YouTube / VK).
pub fn playback_headers(url: &str) -> Vec<(String, String)> {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .unwrap_or_default();
    if host.contains("googlevideo.com")
        || host.contains("youtube.com")
        || host.contains("ytimg.com")
    {
        return vec![
            ("Origin".into(), "https://www.youtube.com".into()),
            ("Referer".into(), "https://www.youtube.com/".into()),
            (
                "User-Agent".into(),
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".into(),
            ),
        ];
    }
    if host.contains("vkuseraudio")
        || host.contains("vk-cdn")
        || host.contains("vkuser")
        || host.contains("userapi")
        || host.contains("vk.ru")
        || host.contains("vk.com")
        || host.contains("vk.me")
    {
        return vec![
            ("Origin".into(), "https://vk.ru".into()),
            ("Referer".into(), "https://vk.ru/".into()),
            ("User-Agent".into(), vk::WEB_USER_AGENT.into()),
        ];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_targets() {
        assert!(matches!(
            extract_url("https://example.com/a.mp3"),
            Some(Target::Url(_))
        ));
        assert!(matches!(
            extract_url("example.com/watch?v=1"),
            Some(Target::Url(_))
        ));
        assert!(extract_url("просто текст").is_none());
        assert!(matches!(extract_url("/tmp/a.mp3"), Some(Target::Local(_))));
    }

    #[test]
    fn direct_extensions() {
        assert!(is_direct_audio_url(
            &Url::parse("https://x/a.MP3?token=1").unwrap()
        ));
        assert!(is_direct_audio_url(&Url::parse("https://x/a.ogg").unwrap()));
        assert!(!is_direct_audio_url(
            &Url::parse("https://x/watch?v=1").unwrap()
        ));
        // M16: Symphonia has no Opus codec — such links must go to yt-dlp.
        assert!(!is_direct_audio_url(
            &Url::parse("https://x/a.opus").unwrap()
        ));
        assert!(!is_direct_audio_url(
            &Url::parse("https://x/a.OGA").unwrap()
        ));
    }

    #[test]
    fn playable_extensions_exclude_opus() {
        for ext in ["opus", "oga"] {
            assert!(
                DIRECT_EXTENSIONS.contains(&ext),
                "{ext} stays a known audio extension"
            );
            assert!(
                !PLAYABLE_EXTENSIONS.contains(&ext),
                "{ext} is not natively playable"
            );
        }
        for ext in ["mp3", "flac", "ogg", "m4a", "wav", "mp4", "caf"] {
            assert!(PLAYABLE_EXTENSIONS.contains(&ext), "{ext} is playable");
        }
        assert_eq!(
            PLAYABLE_EXTENSIONS.len() + 2,
            DIRECT_EXTENSIONS.len(),
            "PLAYABLE_EXTENSIONS = DIRECT_EXTENSIONS minus opus/oga"
        );
    }

    #[test]
    fn opus_urls_route_to_ytdlp() {
        // Remote Opus must not become a "direct" track: yt-dlp can rewrap it.
        assert!(!is_direct_audio_url(
            &Url::parse("https://cdn.example/stream.opus?token=9").unwrap()
        ));
    }

    #[tokio::test]
    async fn local_opus_files_reject_with_clear_error() {
        let dir = std::env::temp_dir().join(format!("soundlink-opus-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let opus = dir.join("track.opus");
        let oga = dir.join("track.oga");
        for path in [&opus, &oga] {
            tokio::fs::write(path, b"fake").await.unwrap();
            let error = fetch_local(path).await.expect_err("opus must not import");
            assert!(
                error.message.contains("Opus"),
                "clear opus error: {}",
                error.message
            );
        }
        // Folder import silently skips Opus instead of failing.
        let files = audio_files(&dir);
        assert!(files.is_empty(), "opus/oga must be skipped: {files:?}");
        let mp3 = dir.join("track.mp3");
        tokio::fs::write(&mp3, b"fake").await.unwrap();
        let files = audio_files(&dir);
        assert_eq!(files, vec![mp3]);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[test]
    fn titles_from_urls() {
        assert_eq!(
            title_from_url(&Url::parse("https://cdn.example/My_Song%20Name.mp3").unwrap()),
            "My Song Name"
        );
    }

    #[test]
    fn parses_yt_dlp_entries() {
        let entry = serde_json::json!({
            "webpage_url": "https://www.youtube.com/watch?v=abc&t=1",
            "title": "Song",
            "uploader": "Artist - Topic",
            "duration": 123,
            "extractor_key": "Youtube",
            "thumbnails": [{"url": "https://img/1"}, {"url": "https://img/2"}]
        });
        let track = parse_entry(&entry).unwrap();
        assert_eq!(track.source_url, "https://www.youtube.com/watch?v=abc");
        assert_eq!(track.artist, "Artist");
        assert_eq!(track.duration, Some(123.0));
        assert_eq!(track.thumbnail_url.as_deref(), Some("https://img/2"));
        assert_eq!(track.source.as_deref(), Some("Youtube"));
    }

    #[test]
    fn friendly_errors_are_russian() {
        assert!(friendly_tool_error("ERROR: Unsupported URL: x").contains("не поддерживается"));
        assert!(friendly_tool_error("This video is private").contains("приватный"));
    }
}
