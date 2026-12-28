//! Import resolution: local files/folders, configs (.link/.lp/.json) and audio
//! links. Runs off the UI thread and returns a plain outcome.

use std::path::Path;
use std::time::Duration;

use crate::library::{self, ConfigError, ImportedConfig, MAX_CONFIG_SIZE};
use crate::model::ExtractResult;
use crate::net::Net;
use crate::services::extractor::{self, Target};

pub enum ImportOutcome {
    Extracted(ExtractResult),
    Config(ImportedConfig),
    Directory {
        configs: Vec<ImportedConfig>,
        audio: Vec<crate::model::ExtractedTrack>,
        folder_name: String,
    },
}

#[derive(Default)]
pub struct ConfigBatchResult {
    pub new_tracks: usize,
    pub resolved_ids: Vec<uuid::Uuid>,
    pub picker_ids: Vec<uuid::Uuid>,
    pub playlists_touched: usize,
    pub configs_with_auto_playlists: usize,
    pub skipped: usize,
    pub changed: bool,
}

const MEDIA_HOSTS: [&str; 8] = [
    "youtube.com",
    "youtu.be",
    "soundcloud.com",
    "bandcamp.com",
    "vk.com",
    "vk.ru",
    "vkvideo.ru",
    "vkontakte.ru",
];

pub async fn resolve_import(net: &Net, input: String) -> Result<ImportOutcome, String> {
    let Some(target) = extractor::extract_url(&input) else {
        return Err("Не удалось распознать ссылку".into());
    };
    match target {
        Target::Local(path) => resolve_local(&path).await,
        Target::Url(url) => resolve_url(net, &url).await,
    }
}

async fn resolve_local(path: &Path) -> Result<ImportOutcome, String> {
    if path.is_dir() {
        let directory = path.to_path_buf();
        let configs = tokio::task::spawn_blocking({
            let directory = directory.clone();
            move || library::load_local_configs(&directory)
        })
        .await
        .unwrap_or_default();
        if configs.is_empty() {
            return extractor::fetch(&Target::Local(directory))
                .await
                .map(ImportOutcome::Extracted)
                .map_err(|e| e.message);
        }
        let files = tokio::task::spawn_blocking({
            let directory = directory.clone();
            move || extractor::audio_files(&directory)
        })
        .await
        .unwrap_or_default();
        let mut audio = Vec::new();
        for file in files {
            if let Ok(ExtractResult::Track(track)) = extractor::fetch(&Target::Local(file)).await {
                audio.push(track);
            }
        }
        let folder_name = directory
            .file_name()
            .map(|n| n.to_string_lossy().trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Локальная папка".to_string());
        return Ok(ImportOutcome::Directory {
            configs,
            audio,
            folder_name,
        });
    }

    if library::supported_config_extension(path) {
        let path = path.to_path_buf();
        let data = tokio::task::spawn_blocking(move || library::read_local_config(&path))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let config = library::decode_config(&data).map_err(|e| e.to_string())?;
        return Ok(ImportOutcome::Config(config));
    }
    extractor::fetch(&Target::Local(path.to_path_buf()))
        .await
        .map(ImportOutcome::Extracted)
        .map_err(|e| e.message)
}

async fn resolve_url(net: &Net, url: &url::Url) -> Result<ImportOutcome, String> {
    let extension = url
        .path()
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_lowercase())
        .unwrap_or_default();
    let host = url.host_str().unwrap_or("").to_lowercase();
    let media_host = MEDIA_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")));

    let supported_config = matches!(extension.as_str(), "link" | "lp" | "json");
    // Known-audio links (including Opus) skip the JSON sniffing; extractor::fetch
    // itself decides direct-vs-yt-dlp via the playable list (M16).
    let direct_audio = extractor::DIRECT_EXTENSIONS.contains(&extension.as_str());

    if supported_config {
        let data = fetch_config_data(net, url, &[]).await?;
        let config = library::decode_config(&data).map_err(|e| e.to_string())?;
        return Ok(ImportOutcome::Config(config));
    }
    if direct_audio || media_host {
        return extractor::fetch(&Target::Url(url.clone()))
            .await
            .map(ImportOutcome::Extracted)
            .map_err(|e| e.message);
    }
    let (is_json, head) = looks_like_json(net, url).await;
    if is_json {
        // Pass the already-downloaded head so fetch_config_data continues the
        // stream instead of refetching the first kilobytes (M8b).
        let data = fetch_config_data(net, url, &head).await?;
        return match library::decode_config(&data) {
            Ok(config) => Ok(ImportOutcome::Config(config)),
            Err(error) => Err(error.to_string()),
        };
    }
    extractor::fetch(&Target::Url(url.clone()))
        .await
        .map(ImportOutcome::Extracted)
        .map_err(|e| e.message)
}

