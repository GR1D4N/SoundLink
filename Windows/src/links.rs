//! Invite links for rooms and live streams:
//! `https://host/r/<roomID>#<guestToken>`, `https://host/s/<streamID>#<token>`,
//! the universal `/j/<id>` form and `soundlink://join?server=…&path=…&token=…`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomLink {
    pub server_url: String,
    pub room_id: String,
    pub guest_token: Option<String>,
}

impl RoomLink {
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        if text.is_empty() {
            return None;
        }

        if text.starts_with("soundlink://") {
            let url = url::Url::parse(text).ok()?;
            if url.host_str() != Some("join") {
                return None;
            }
            let mut server = None;
            let mut path = None;
            let mut token = None;
            for (k, v) in url.query_pairs() {
                match k.as_ref() {
                    "server" => server = Some(v.to_string()),
                    "path" => path = Some(v.to_string()),
                    "token" => token = Some(v.to_string()),
                    _ => {}
                }
            }
            let server = server?;
            let path = path?;
            let mut base = url::Url::parse(&server).ok()?;
            let host = base.host_str()?.to_string();
            let mut scheme = base.scheme().to_lowercase();
            if scheme == "ws" {
                scheme = "http".into();
            } else if scheme == "wss" {
                scheme = "https".into();
            }
            base.set_scheme(&scheme).ok()?;
            let segments: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            // Explicit room marker only: no guessing from a bare last segment.
            if !segments.iter().any(|s| *s == "r" || *s == "rooms") {
                return None;
            }
            let room_id = segments.last()?.to_string();
            if !is_room_id(&room_id) {
                return None;
            }
            let port = base.port().map(|p| format!(":{p}")).unwrap_or_default();
            let server_url = format!("{scheme}://{host}{port}");
            return Some(Self {
                server_url,
                room_id,
                guest_token: token.filter(|t| !t.is_empty()),
            });
        }

        let url = url::Url::parse(text).ok()?;
        let scheme = url.scheme().to_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let host = url.host_str()?.to_string();

        let mut token: Option<String> = None;
        if let Some(fragment) = url.fragment().and_then(non_empty) {
            token = Some(fragment_token(&fragment));
        }
        if token.is_none() {
            token = url
                .query_pairs()
                .find(|(k, _)| k == "token")
                .map(|(_, v)| v.to_string())
                .filter(|t| !t.is_empty());
        }

