//! Native VK Music (vk.ru / vk.com) client.
//!
//! Public VK tracks and playlists are played without any user account: the app
//! obtains an anonymous VK web-client token (`login.vk.ru/?act=get_anonym_token`,
//! scope `audio_anonymous`) and uses it for `audio.getById` /
//! `audio.getPlaylistById`. The token is kept in memory only, is never written to
//! disk, and no browser cookies or user credentials are needed. Only the
//! canonical track link is stored in the library; the signed stream URL is
//! resolved right before playback.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;
use tokio::sync::Mutex;
use url::Url;

use super::{AppError, AppResult};
use crate::model::{ExtractResult, ExtractedTrack, Track};
use crate::util::canonical_link_key;

const WEB_CLIENT_ID: &str = "6287487";
const API_VERSION: &str = "5.282";
pub const WEB_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:153.0) Gecko/20100101 Firefox/153.0";

/// Undocumented client secrets of the VK web player (extracted from its JS
/// bundle, sent as `client_secret` to `login.vk.*/?act=get_anonym_token`).
/// These are not user credentials, but VK can rotate them: if anonymous token
/// minting starts failing with `type: "fail"`, refresh the values here **and**
/// in the macOS client (`MacOS/Sources/SoundLink/Services/VKMusic.swift`).
/// The app-level fallback when this breaks is yt-dlp for the same links.
const ANONYM_SECRETS: [&str; 2] = ["QbYic1K3lEV5kTGiqlq2", "o557NLIkAErNhakXrQ7A"];

pub struct VkClient {
    http: reqwest::Client,
    token: Mutex<Option<(String, Option<i64>)>>,
}

static VK: OnceLock<VkClient> = OnceLock::new();