/// Downloads a remote config body with a streaming size cap (M8a).
///
/// `prefetched` holds the bytes `looks_like_json` already read as a `Range`
/// head: the request then continues with `bytes=<len>-` and the pieces are
/// stitched together. If the server ignores `Range` and answers with a full
/// 200 body, the prefetched head is discarded and the response is streamed on
/// its own, so no bytes are duplicated. The body is read chunk-by-chunk and
/// aborted as soon as it crosses [`MAX_CONFIG_SIZE`] instead of buffering an
/// oversized payload first.
async fn fetch_config_data(
    net: &Net,
    url: &url::Url,
    prefetched: &[u8],
) -> Result<Vec<u8>, String> {
    let mut request = net
        .client
        .get(url.as_str())
        .timeout(Duration::from_secs(20));
    if !prefetched.is_empty() {
        request = request.header("Range", format!("bytes={}-", prefetched.len()));
    }
    let mut response = request
        .send()
        .await
        .map_err(|e| format!("Не удалось загрузить конфиг: {e}"))?;
    let status = response.status();
    if status.as_u16() == 416 && !prefetched.is_empty() {
        // The head already covers the whole (small) body.
        if prefetched.len() as u64 > MAX_CONFIG_SIZE {
            return Err(ConfigError::TooLarge.to_string());
        }
        return Ok(prefetched.to_vec());
    }
    if !status.is_success() {
        return Err(format!(
            "Не удалось загрузить конфиг: HTTP {}",
            status.as_u16()
        ));
    }
    let mut data: Vec<u8> = Vec::new();
    if status.as_u16() == 206 {
        data.extend_from_slice(prefetched);
    }
    if let Some(length) = response.content_length() {
        if length.saturating_add(data.len() as u64) > MAX_CONFIG_SIZE {
            return Err(ConfigError::TooLarge.to_string());
        }
    }
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|e| format!("Не удалось загрузить конфиг: {e}"))?;
        let Some(chunk) = chunk else {
            break;
        };
        data.extend_from_slice(&chunk);
        // Early exit without buffering past the cap + one chunk.
        if data.len() as u64 > MAX_CONFIG_SIZE {
            return Err(ConfigError::TooLarge.to_string());
        }
    }
    Ok(data)
}

/// Probes a body-less-unknown URL for a JSON config. Returns `(looks_like_json,
/// head_bytes)`: the head is the already-read prefix of the body so the caller
/// can continue the download without refetching it (M8b). When the headers
/// alone prove it is JSON no body is read and the head is empty.
async fn looks_like_json(net: &Net, url: &url::Url) -> (bool, Vec<u8>) {
    let response = net
        .client
        .get(url.as_str())
        .header("Range", "bytes=0-4095")
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    let Ok(mut response) = response else {
        return (false, Vec::new());
    };
    if !response.status().is_success() && response.status().as_u16() != 206 {
        return (false, Vec::new());
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let disposition = response
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    if content_type.contains("json")
        || disposition.contains(".json")
        || disposition.contains(".link")
        || disposition.contains(".lp")
    {
        return (true, Vec::new());
    }
    let mut prefix = Vec::new();
    while prefix.len() < 4096 {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                prefix.extend_from_slice(&chunk);
                if chunk.is_empty() {
                    break;
                }
            }
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&prefix).trim().to_string();
    (text.starts_with('{') || text.starts_with('['), prefix)
}