        let segments: Vec<String> = url
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).map(|p| p.to_string()).collect())
            .unwrap_or_default();
        // Only explicit room forms: a `r` or `rooms` segment followed by the id
        // (covers `/r/<id>`, `/rooms/<id>` and `/api/v1/rooms/<id>`). The old
        // "12-char last segment" heuristic misfired on plain track/page URLs
        // like `https://site.com/x/AbCdEf012345` and blocked their import.
        // Universal `/j/` links are resolved by `StreamLink` (universal=true).
        let room_id = if let Some(idx) = segments.iter().position(|s| s == "r") {
            segments.get(idx + 1)?.clone()
        } else if let Some(idx) = segments.iter().position(|s| s == "rooms") {
            segments.get(idx + 1)?.clone()
        } else {
            return None;
        };
        if !is_room_id(&room_id) {
            return None;
        }
        let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        Some(Self {
            server_url: format!("{scheme}://{host}{port}"),
            room_id,
            guest_token: token.filter(|t| !t.is_empty()),
        })
    }

    pub fn base_url(&self) -> String {
        self.server_url.trim_end_matches('/').to_string()
    }

    /// True when the invite points at a plain-HTTP server (dev / LAN endpoints).
    /// This is only an exported predicate: the HTTPS enforcement rule lives in
    /// the app layer (submit_input routing), which decides whether to accept it.
    pub fn server_is_plain_http(&self) -> bool {
        self.server_url.starts_with("http://")
    }

    pub fn share_url(&self) -> String {
        match self.guest_token.as_deref().and_then(non_empty) {
            Some(token) => format!("{}/r/{}#{}", self.base_url(), self.room_id, token),
            None => format!("{}/r/{}", self.base_url(), self.room_id),
        }
    }

    pub fn looks_like_room_link(raw: &str) -> bool {
        Self::parse(raw).is_some()
    }

    /// Round-trip helper for `share_url`; currently exercised only by tests.
    #[allow(dead_code)]
    pub fn guest_token_from_share(share: &str) -> Option<String> {
        Self::parse(share).and_then(|l| l.guest_token)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamLink {
    pub server_url: String,
    pub stream_id: String,
    pub guest_token: Option<String>,
    /// True for the universal `/j/<id>` form, which the server may resolve to
    /// either a live stream or a room.
    pub universal: bool,
}

impl StreamLink {
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        if text.is_empty() {
            return None;
        }

        if text.starts_with("soundlink://") {
            let url = url::Url::parse(text).ok()?;
            if url.host_str() != Some("join") {
                return None;
            }
            let mut server = None;
            let mut path = None;
            let mut token = None;
            for (k, v) in url.query_pairs() {
                match k.as_ref() {
                    "server" => server = Some(v.to_string()),
                    "path" => path = Some(v.to_string()),
                    "token" => token = Some(v.to_string()),
                    _ => {}
                }
            }
            let server = server?;
            let path = path?;
            let segments: Vec<String> = path
                .split('/')
                .filter(|p| !p.is_empty())
                .map(|p| p.to_string())
                .collect();
            let universal = segments.iter().any(|s| s == "j");
            if !universal && !segments.iter().any(|s| s == "s") {
                return None;
            }
            let base = url::Url::parse(&server).ok()?;
            let host = base.host_str()?.to_string();
            let scheme = match base.scheme().to_lowercase().as_str() {
                "ws" => "http".to_string(),
                "wss" => "https".to_string(),
                other => other.to_string(),
            };
            let stream_id = segments.last()?.to_string();
            if !is_stream_id(&stream_id) {
                return None;
            }
            let port = base.port().map(|p| format!(":{p}")).unwrap_or_default();
            return Some(Self {
                server_url: format!("{scheme}://{host}{port}"),
                stream_id,
                guest_token: token.filter(|t| !t.is_empty()),
                universal,
            });
        }

        let url = url::Url::parse(text).ok()?;
        let scheme = url.scheme().to_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let host = url.host_str()?.to_string();

        let mut token = url.fragment().and_then(non_empty).map(|s| s.to_string());
        if token.is_none() {
            token = url
                .query_pairs()
                .find(|(k, _)| k == "token")
                .map(|(_, v)| v.to_string())
                .filter(|t| !t.is_empty());
        }

        let segments: Vec<String> = url
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).map(|p| p.to_string()).collect())
            .unwrap_or_default();
        let universal = segments.iter().any(|s| s == "j");
        let stream_id = if let Some(idx) = segments.iter().position(|s| s == "s" || s == "j") {
            segments.get(idx + 1)?.clone()
        } else if let Some(idx) = segments.iter().position(|s| s == "streams") {
            segments.get(idx + 1)?.clone()
        } else {
            return None;
        };
        if !is_stream_id(&stream_id) {
            return None;
        }
        let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        Some(Self {
            server_url: format!("{scheme}://{host}{port}"),
            stream_id,
            guest_token: token,
            universal,
        })
    }

    pub fn base_url(&self) -> String {
        self.server_url.trim_end_matches('/').to_string()
    }

    /// Same predicate as `RoomLink::server_is_plain_http`, exported for the app
    /// layer; enforcement of the HTTPS rule is not done here.
    pub fn server_is_plain_http(&self) -> bool {
        self.server_url.starts_with("http://")
    }

    pub fn share_url(&self) -> String {
        match self.guest_token.as_deref().and_then(non_empty) {
            Some(token) => format!("{}/s/{}#{}", self.base_url(), self.stream_id, token),
            None => format!("{}/s/{}", self.base_url(), self.stream_id),
        }
    }
}

pub fn is_room_id(text: &str) -> bool {
    is_share_id(text)
}

/// Guest token stored in a URL fragment. Legacy invites used a query-like
/// `#g=<guest>[&h=<host>...`] form: only a `g=` pair at the start of the
/// fragment or right after `&` triggers query parsing. Every other fragment —
/// including base64 tokens with `=` padding such as `abc123==` or values that
/// merely contain `=` — is returned verbatim, so tokens are never truncated.
fn fragment_token(fragment: &str) -> String {
    let legacy = fragment.split('&').any(|pair| pair.starts_with("g="));
    if legacy {
        if let Ok(parsed) = url::Url::parse(&format!("http://x/?{fragment}")) {
            if let Some(value) = parsed
                .query_pairs()
                .find(|(k, _)| k == "g")
                .map(|(_, v)| v.to_string())
                .filter(|v| !v.is_empty())
            {
                return value;
            }
        }
    }
    fragment.to_string()
}