pub fn client() -> &'static VkClient {
    VK.get_or_init(|| {
        let http = reqwest::Client::builder()
            .user_agent(WEB_USER_AGENT)
            .timeout(std::time::Duration::from_secs(20))
            .cookie_store(false)
            .build()
            .expect("VK HTTP client");
        VkClient {
            http,
            token: Mutex::new(None),
        }
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct VkTrackId {
    pub owner_id: i64,
    pub audio_id: i64,
    pub access_key: Option<String>,
}

impl VkTrackId {
    pub fn api_param(&self) -> String {
        let mut value = format!("{}_{}", self.owner_id, self.audio_id);
        if let Some(key) = self.access_key.as_deref().filter(|k| !k.is_empty()) {
            value.push('_');
            value.push_str(key);
        }
        value
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VkLink {
    Track(VkTrackId),
    Playlist {
        owner_id: i64,
        playlist_id: i64,
        access_key: Option<String>,
    },
}

pub fn is_vk_host(host: &str) -> bool {
    let h = host.to_lowercase();
    ["vk.com", "vk.ru", "vkontakte.ru"]
        .iter()
        .any(|base| h == *base || h.ends_with(&format!(".{base}")))
}

pub fn parse(url: &Url) -> Option<VkLink> {
    let host = url.host_str()?;
    if !is_vk_host(host) {
        return None;
    }
    let path = url.path();
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if let Some(id) = parse_track(path, &pairs) {
        return Some(VkLink::Track(id));
    }
    if let Some((owner_id, playlist_id, access_key)) = parse_playlist(path, &pairs) {
        return Some(VkLink::Playlist {
            owner_id,
            playlist_id,
            access_key,
        });
    }
    None
}

pub fn is_vk_track_link(raw: &str) -> bool {
    Url::parse(raw)
        .ok()
        .and_then(|u| parse(&u))
        .map(|link| matches!(link, VkLink::Track(_)))
        .unwrap_or(false)
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

fn parse_track(path: &str, pairs: &[(String, String)]) -> Option<VkTrackId> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex(r"^/audio(-?\d+)_(\d+)(?:_([A-Za-z0-9]+))?/?$"));
    if let Some(caps) = re.captures(path) {
        let owner = caps.get(1)?.as_str().parse().ok()?;
        let audio = caps.get(2)?.as_str().parse().ok()?;
        let key = caps
            .get(3)
            .map(|m| m.as_str().to_string())
            .filter(|k| !k.is_empty());
        return Some(VkTrackId {
            owner_id: owner,
            audio_id: audio,
            access_key: key,
        });
    }
    static LEGACY: OnceLock<Regex> = OnceLock::new();
    let legacy = LEGACY.get_or_init(|| regex(r"^audio_?(-?\d+)_(\d+)(?:_([A-Za-z0-9]+))?$"));
    let z = pairs
        .iter()
        .find(|(k, _)| k.to_lowercase() == "z")
        .map(|(_, v)| v.as_str())?;
    let caps = legacy.captures(z)?;
    Some(VkTrackId {
        owner_id: caps.get(1)?.as_str().parse().ok()?,
        audio_id: caps.get(2)?.as_str().parse().ok()?,
        access_key: caps
            .get(3)
            .map(|m| m.as_str().to_string())
            .filter(|k| !k.is_empty()),
    })
}

fn parse_playlist(path: &str, pairs: &[(String, String)]) -> Option<(i64, i64, Option<String>)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex(r"^/(?:music/)?(?:playlist|album)/(-?\d+)_(\d+)(?:_([A-Za-z0-9]+))?/?$")
    });
    static ZRE: OnceLock<Regex> = OnceLock::new();
    let zre = ZRE.get_or_init(|| regex(r"audio_playlist(-?\d+)_(\d+)(?:(?:_|/)([A-Za-z0-9]+))?"));
    let query_key = pairs
        .iter()
        .find(|(k, _)| matches!(k.to_lowercase().as_str(), "access_key" | "access_hash"))
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty());

    let caps = if let Some(caps) = re.captures(path) {
        caps
    } else if let Some(z) = pairs
        .iter()
        .find(|(k, _)| k.to_lowercase() == "z")
        .map(|(_, v)| v.as_str())
        .and_then(|z| zre.captures(z))
    {
        z
    } else {
        return None;
    };
    let owner = caps.get(1)?.as_str().parse().ok()?;
    let playlist = caps.get(2)?.as_str().parse().ok()?;
    let path_key = caps
        .get(3)
        .map(|m| m.as_str().to_string())
        .filter(|k| !k.is_empty());
    Some((owner, playlist, query_key.or(path_key)))
}

/// `owner_audio` for a classic `vk.com/audio{owner}_{audio}` path.
pub fn track_path_id(path: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex(r"^/audio(-?\d+)_(\d+)(?:_[A-Za-z0-9]+)?/?$"));
    let caps = re.captures(path)?;
    Some(format!(
        "{}_{}",
        caps.get(1)?.as_str(),
        caps.get(2)?.as_str()
    ))
}

/// `owner_playlist` for `/music/playlist/...`, `/music/album/...` or `?z=audio_playlist...`.
pub fn playlist_identity(path: &str, pairs: &[(String, String)]) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex(r"^/(?:music/)?(?:playlist|album)/(-?\d+)_(\d+)(?:_[A-Za-z0-9]+)?/?$")
    });
    if let Some(caps) = re.captures(path) {
        return Some(format!(
            "{}_{}",
            caps.get(1)?.as_str(),
            caps.get(2)?.as_str()
        ));
    }
    static ZRE: OnceLock<Regex> = OnceLock::new();
    let zre = ZRE.get_or_init(|| regex(r"audio_playlist(-?\d+)_(\d+)"));
    let z = pairs
        .iter()
        .find(|(k, _)| k.to_lowercase() == "z")
        .map(|(_, v)| v.as_str())?;
    let caps = zre.captures(z)?;
    Some(format!(
        "{}_{}",
        caps.get(1)?.as_str(),
        caps.get(2)?.as_str()
    ))
}

