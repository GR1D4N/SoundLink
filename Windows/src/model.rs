//! Shared data schema. Mirrors `MacOS/Sources/SoundLink/Models.swift` and the
//! server's `internal/model`: `library.json`, `.link` configs and the room /
//! stream REST+WS payloads all use the same `Track` / `Playlist` JSON.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod iso_date {
    use chrono::{DateTime, SecondsFormat, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(date: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&date.to_rfc3339_opts(SecondsFormat::Millis, true))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let raw = String::deserialize(d)?;
        parse_date(&raw).ok_or_else(|| serde::de::Error::custom(format!("Invalid date: {raw}")))
    }

    pub fn parse_date(raw: &str) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    }
}

pub fn now() -> DateTime<Utc> {
    Utc::now()
}

fn default_uuid() -> Uuid {
    Uuid::new_v4()
}

fn default_now() -> DateTime<Utc> {
    now()
}

fn uuid_or_new<'de, D>(deserializer: D) -> Result<Uuid, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value
        .and_then(|text| Uuid::parse_str(text.trim()).ok())
        .unwrap_or_else(Uuid::new_v4))
}

fn date_or_now<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value
        .as_deref()
        .and_then(iso_date::parse_date)
        .unwrap_or_else(now))
}

/// One track. A `source_url` is required: a track without any source can never
/// be played, so malformed configs are rejected instead of imported as empty rows.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Track {
    #[serde(default = "default_uuid", deserialize_with = "uuid_or_new")]
    pub id: Uuid,
    #[serde(default, deserialize_with = "null_default")]
    pub title: String,
    #[serde(default, deserialize_with = "null_default")]
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(rename = "sourceURL")]
    pub source_url: String,
    #[serde(rename = "streamURL", default, skip_serializing_if = "Option::is_none")]
    pub stream_url: Option<String>,
    #[serde(
        rename = "thumbnailURL",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(rename = "isDirect", default, deserialize_with = "null_default")]
    pub is_direct: bool,
    #[serde(
        rename = "addedAt",
        default = "default_now",
        deserialize_with = "date_or_now",
        serialize_with = "iso_date::serialize"
    )]
    pub added_at: DateTime<Utc>,
}

impl Track {
    /// Convenience constructor; currently exercised only by tests.
    #[allow(dead_code)]
    pub fn new(title: impl Into<String>, source_url: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            title: title.into(),
            artist: String::new(),
            duration: None,
            source_url: source_url.into(),
            stream_url: None,
            thumbnail_url: None,
            source: None,
            is_direct: false,
            added_at: now(),
        }
    }

    pub fn display_title(&self) -> String {
        let t = self.title.trim();
        if t.is_empty() {
            "Без названия".to_string()
        } else {
            t.to_string()
        }
    }

    pub fn display_artist(&self) -> String {
        let a = self.artist.trim();
        if a.is_empty() {
            "Неизвестный исполнитель".to_string()
        } else {
            a.to_string()
        }
    }

    pub fn source_label(&self) -> Option<String> {
        let source = self.source.as_ref()?;
        let s = source.to_lowercase();
        if s.contains("youtube") {
            return Some("YouTube".into());
        }
        if s.contains("soundcloud") {
            return Some("SoundCloud".into());
        }
        if s.contains("bandcamp") {
            return Some("Bandcamp".into());
        }
        if s.contains("vk") || s.contains("vkontakte") {
            return Some("VK".into());
        }
        if s.contains("local") {
            return Some("Local".into());
        }
        if s.contains("direct") || s.contains("generic") || s.contains("url") {
            return Some("URL".into());
        }
        if s.is_empty() {
            return None;
        }
        Some(source.clone())
    }

    /// Identifier as the server knows it: lowercase UUID string.
    pub fn server_id(&self) -> String {
        self.id.to_string()
    }

    pub fn duration_clock(&self) -> String {
        match self.duration {
            Some(seconds) => crate::util::TimeFormat::clock(seconds),
            None => "–:––".to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Playlist {
    #[serde(default = "default_uuid", deserialize_with = "uuid_or_new")]
    pub id: Uuid,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
    /// Track IDs only — links live once in `Library::tracks`, membership lives here.
    #[serde(rename = "trackIDs", default, deserialize_with = "null_default")]
    pub track_ids: Vec<Uuid>,
    #[serde(
        rename = "createdAt",
        default = "default_now",
        deserialize_with = "date_or_now",
        serialize_with = "iso_date::serialize"
    )]
    pub created_at: DateTime<Utc>,
}