pub fn is_stream_id(text: &str) -> bool {
    is_share_id(text)
}

fn is_share_id(text: &str) -> bool {
    text.len() == 12 && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn non_empty(text: &str) -> Option<String> {
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_room_invites() {
        let link = RoomLink::parse("https://snd.example.com/r/kR7f2Qa9Lp3m#token123").unwrap();
        assert_eq!(link.server_url, "https://snd.example.com");
        assert_eq!(link.room_id, "kR7f2Qa9Lp3m");
        assert_eq!(link.guest_token.as_deref(), Some("token123"));
        assert_eq!(
            link.share_url(),
            "https://snd.example.com/r/kR7f2Qa9Lp3m#token123"
        );
    }

    #[test]
    fn parses_room_api_and_query_forms() {
        let link =
            RoomLink::parse("http://127.0.0.1:8090/api/v1/rooms/kR7f2Qa9Lp3m?token=abc").unwrap();
        assert_eq!(link.room_id, "kR7f2Qa9Lp3m");
        assert_eq!(link.guest_token.as_deref(), Some("abc"));
        assert_eq!(link.server_url, "http://127.0.0.1:8090");
    }

    #[test]
    fn parses_legacy_fragment() {
        let link = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m#g=guest123&h=host123").unwrap();
        assert_eq!(link.guest_token.as_deref(), Some("guest123"));
    }

    #[test]
    fn rejects_short_ids() {
        assert!(RoomLink::parse("https://host/r/short#x").is_none());
    }

    #[test]
    fn rejects_bare_last_segment_guessing() {
        // A plain track/page URL whose final segment happens to be 12
        // alphanumerics must NOT be treated as a room invite.
        assert_eq!(
            RoomLink::parse("https://cdn.example.com/a/AbCdEf012345"),
            None
        );
        assert_eq!(
            RoomLink::parse("https://cdn.example.com/AbCdEf012345"),
            None
        );
        // Universal /j/ is a StreamLink concern (universal=true), not a room.
        assert!(RoomLink::parse("https://host/j/kR7f2Qa9Lp3m").is_none());
    }

    #[test]
    fn accepts_only_explicit_room_segments() {
        let link = RoomLink::parse("https://host/r/AbCdEf012345").unwrap();
        assert_eq!(link.room_id, "AbCdEf012345");
        let link = RoomLink::parse("https://host/rooms/AbCdEf012345").unwrap();
        assert_eq!(link.room_id, "AbCdEf012345");
        let link = RoomLink::parse("https://host/guide/rooms/AbCdEf012345").unwrap();
        assert_eq!(link.room_id, "AbCdEf012345");
        assert!(RoomLink::parse("https://host/rooms/short").is_none());
    }

    #[test]
    fn deep_link_requires_room_marker_in_path() {
        // /r/ keeps working (see parses_deep_link); /rooms/ and api forms too.
        let link = RoomLink::parse(
            "soundlink://join?server=https%3A%2F%2Fhost.example&path=%2Fapi%2Fv1%2Frooms%2FkR7f2Qa9Lp3m",
        )
        .unwrap();
        assert_eq!(link.room_id, "kR7f2Qa9Lp3m");
        // Stream paths and marker-less paths are not rooms, even with a valid id.
        assert!(RoomLink::parse(
            "soundlink://join?server=https%3A%2F%2Fhost.example&path=%2Fs%2FkR7f2Qa9Lp3m"
        )
        .is_none());
        assert!(RoomLink::parse(
            "soundlink://join?server=https%3A%2F%2Fhost.example&path=%2Fdownload%2FkR7f2Qa9Lp3m"
        )
        .is_none());
    }

    #[test]
    fn keeps_equals_in_plain_fragment_tokens() {
        // Base64 padding must survive round-trip (SavedRoom::guest_token
        // re-parses share_url, so a truncating fragment broke rejoin tokens).
        let link = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m#abc123==").unwrap();
        assert_eq!(link.guest_token.as_deref(), Some("abc123=="));
        let link = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m#token=x").unwrap();
        assert_eq!(link.guest_token.as_deref(), Some("token=x"));
        let link = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m#AbCdEf==GhIjKl==").unwrap();
        assert_eq!(link.guest_token.as_deref(), Some("AbCdEf==GhIjKl=="));
        assert_eq!(
            link.share_url(),
            "https://host/r/kR7f2Qa9Lp3m#AbCdEf==GhIjKl=="
        );
        assert_eq!(
            RoomLink::guest_token_from_share(&link.share_url()).as_deref(),
            Some("AbCdEf==GhIjKl==")
        );
    }

    #[test]
    fn legacy_fragment_pair_after_ampersand() {
        let link = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m#h=host123&g=guest123").unwrap();
        assert_eq!(link.guest_token.as_deref(), Some("guest123"));
        // `g=` only as a substring does not trigger the legacy form.
        let link = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m#xg=5").unwrap();
        assert_eq!(link.guest_token.as_deref(), Some("xg=5"));
    }

    #[test]
    fn plain_http_predicate() {
        let http = RoomLink::parse("http://127.0.0.1:8090/r/kR7f2Qa9Lp3m").unwrap();
        assert!(http.server_is_plain_http());
        let https = RoomLink::parse("https://host/r/kR7f2Qa9Lp3m").unwrap();
        assert!(!https.server_is_plain_http());
        let http = StreamLink::parse("http://127.0.0.1:8090/s/kR7f2Qa9Lp3m").unwrap();
        assert!(http.server_is_plain_http());
        let deep = RoomLink::parse(
            "soundlink://join?server=ws%3A%2F%2Fhost.example%3A8090&path=%2Fr%2FkR7f2Qa9Lp3m",
        )
        .unwrap();
        assert!(deep.server_is_plain_http());
    }

    #[test]
    fn parses_deep_link() {
        let link = RoomLink::parse(
            "soundlink://join?server=https%3A%2F%2Fhost.example&path=%2Fr%2FkR7f2Qa9Lp3m&token=tok",
        )
        .unwrap();
        assert_eq!(link.server_url, "https://host.example");
        assert_eq!(link.room_id, "kR7f2Qa9Lp3m");
        assert_eq!(link.guest_token.as_deref(), Some("tok"));
    }

    #[test]
    fn parses_stream_and_universal_links() {
        let stream = StreamLink::parse("https://host/s/kR7f2Qa9Lp3m#tok").unwrap();
        assert_eq!(stream.stream_id, "kR7f2Qa9Lp3m");
        assert!(!stream.universal);
        assert_eq!(stream.share_url(), "https://host/s/kR7f2Qa9Lp3m#tok");
        let universal = StreamLink::parse("https://host/j/kR7f2Qa9Lp3m#tok").unwrap();
        assert!(universal.universal);
        assert_eq!(universal.stream_id, "kR7f2Qa9Lp3m");
        assert!(StreamLink::parse("https://host/r/kR7f2Qa9Lp3m#tok").is_none());
    }

    #[test]
    fn parses_stream_api_and_deep_links() {
        let api = StreamLink::parse("http://127.0.0.1:8090/api/v1/streams/kR7f2Qa9Lp3m?token=abc")
            .unwrap();
        assert_eq!(api.server_url, "http://127.0.0.1:8090");
        assert_eq!(api.stream_id, "kR7f2Qa9Lp3m");
        assert_eq!(api.guest_token.as_deref(), Some("abc"));
        let deep = StreamLink::parse(
            "soundlink://join?server=wss%3A%2F%2Fhost.example&path=%2Fs%2FkR7f2Qa9Lp3m&token=tok",
        )
        .unwrap();
        assert_eq!(deep.server_url, "https://host.example");
        assert_eq!(deep.guest_token.as_deref(), Some("tok"));
        let universal = StreamLink::parse(
            "soundlink://join?server=https%3A%2F%2Fhost.example%3A8443&path=%2Fj%2FkR7f2Qa9Lp3m",
        )
        .unwrap();
        assert!(universal.universal);
        assert_eq!(universal.server_url, "https://host.example:8443");
    }

    #[test]
    fn rejects_bad_stream_ids() {
        assert!(StreamLink::parse("https://host.example/s/AbCdEf01234").is_none());
        assert!(StreamLink::parse("https://host.example/s/AbCdEf-12345").is_none());
        assert!(StreamLink::parse("https://host.example/r/kR7f2Qa9Lp3m").is_none());
        assert!(StreamLink::parse("ftp://host.example/s/kR7f2Qa9Lp3m").is_none());
    }
}