fn login_hosts() -> Vec<(String, String)> {
    if let Ok(override_base) = std::env::var("LINKPLAY_VK_LOGIN_BASE") {
        let trimmed = override_base.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            if let Ok(url) = Url::parse(&trimmed) {
                if let (Some(scheme), Some(host)) =
                    (url.scheme().to_string().into(), url.host_str())
                {
                    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
                    return vec![(trimmed, format!("{scheme}://{host}{port}"))];
                }
            }
            return vec![(trimmed, "https://vk.ru".into())];
        }
    }
    vec![
        ("https://login.vk.ru".into(), "https://vk.ru".into()),
        ("https://login.vk.com".into(), "https://vk.com".into()),
    ]
}

fn api_bases() -> Vec<String> {
    if let Ok(override_base) = std::env::var("LINKPLAY_VK_API_BASE") {
        if !override_base.trim().is_empty() {
            return vec![override_base.trim().to_string()];
        }
    }
    vec![
        "https://web.api.vk.ru/method".into(),
        "https://web.api.vk.com/method".into(),
        "https://api.vk.ru/method".into(),
        "https://api.vk.com/method".into(),
    ]
}

enum ApiFailure {
    Transport(String),
    Api { code: i64, message: String },
}

fn api_error_message(code: i64, message: &str) -> String {
    let text = if message.trim().is_empty() {
        "неизвестная ошибка"
    } else {
        message.trim()
    };
    match code {
        5 => "VK: анонимная сессия не принята — повторите позже".to_string(),
        6 | 9 | 29 => "VK: слишком много запросов — повторите позже".to_string(),
        15 | 18 | 30 => format!("VK: нет публичного доступа к треку или плейлисту ({text})"),
        100 | 201 => format!("VK: трек или плейлист не найден ({text})"),
        _ => format!("VK: {text} (код {code})"),
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Normalises the `expires`/`expired_at` field of the anonym-token response
/// into an absolute unix-seconds deadline (VK has been seen returning both
/// shapes — see the macOS client, which assumes absolute epoch). A value below
/// 10^10 cannot credibly be a far-future deadline, so it is treated as
/// "seconds remaining" and anchored to `now`; anything larger passes through
/// as an absolute deadline (this also keeps millisecond epochs out of the
/// relative branch). A hypothetical absolute epoch *seconds* value (~1.7e9)
/// would be extended into the far future instead of expiring early; that is
/// deliberate, because a stale token then surfaces as API error 5, which
/// already clears the cache and re-mints — one wasted call instead of a
/// re-mint on every request (the old bug for relative values like 3600).
fn token_expiry_absolute(raw: i64, now: i64) -> i64 {
    if raw < 10_000_000_000 {
        now.saturating_add(raw)
    } else {
        raw
    }
}

impl VkClient {
    async fn fetch_anonymous_token(&self) -> AppResult<(String, Option<i64>)> {
        let mut last_info = "не удалось связаться с VK".to_string();
        let form = format!(
            "client_id={WEB_CLIENT_ID}&scopes=audio_anonymous%2Cvideo_anonymous%2Cphotos_anonymous%2Cprofile_anonymous&isApiOauthAnonymEnabled=false&version=1&app_id={WEB_CLIENT_ID}"
        );
        for (base, origin) in login_hosts() {
            for secret in ANONYM_SECRETS {
                let url = format!("{base}/?act=get_anonym_token");
                let response = self
                    .http
                    .post(&url)
                    .header("User-Agent", WEB_USER_AGENT)
                    .header("Accept", "*/*")
                    .header("X-Requested-With", "XMLHttpRequest")
                    .header("Origin", &origin)
                    .header("Referer", format!("{origin}/"))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(format!("client_secret={secret}&{form}"))
                    .send()
                    .await;
                let response = match response {
                    Ok(value) => value,
                    Err(error) => {
                        last_info = error.to_string();
                        continue;
                    }
                };
                let status = response.status().as_u16();
                if !(200..300).contains(&status) {
                    last_info = format!("HTTP {status}");
                    continue;
                }
                let Ok(object) = response.json::<Value>().await else {
                    last_info = "некорректный ответ".into();
                    continue;
                };
                let kind = object
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                if kind == "okay" || kind == "ok" {
                    let token = object
                        .get("data")
                        .and_then(|d| d.get("access_token"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    if let Some(token) = token {
                        let expires = object
                            .get("data")
                            .and_then(|d| d.get("expires").or_else(|| d.get("expired_at")))
                            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));
                        return Ok((token, expires));
                    }
                    last_info = "пустой токен".into();
                    continue;
                }
                last_info = object
                    .get("error_info")
                    .and_then(|v| v.as_str())
                    .or_else(|| object.get("error").and_then(|v| v.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or("неизвестная ошибка")
                    .to_string();
            }
        }
        Err(AppError::new(format!(
            "VK: не удалось открыть анонимный доступ ({last_info})"
        )))
    }

    async fn ensure_token(&self) -> AppResult<String> {
        let mut guard = self.token.lock().await;
        if let Some((token, expires)) = guard.as_ref() {
            // Stored values are normalised to absolute seconds on write.
            if expires.map(|e| e - now_secs() > 120).unwrap_or(true) {
                return Ok(token.clone());
            }
        }
        let minted = self.fetch_anonymous_token().await?;
        *guard = Some((
            minted.0.clone(),
            minted.1.map(|raw| token_expiry_absolute(raw, now_secs())),
        ));
        Ok(minted.0)
    }

    async fn request_api(
        &self,
        method: &str,
        params: &[(String, String)],
        token: &str,
    ) -> Result<Value, ApiFailure> {
        let mut last_failure = ApiFailure::Transport("VK API недоступен".into());
        for base in api_bases() {
            let trimmed = base.trim_end_matches('/');
            let Ok(mut url) = Url::parse(&format!("{trimmed}/{method}")) else {
                continue;
            };
            {
                let mut query = url.query_pairs_mut();
                query.append_pair("access_token", token);
                query.append_pair("client_id", WEB_CLIENT_ID);
                query.append_pair("v", API_VERSION);
                for (key, value) in params {
                    query.append_pair(key, value);
                }
            }
            let response = self
                .http
                .get(url)
                .header("User-Agent", WEB_USER_AGENT)
                .header("Accept", "*/*")
                .send()
                .await;
            let response = match response {
                Ok(value) => value,
                Err(error) => {
                    last_failure = ApiFailure::Transport(error.to_string());
                    continue;
                }
            };
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                last_failure = ApiFailure::Transport(format!("HTTP {status}"));
                continue;
            }
            let Ok(object) = response.json::<Value>().await else {
                last_failure = ApiFailure::Transport("некорректный ответ VK API".into());
                continue;
            };
            if let Some(error) = object.get("error") {
                let code = error
                    .get("error_code")
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .unwrap_or(0);
                let message = error
                    .get("error_msg")
                    .and_then(|v| v.as_str())
                    .unwrap_or("неизвестная ошибка")
                    .to_string();
                last_failure = ApiFailure::Api { code, message };
                if code == 5 {
                    continue;
                }
                return Err(last_failure);
            }
            return Ok(object.get("response").cloned().unwrap_or(Value::Null));
        }
        Err(last_failure)
    }

    async fn call_api(&self, method: &str, params: &[(String, String)]) -> AppResult<Value> {
        let mut token = self.ensure_token().await?;
        let mut refreshed = false;
        loop {
            match self.request_api(method, params, &token).await {
                Ok(value) => return Ok(value),
                Err(ApiFailure::Transport(message)) => {
                    return Err(AppError::new(format!("VK: сеть недоступна ({message})")))
                }
                Err(ApiFailure::Api { code, message }) => {
                    if code == 5 && !refreshed {
                        refreshed = true;
                        *self.token.lock().await = None;
                        token = self.ensure_token().await?;
                        continue;
                    }
                    return Err(AppError::new(api_error_message(code, &message)));
                }
            }
        }
    }

    pub async fn fetch(&self, url: &Url) -> AppResult<ExtractResult> {
        match parse(url) {
            Some(VkLink::Track(id)) => Ok(ExtractResult::Track(self.fetch_track(&id).await?)),
            Some(VkLink::Playlist {
                owner_id,
                playlist_id,
                access_key,
            }) => {
                let mut params = vec![
                    ("owner_id".to_string(), owner_id.to_string()),
                    ("playlist_id".to_string(), playlist_id.to_string()),
                    ("extra_fields".to_string(), "audio_ids".to_string()),
                ];
                if let Some(key) = access_key.filter(|k| !k.is_empty()) {
                    params.push(("access_key".to_string(), key));
                }
                let response = self.call_api("audio.getPlaylistById", &params).await?;
                let root = if response.is_object() {
                    response
                } else if let Some(first) = response.as_array().and_then(|a| a.first()) {
                    first.clone()
                } else {
                    return Err(AppError::new("В плейлисте VK нет доступных треков"));
                };
                let playlist = root
                    .get("playlist")
                    .cloned()
                    .unwrap_or_else(|| root.clone());
                let title = playlist
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();

                let mut tracks: Vec<ExtractedTrack> = Vec::new();
                if let Some(list) = playlist
                    .get("list")
                    .and_then(|v| v.as_array())
                    .or_else(|| root.get("audios").and_then(|v| v.as_array()))
                {
                    tracks = list.iter().filter_map(extracted_from_object).collect();
                }
                if tracks.is_empty() {
                    let ids =
                        audio_ids(root.get("audio_ids").or_else(|| playlist.get("audio_ids")));
                    if !ids.is_empty() {
                        tracks = self.fetch_tracks(&ids).await?;
                    }
                }
                if tracks.is_empty() {
                    return Err(AppError::new("В плейлисте VK нет доступных треков"));
                }
                Ok(ExtractResult::Playlist {
                    name: if title.is_empty() {
                        "Плейлист VK".into()
                    } else {
                        title
                    },
                    tracks,
                })
            }
            None => Err(AppError::new("Не удалось распознать ссылку VK")),
        }
    }

    async fn fetch_track(&self, id: &VkTrackId) -> AppResult<ExtractedTrack> {
        let response = self
            .call_api("audio.getById", &[("audios".into(), id.api_param())])
            .await?;
        let item = first_audio_object(&response).ok_or_else(|| {
            AppError::new(
                "VK не вернул трек: он удалён, скрыт или доступен только после входа в VK",
            )
        })?;
        extracted_from_object_with_key(&item, id.access_key.as_deref())
            .ok_or_else(|| AppError::new("VK не вернул трек"))
    }

    async fn fetch_tracks(&self, ids: &[String]) -> AppResult<Vec<ExtractedTrack>> {
        let mut tracks = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let keys = access_keys_by_base(ids);
        for chunk in ids.chunks(100) {
            let response = self
                .call_api("audio.getById", &[("audios".into(), chunk.join(","))])
                .await?;
            if let Some(list) = response.as_array() {
                for item in list {
                    let owner = json_i64(item.get("owner_id")).unwrap_or(0);
                    let audio = json_i64(item.get("id")).unwrap_or(0);
                    let fallback = keys.get(&format!("{owner}_{audio}")).cloned();
                    if let Some(track) = extracted_from_object_with_key(item, fallback.as_deref()) {
                        let key = canonical_link_key(&track.source_url);
                        if seen.insert(key) {
                            tracks.push(track);
                        }
                    }
                }
            }
        }
        Ok(tracks)
    }

    /// Resolves a fresh signed audio URL for a stored VK track. Prefers the plain
    /// mp3 counterpart of VK's HLS link.
    pub async fn resolve_stream_url(&self, track: &Track) -> AppResult<String> {
        let url = Url::parse(&track.source_url)
            .map_err(|_| AppError::new("Не удалось распознать ссылку VK"))?;
        let Some(VkLink::Track(id)) = parse(&url) else {
            return Err(AppError::new("Не удалось распознать ссылку трека VK"));
        };
        let response = self
            .call_api("audio.getById", &[("audios".into(), id.api_param())])
            .await?;
        let Some(item) = first_audio_object(&response) else {
            return Err(AppError::new("VK не вернул трек"));
        };
        let raw = item
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if raw.is_empty() {
            return Err(AppError::new(
                "VK не вернул ссылку на аудио: трек недоступен, удалён или закрыт для публичного доступа",
            ));
        }
        let converted = mp3_url(&raw);
        if !converted.starts_with("http") {
            return Err(AppError::new("VK вернул некорректную ссылку на аудио"));
        }
        Ok(converted)
    }
}

fn audio_ids(value: Option<&Value>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    if let Some(list) = value.as_array() {
        let mut ids = Vec::new();
        for item in list {
            if let Some(text) = item.as_str() {
                let text = text.trim();
                if !text.is_empty() {
                    ids.push(text.to_string());
                }
            } else if item.is_object() {
                if let Some(audio_id) = item
                    .get("audio_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    ids.push(audio_id);
                } else if let (Some(owner), Some(id)) =
                    (json_i64(item.get("owner_id")), json_i64(item.get("id")))
                {
                    let mut value = format!("{owner}_{id}");
                    if let Some(key) = item
                        .get("access_key")
                        .or_else(|| item.get("access_hash"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        value.push('_');
                        value.push_str(key);
                    }
                    ids.push(value);
                }
            }
        }
        return ids;
    }
    Vec::new()
}

fn access_keys_by_base(ids: &[String]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for raw in ids {
        let parts: Vec<&str> = raw.splitn(3, '_').collect();
        if parts.len() == 3 && !parts[2].is_empty() {
            map.insert(format!("{}_{}", parts[0], parts[1]), parts[2].to_string());
        }
    }
    map
}

fn first_audio_object(response: &Value) -> Option<Value> {
    if let Some(list) = response.as_array() {
        return list.first().cloned();
    }
    if response.is_object() {
        return Some(response.clone());
    }
    None
}

fn json_i64(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|f| f as i64))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

fn json_f64(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

fn extracted_from_object(object: &Value) -> Option<ExtractedTrack> {
    extracted_from_object_with_key(object, None)
}

fn extracted_from_object_with_key(
    object: &Value,
    fallback_key: Option<&str>,
) -> Option<ExtractedTrack> {
    let audio_id = json_i64(object.get("id"))?;
    let owner_id = json_i64(object.get("owner_id")).unwrap_or(0);
    let artist = object
        .get("artist")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let mut title = object
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        title = "Без названия".into();
    }
    let duration = json_f64(object.get("duration"));
    let raw_key = object
        .get("access_key")
        .or_else(|| object.get("access_hash"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let access_key = raw_key.or_else(|| fallback_key.map(|s| s.to_string()));
    let mut source_url = format!("https://vk.com/audio{owner_id}_{audio_id}");
    if let Some(key) = access_key.as_deref().filter(|k| !k.is_empty()) {
        source_url.push('_');
        source_url.push_str(key);
    }
    Some(ExtractedTrack {
        title,
        artist,
        duration,
        source_url,
        stream_url: None,
        thumbnail_url: thumbnail_url(object),
        source: Some("VK".into()),
        is_direct: false,
        artwork_data: None,
    })
}

fn thumbnail_url(object: &Value) -> Option<String> {
    let album = object.get("album")?;
    if let Some(thumb) = album.get("thumb").and_then(|v| v.as_object()) {
        for key in [
            "photo_1200",
            "photo_600",
            "photo_300",
            "photo_270",
            "photo_130",
            "photo_75",
        ] {
            if let Some(value) = thumb
                .get(key)
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return Some(value.to_string());
            }
        }
        let mut keys: Vec<&String> = thumb.keys().collect();
        keys.sort();
        for key in keys {
            if let Some(value) = thumb
                .get(key)
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| s.starts_with("http"))
            {
                return Some(value.to_string());
            }
        }
    }
    for key in ["thumb_url", "photo_600", "photo_300", "cover_url"] {
        if let Some(value) = album
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| s.starts_with("http"))
        {
            return Some(value.to_string());
        }
    }
    None
}

/// VK serves `…/<hash>/audios/<hash>/index.m3u8?extra=…`; the same audio is
/// available as `…/audios/<hash>.mp3?extra=…`.
pub fn mp3_url(raw: &str) -> String {
    match raw.find('?') {
        Some(index) => {
            let path = &raw[..index];
            let query = &raw[index..];
            let converted = mp3_url_from_path(path);
            if converted == path {
                raw.to_string()
            } else {
                format!("{converted}{query}")
            }
        }
        None => mp3_url_from_path(raw),
    }
}

fn mp3_url_from_path(path: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex(r"(/[0-9a-f]+)?(/audios)?/([0-9a-f]+)/index\.m3u8"));
    let result = re.replace_all(path, "${1}${2}/${3}.mp3").to_string();
    if result.contains(".mp3") {
        result
    } else {
        path.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn parses_track_links() {
        let link = parse(&url("https://vk.com/audio-2001_2_abcdef")).unwrap();
        assert_eq!(
            link,
            VkLink::Track(VkTrackId {
                owner_id: -2001,
                audio_id: 2,
                access_key: Some("abcdef".into())
            })
        );
        let legacy = parse(&url("https://vk.com/audio?z=audio_123_45")).unwrap();
        assert_eq!(
            legacy,
            VkLink::Track(VkTrackId {
                owner_id: 123,
                audio_id: 45,
                access_key: None
            })
        );
        assert!(parse(&url("https://vk.com/artist/foo")).is_none());
    }

    #[test]
    fn parses_playlist_links() {
        let link = parse(&url("https://m.vk.ru/music/playlist/-1_2_key")).unwrap();
        assert!(matches!(
            link,
            VkLink::Playlist {
                owner_id: -1,
                playlist_id: 2,
                ..
            }
        ));
        let z = parse(&url("https://vk.com/audios123?z=audio_playlist-5_6_abc")).unwrap();
        assert!(matches!(
            z,
            VkLink::Playlist {
                owner_id: -5,
                playlist_id: 6,
                access_key: Some(_)
            }
        ));
    }

    #[test]
    fn converts_hls_to_mp3() {
        assert_eq!(
            mp3_url("https://cdn.example/abc123/audios/def456/index.m3u8?extra=token"),
            "https://cdn.example/abc123/audios/def456.mp3?extra=token"
        );
        assert_eq!(
            mp3_url("https://cdn.example/a.mp3?x=1"),
            "https://cdn.example/a.mp3?x=1"
        );
    }

    #[test]
    fn parses_audio_ids() {
        let value = serde_json::json!([
            "1_2_key",
            {"audio_id": "3_4_k"},
            {"owner_id": 5, "id": 6, "access_key": "z"}
        ]);
        assert_eq!(audio_ids(Some(&value)), vec!["1_2_key", "3_4_k", "5_6_z"]);
    }

    #[test]
    fn token_expiry_normalises_both_forms() {
        // Unix seconds, late 2026.
        let now = 1_767_000_000;
        // Relative form ("seconds remaining") is anchored to now.
        assert_eq!(token_expiry_absolute(3600, now), now + 3600);
        assert_eq!(token_expiry_absolute(0, now), now);
        // Absolute form passes through untouched.
        assert_eq!(token_expiry_absolute(17_000_003_600, now), 17_000_003_600);
        assert_eq!(
            token_expiry_absolute(1_800_000_000_000, now),
            1_800_000_000_000
        );
        // The old bug: a raw relative value compared against epoch-now looked
        // expired on every call (3600 - now > 120 is false). After
        // normalisation the ensure_token freshness check passes.
        let expiry = token_expiry_absolute(3600, now);
        assert!(expiry - now > 120);
        // A genuinely near-expiry token still refreshes.
        let almost_dead = token_expiry_absolute(60, now);
        assert!(almost_dead - now <= 120);
    }
}