impl Playlist {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            track_ids: Vec::new(),
            created_at: now(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Library {
    #[serde(default = "default_version", deserialize_with = "null_default")]
    pub version: i32,
    #[serde(default, deserialize_with = "null_default")]
    pub tracks: Vec<Track>,
    #[serde(default, deserialize_with = "null_default")]
    pub playlists: Vec<Playlist>,
}

fn default_version() -> i32 {
    1
}

impl Default for Library {
    fn default() -> Self {
        Self {
            version: 1,
            tracks: Vec::new(),
            playlists: Vec::new(),
        }
    }
}

/// Client-side extraction result, converted into a stored `Track` on import.
#[derive(Clone, Debug, Default)]
pub struct ExtractedTrack {
    pub title: String,
    pub artist: String,
    pub duration: Option<f64>,
    pub source_url: String,
    pub stream_url: Option<String>,
    pub thumbnail_url: Option<String>,
    pub source: Option<String>,
    pub is_direct: bool,
    pub artwork_data: Option<Vec<u8>>,
}

impl ExtractedTrack {
    pub fn make_track(&self) -> Track {
        Track {
            id: Uuid::new_v4(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            duration: self.duration,
            source_url: self.source_url.clone(),
            stream_url: self.stream_url.clone(),
            thumbnail_url: self.thumbnail_url.clone(),
            source: self.source.clone(),
            is_direct: self.is_direct,
            added_at: now(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum ExtractResult {
    Track(ExtractedTrack),
    Playlist {
        name: String,
        tracks: Vec<ExtractedTrack>,
    },
}

// ---------------------------------------------------------------------------
// Rooms / streams wire models
// ---------------------------------------------------------------------------

/// Server transport state of a room. `position` is valid at `updated_at_ms`
/// (server wall clock); the live playhead is derived with the clock offset.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RoomPlayback {
    #[serde(rename = "trackID", default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    #[serde(default = "default_stopped", deserialize_with = "null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "null_default")]
    pub position: f64,
    #[serde(rename = "updatedAt", default, deserialize_with = "null_default")]
    pub updated_at_ms: i64,
    #[serde(rename = "repeat", default, deserialize_with = "null_default")]
    pub repeat_one: bool,
    #[serde(
        rename = "shuffleOrder",
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub shuffle_order: Vec<String>,
}

fn default_stopped() -> String {
    "stopped".into()
}

/// Accepts an explicit JSON `null` where a missing field would default anyway
/// (older servers emit `"queue": null`).
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

impl Default for RoomPlayback {
    fn default() -> Self {
        Self::stopped()
    }
}

impl RoomPlayback {
    pub fn stopped() -> Self {
        Self {
            track_id: None,
            status: "stopped".into(),
            position: 0.0,
            updated_at_ms: 0,
            repeat_one: false,
            shuffle_order: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RoomPublic {
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
    #[serde(rename = "createdAt", default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default = "default_true", deserialize_with = "null_default")]
    pub collaborative: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub tracks: Vec<Track>,
    #[serde(default, deserialize_with = "null_default")]
    pub queue: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub playback: RoomPlayback,
}

fn default_true() -> bool {
    true
}

/// A room the user created or joined, persisted in `rooms.json`. The guest token
/// lives in `share_url`'s fragment; both tokens are stored locally.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedRoom {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "serverURL")]
    pub server_url: String,
    #[serde(rename = "shareURL")]
    pub share_url: String,
    #[serde(rename = "hostToken", default, skip_serializing_if = "Option::is_none")]
    pub host_token: Option<String>,
    #[serde(default = "default_true")]
    pub collaborative: bool,
    #[serde(rename = "addedAt", default = "default_now", with = "iso_date")]
    pub added_at: DateTime<Utc>,
    #[serde(
        rename = "lastJoinedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_joined_at: Option<DateTime<Utc>>,
}

impl SavedRoom {
    pub fn guest_token(&self) -> String {
        crate::links::RoomLink::parse(&self.share_url)
            .and_then(|l| l.guest_token)
            .unwrap_or_default()
    }

    pub fn base(&self) -> String {
        self.server_url.trim_end_matches('/').to_string()
    }

    pub fn token_for_control(&self) -> String {
        self.host_token
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| self.guest_token())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StreamPublic {
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
    #[serde(rename = "createdAt", default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "null_default")]
    pub live: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub listeners: i64,
}

/// One chat line. `at` is the server wall clock in unix milliseconds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StreamChatMessage {
    #[serde(default = "default_uuid_string")]
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub nick: String,
    #[serde(default, deserialize_with = "null_default")]
    pub text: String,
    #[serde(default, deserialize_with = "null_default")]
    pub at: i64,
    #[serde(default, deserialize_with = "null_default")]
    pub host: bool,
}

fn default_uuid_string() -> String {
    Uuid::new_v4().to_string()
}

impl StreamChatMessage {
    pub fn date(&self) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp_millis(self.at).unwrap_or_else(Utc::now)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedStream {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "serverURL")]
    pub server_url: String,
    #[serde(rename = "shareURL")]
    pub share_url: String,
    #[serde(rename = "hostToken", default, skip_serializing_if = "Option::is_none")]
    pub host_token: Option<String>,
    #[serde(rename = "addedAt", default = "default_now", with = "iso_date")]
    pub added_at: DateTime<Utc>,
    #[serde(
        rename = "lastJoinedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_joined_at: Option<DateTime<Utc>>,
}

impl SavedStream {
    pub fn is_host(&self) -> bool {
        self.host_token
            .as_deref()
            .map(|t| !t.is_empty())
            .unwrap_or(false)
    }

    pub fn guest_token(&self) -> String {
        crate::links::StreamLink::parse(&self.share_url)
            .and_then(|l| l.guest_token)
            .unwrap_or_default()
    }

    pub fn base(&self) -> String {
        self.server_url.trim_end_matches('/').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACK_JSON: &str = r#"{"id":"11111111-1111-4111-8111-111111111111","title":"T","artist":"A","duration":12.5,"sourceURL":"https://example.com/a.mp3","streamURL":"https://cdn.example.com/a.mp3","thumbnailURL":"https://cdn.example.com/a.jpg","source":"Direct","isDirect":true,"addedAt":"2026-12-27T07:08:21.352Z"}"#;

    #[test]
    fn track_decodes_server_fixture() {
        let track: Track = serde_json::from_str(TRACK_JSON).unwrap();
        assert_eq!(track.id.to_string(), "11111111-1111-4111-8111-111111111111");
        assert_eq!(track.title, "T");
        assert_eq!(track.artist, "A");
        assert_eq!(track.duration, Some(12.5));
        assert_eq!(track.source_url, "https://example.com/a.mp3");
        assert_eq!(
            track.stream_url.as_deref(),
            Some("https://cdn.example.com/a.mp3")
        );
        assert_eq!(
            track.thumbnail_url.as_deref(),
            Some("https://cdn.example.com/a.jpg")
        );
        assert_eq!(track.source.as_deref(), Some("Direct"));
        assert!(track.is_direct);
        assert_eq!(
            track.added_at,
            iso_date::parse_date("2026-12-27T07:08:21.352Z").unwrap()
        );
    }

    #[test]
    fn track_encodes_exact_schema() {
        let track: Track = serde_json::from_str(TRACK_JSON).unwrap();
        let value: serde_json::Value = serde_json::to_value(&track).unwrap();
        let keys: std::collections::HashSet<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        let expected: std::collections::HashSet<&str> = [
            "id",
            "title",
            "artist",
            "duration",
            "sourceURL",
            "streamURL",
            "thumbnailURL",
            "source",
            "isDirect",
            "addedAt",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected);
        assert_eq!(value["addedAt"], "2026-12-27T07:08:21.352Z");
        assert_eq!(value["duration"], 12.5);
    }

    #[test]
    fn track_requires_source_url() {
        let broken = r#"{"id":"11111111-1111-4111-8111-111111111111","title":"T"}"#;
        assert!(serde_json::from_str::<Track>(broken).is_err());
    }

    #[test]
    fn track_tolerates_null_and_bad_ids() {
        let track: Track = serde_json::from_str(
            r#"{"id":"not-a-uuid","title":null,"artist":null,"sourceURL":"https://x/a.mp3","isDirect":null,"addedAt":null}"#,
        )
        .unwrap();
        assert!(!track.id.is_nil());
        assert_eq!(track.title, "");
        assert_eq!(track.artist, "");
        assert!(!track.is_direct);
    }

    #[test]
    fn room_public_tolerates_null_queue_and_missing_playback() {
        let room: RoomPublic = serde_json::from_str(
            r#"{"id":"AbCdEf012345","name":"Комната","queue":null,"tracks":null}"#,
        )
        .unwrap();
        assert_eq!(room.id, "AbCdEf012345");
        assert_eq!(room.name, "Комната");
        assert!(room.queue.is_empty());
        assert!(room.tracks.is_empty());
        assert!(room.collaborative);
        assert_eq!(room.playback, RoomPlayback::stopped());
    }

    #[test]
    fn room_public_full_payload() {
        let room: RoomPublic = serde_json::from_str(
            r#"{"id":"AbCdEf012345","name":"R","createdAt":"2026-12-27T07:08:21Z","collaborative":false,"tracks":[],"queue":["11111111-1111-4111-8111-111111111111"],"playback":{"status":"playing","position":4.5,"updatedAt":1766828901352,"repeat":true}}"#,
        )
        .unwrap();
        assert!(!room.collaborative);
        assert_eq!(room.queue.len(), 1);
        assert_eq!(room.playback.status, "playing");
        assert_eq!(room.playback.position, 4.5);
        assert_eq!(room.playback.updated_at_ms, 1_766_828_901_352);
        assert!(room.playback.repeat_one);
    }

    #[test]
    fn playback_uses_updated_at_on_the_wire() {
        let playback = RoomPlayback {
            track_id: Some("x".into()),
            status: "playing".into(),
            position: 1.0,
            updated_at_ms: 42,
            repeat_one: false,
            shuffle_order: Vec::new(),
        };
        let value = serde_json::to_value(&playback).unwrap();
        assert_eq!(value["updatedAt"], 42);
        assert!(value.get("updatedAtMs").is_none());
        assert_eq!(value["repeat"], false);
        let decoded: RoomPlayback = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.updated_at_ms, 42);
        assert_eq!(decoded.track_id.as_deref(), Some("x"));
    }

    #[test]
    fn playback_defaults_and_shuffle_roundtrip() {
        assert_eq!(
            serde_json::from_str::<RoomPlayback>("{}").unwrap(),
            RoomPlayback::stopped()
        );
        let raw = r#"{"trackID":"b","status":"playing","position":0,"updatedAt":1,"repeat":false,"shuffleOrder":["b","a","c"]}"#;
        let decoded: RoomPlayback = serde_json::from_str(raw).unwrap();
        assert_eq!(decoded.shuffle_order, vec!["b", "a", "c"]);
        let value = serde_json::to_value(&decoded).unwrap();
        assert_eq!(value["shuffleOrder"], serde_json::json!(["b", "a", "c"]));
        let plain = serde_json::to_value(RoomPlayback::stopped()).unwrap();
        assert!(plain.get("shuffleOrder").is_none());
    }

    #[test]
    fn stream_public_tolerates_missing_fields() {
        let stream: StreamPublic =
            serde_json::from_str(r#"{"id":"AbCdEf012345","name":"Эфир"}"#).unwrap();
        assert_eq!(stream.name, "Эфир");
        assert!(!stream.live);
        assert_eq!(stream.listeners, 0);
        assert!(stream.created_at.is_none());
    }

    #[test]
    fn chat_message_date_from_millis() {
        let message: StreamChatMessage = serde_json::from_str(
            r#"{"id":"m1","nick":"n","text":"привет","at":1766828901352,"host":true}"#,
        )
        .unwrap();
        assert_eq!(message.text, "привет");
        assert!((message.date().timestamp_millis() as i64 - 1_766_828_901_352).abs() < 5);
    }

    #[test]
    fn library_tolerates_null_collections() {
        let library: Library =
            serde_json::from_str(r#"{"version":1,"tracks":null,"playlists":null}"#).unwrap();
        assert!(library.tracks.is_empty());
        assert!(library.playlists.is_empty());
    }
}
