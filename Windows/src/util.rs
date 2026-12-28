//! Small shared helpers: time formatting, server address rules, canonical link
//! identity, local path recognition and playlist file names.

use std::path::{Path, PathBuf};

pub enum TimeFormat {}

impl TimeFormat {
    pub fn clock(seconds: f64) -> String {
        if !seconds.is_finite() || seconds < 0.0 {
            return "0:00".to_string();
        }
        let total = seconds.round() as i64;
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m}:{s:02}")
        }
    }

    pub fn total(seconds: f64) -> String {
        if !seconds.is_finite() || seconds <= 0.0 {
            return "0 мин".to_string();
        }
        let minutes = (seconds / 60.0).round() as i64;
        if minutes < 1 {
            return "меньше минуты".to_string();
        }
        if minutes >= 60 {
            let h = minutes / 60;
            let m = minutes % 60;
            if m == 0 {
                format!("{h} ч")
            } else {
                format!("{h} ч {m} мин")
            }
        } else {
            format!("{minutes} мин")
        }
    }

    pub fn tracks_meta(count: usize, duration: f64) -> String {
        format!(
            "{count} {} · {}",
            tracks_word(count as i64),
            Self::total(duration)
        )
    }

    pub fn chat_time(date: chrono::DateTime<chrono::Utc>) -> String {
        date.with_timezone(&chrono::Local)
            .format("%H:%M")
            .to_string()
    }
}

pub fn tracks_word(n: i64) -> &'static str {
    let mod10 = n % 10;
    let mod100 = n % 100;
    if mod10 == 1 && mod100 != 11 {
        "трек"
    } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
        "трека"
    } else {
        "треков"
    }
}

/// Rules for server addresses typed by the user. Plain HTTP is only accepted for
/// local endpoints (dev servers); anything reachable over the network must use
/// HTTPS so tokens and audio never travel in clear text.
pub enum ServerAddress {}

impl ServerAddress {
    pub fn is_local_host(raw_host: &str) -> bool {
        let host = raw_host
            .to_lowercase()
            .trim_matches(|c| c == '[' || c == ']')
            .to_string();
        if host.is_empty() {
            return false;
        }
        if host == "localhost" || host == "::1" {
            return true;
        }
        if host.ends_with(".local") {
            return true;
        }
        let parts: Vec<Option<u8>> = host.split('.').map(|p| p.parse::<u8>().ok()).collect();
        if parts.len() == 4 && parts.iter().all(|p| p.is_some()) {
            let a = parts[0].unwrap();
            let b = parts[1].unwrap();
            // Full 127.0.0.0/8 check instead of the `starts_with("127.")`
            // string prefix, which matched look-alike hosts like
            // `127.evil.com` (four numeric octets are required here).
            return matches!((a, b), (127, _) | (10, _) | (192, 168) | (172, 16..=31));
        }
        false
    }

    /// Normalizes a typed address into `scheme://host[:port]`. Returns None when
    /// the input is not usable or a non-local host asks for plain `http`.
    pub fn normalize_server(raw: &str) -> Option<String> {
        let mut text = raw.trim().to_string();
        if text.is_empty() {
            return None;
        }
        if !text.contains("://") {
            let host_part = text.split('/').next().unwrap_or(&text).to_string();
            let bare_host = host_part
                .split(':')
                .next()
                .unwrap_or(&host_part)
                .to_string();
            let local = Self::is_local_host(&bare_host) || host_part.starts_with("[::1]");
            text = format!("{}{}", if local { "http://" } else { "https://" }, text);
        }
        let parsed = url::Url::parse(&text).ok()?;
        let mut scheme = parsed.scheme().to_lowercase();
        if scheme == "ws" {
            scheme = "http".into()
        } else if scheme == "wss" {
            scheme = "https".into()
        }
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let host = parsed.host_str()?.to_string();
        if host.is_empty() {
            return None;
        }
        if scheme == "http" && !Self::is_local_host(&host) {
            return None;
        }
        let bare_host = host.trim_matches(|c| c == '[' || c == ']').to_string();
        let host_part = if bare_host.contains(':') {
            format!("[{bare_host}]")
        } else {
            bare_host
        };
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        Some(format!("{scheme}://{host_part}{port}"))
    }
}

/// Expands `~`, `file://` URLs and Windows drive / UNC paths into a filesystem path.
pub fn local_path_from_text(raw: &str) -> Option<PathBuf> {
    let text = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '\n' || c == '\r' || c == '\t')
        .to_string();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    if lower.starts_with("file://") {
        if let Ok(url) = url::Url::parse(&text) {
            if let Ok(path) = url.to_file_path() {
                return Some(path);
            }
        }
        let path = text["file://".len()..].to_string();
        if path.is_empty() {
            return None;
        }
        return Some(expand_path(&path));
    }
    if text == "~"
        || text.starts_with("~/")
        || text.starts_with("~\\")
        || text.starts_with("./")
        || text.starts_with(".\\")
        || text.starts_with("../")
        || text.starts_with("..\\")
        || is_windows_absolute(trim_path_prefix(&text))
        || text.starts_with('/')
    {
        return Some(expand_path(&text));
    }
    None
}

fn trim_path_prefix(text: &str) -> &str {
    text.strip_prefix("\\\\?\\").unwrap_or(text)
}

fn is_windows_absolute(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    text.starts_with("\\\\")
}

pub fn expand_path(raw: &str) -> PathBuf {
    let text = raw.trim();
    if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
        if let Some(home) = dirs::home_dir() {
            let rest = text[1..].trim_start_matches(['/', '\\']);
            return if rest.is_empty() {
                home
            } else {
                home.join(rest)
            };
        }
    }
    let path = PathBuf::from(text);
    if path.is_absolute() {
        return path;
    }
    if (text.starts_with("./")
        || text.starts_with(".\\")
        || text.starts_with("../")
        || text.starts_with("..\\"))
        && !text.starts_with("\\\\")
    {
        if let Ok(cwd) = std::env::current_dir() {
            return cwd.join(text);
        }
    }
    path
}

pub fn path_to_file_url(path: &Path) -> String {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match url::Url::from_file_path(&path) {
        Ok(url) => url.to_string(),
        Err(_) => format!("file:///{}", path.to_string_lossy().replace('\\', "/")),
    }
}

/// Normalized identity of a link used to avoid storing the same track twice.
/// Mirrors `LibraryPersistence.canonicalLinkKey` from the macOS client.
pub fn canonical_link_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(path) = local_path_from_text(trimmed) {
        let normalized = normalize_local_path(&path);
        return format!("file:{normalized}");
    }
    let Ok(mut url) = url::Url::parse(trimmed) else {
        return trimmed.to_lowercase();
    };
    let Some(host) = url.host_str().map(|h| h.to_lowercase()) else {
        return trimmed.to_lowercase();
    };
    let mut hostname = host;
    if let Some(rest) = hostname.strip_prefix("www.") {
        hostname = rest.to_string();
    }
    if matches!(
        hostname.as_str(),
        "vk.ru" | "m.vk.ru" | "m.vk.com" | "vkontakte.ru" | "m.vkontakte.ru"
    ) {
        hostname = "vk.com".into();
    }
    if hostname == "vk.com" {
        if let Some(id) = crate::services::vk::track_path_id(url.path()) {
            return format!("vk:audio{id}");
        }
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if let Some(id) = crate::services::vk::playlist_identity(url.path(), &pairs) {
            return format!("vk:playlist{id}");
        }
    }
    let path = url.path().to_string();
    if hostname == "youtu.be" {
        let id = path.trim_matches('/');
        if !id.is_empty() {
            return format!("youtube:{id}");
        }
    }
    if matches!(
        hostname.as_str(),
        "youtube.com" | "m.youtube.com" | "music.youtube.com"
    ) {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if let Some((_, v)) = pairs.iter().find(|(k, _)| k == "v") {
            if !v.is_empty() {
                return format!("youtube:{v}");
            }
        }
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() >= 2
            && matches!(parts[0], "shorts" | "embed" | "live")
            && !parts[1].is_empty()
        {
            return format!("youtube:{}", parts[1]);
        }
    }

    // Drop only well-known tracking parameters; other query parameters may be
    // required by CDNs, so they are preserved.
    let tracking = [
        "si",
        "utm_source",
        "utm_medium",
        "utm_campaign",
        "utm_term",
        "utm_content",
        "fbclid",
        "gclid",
        "ref",
    ];
    let items: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !tracking.contains(&k.to_lowercase().as_str()))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let _ = url.set_scheme(&url.scheme().to_lowercase());
    let _ = url.set_host(Some(&hostname));
    url.set_fragment(None);
    if items.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(
            &items
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}={}",
                        percent_encoding::utf8_percent_encode(
                            k,
                            percent_encoding::NON_ALPHANUMERIC
                        ),
                        percent_encoding::utf8_percent_encode(
                            v,
                            percent_encoding::NON_ALPHANUMERIC
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join("&"),
        ));
    }
    let mut normalized_path = url.path().to_string();
    while normalized_path.len() > 1 && normalized_path.ends_with('/') {
        normalized_path.pop();
    }
    url.set_path(&normalized_path);
    url.to_string()
}

pub fn normalize_local_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    // Windows paths are case-insensitive; normalize the drive letter only so the
    // rest of the user's casing is preserved in the library.
    if text.len() >= 2 && text.as_bytes()[1] == b':' {
        let mut chars: Vec<char> = text.chars().collect();
        if let Some(c) = chars.first_mut() {
            *c = c.to_ascii_lowercase();
        }
        text = chars.into_iter().collect();
    }
    text
}

pub fn link_input_items(raw: &str) -> Vec<String> {
    raw.split(['\n', '\r'])
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

pub fn export_file_name(base: &str) -> String {
    let cleaned: String = base
        .chars()
        .map(|c| if "/:\\?%*|\"<>".contains(c) { ' ' } else { c })
        .collect();
    let safe = cleaned.trim();
    let safe = if safe.is_empty() {
        "Плейлист"
    } else {
        safe
    };
    format!("SoundLink — {safe}.link")
}

pub fn fnv1a_hex(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Inserts hard line breaks into long unbreakable strings (URLs) so egui can
/// wrap them inside a fixed-width box.
pub fn chunk_text(text: &str, width: usize) -> String {
    if width == 0 {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + text.len() / width);
    for (index, ch) in text.chars().enumerate() {
        if index > 0 && index % width == 0 {
            out.push('\n');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_clock_formats() {
        assert_eq!(TimeFormat::clock(0.0), "0:00");
        assert_eq!(TimeFormat::clock(61.4), "1:01");
        assert_eq!(TimeFormat::clock(3661.0), "1:01:01");
        assert_eq!(TimeFormat::clock(-4.0), "0:00");
        assert_eq!(TimeFormat::clock(f64::NAN), "0:00");
    }

    #[test]
    fn total_durations() {
        assert_eq!(TimeFormat::total(0.0), "0 мин");
        assert_eq!(TimeFormat::total(20.0), "меньше минуты");
        assert_eq!(TimeFormat::total(600.0), "10 мин");
        assert_eq!(TimeFormat::total(3600.0), "1 ч");
        assert_eq!(TimeFormat::total(3900.0), "1 ч 5 мин");
    }

    #[test]
    fn tracks_meta_pluralizes() {
        assert_eq!(TimeFormat::tracks_meta(1, 60.0), "1 трек · 1 мин");
        assert_eq!(TimeFormat::tracks_meta(2, 60.0), "2 трека · 1 мин");
        assert_eq!(TimeFormat::tracks_meta(5, 60.0), "5 треков · 1 мин");
        assert_eq!(TimeFormat::tracks_meta(11, 60.0), "11 треков · 1 мин");
        assert_eq!(TimeFormat::tracks_meta(21, 60.0), "21 трек · 1 мин");
    }

    #[test]
    fn server_addresses() {
        assert_eq!(
            ServerAddress::normalize_server("127.0.0.1:8090").as_deref(),
            Some("http://127.0.0.1:8090")
        );
        assert_eq!(
            ServerAddress::normalize_server("https://soundlink.example.com/").as_deref(),
            Some("https://soundlink.example.com")
        );
        assert_eq!(ServerAddress::normalize_server("http://example.com"), None);
        assert_eq!(
            ServerAddress::normalize_server("example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            ServerAddress::normalize_server("ws://localhost:8090").as_deref(),
            Some("http://localhost:8090")
        );
        assert_eq!(ServerAddress::normalize_server("ftp://host"), None);
    }

    #[test]
    fn local_host_detection() {
        // localhost / IPv6 loopback / mDNS / private IPv4 stay local.
        assert!(ServerAddress::is_local_host("localhost"));
        assert!(ServerAddress::is_local_host("::1"));
        assert!(ServerAddress::is_local_host("nas.local"));
        assert!(ServerAddress::is_local_host("10.1.2.3"));
        assert!(ServerAddress::is_local_host("192.168.0.9"));
        assert!(ServerAddress::is_local_host("172.16.0.1"));
        assert!(ServerAddress::is_local_host("172.31.255.255"));
        // Full 127.0.0.0/8 range, not just 127.0.0.1.
        assert!(ServerAddress::is_local_host("127.0.0.1"));
        assert!(ServerAddress::is_local_host("127.5.6.7"));
        assert!(ServerAddress::is_local_host("127.255.255.254"));
        // Look-alikes: a domain starting with "127." or a malformed quad is
        // NOT loopback, and must not unlock plain http.
        assert!(!ServerAddress::is_local_host("127.evil.com"));
        assert!(!ServerAddress::is_local_host("127.1"));
        assert!(!ServerAddress::is_local_host("127.0.0.256"));
        assert!(!ServerAddress::is_local_host("127001"));
        assert!(!ServerAddress::is_local_host("evil.com"));
        assert!(!ServerAddress::is_local_host("172.32.0.1"));
        // Ports/brackets from url hosts are stripped as before.
        assert!(ServerAddress::is_local_host("[::1]"));
        assert!(!ServerAddress::is_local_host(""));
    }

    #[test]
    fn canonical_links_normalize() {
        assert_eq!(
            canonical_link_key("https://www.youtube.com/watch?v=abc&si=tracking"),
            "youtube:abc"
        );
        assert_eq!(canonical_link_key("https://youtu.be/abc/"), "youtube:abc");
        assert_eq!(
            canonical_link_key("https://m.youtube.com/shorts/abc?feature=share"),
            "youtube:abc"
        );
        assert_eq!(
            canonical_link_key("https://vk.ru/audio-1_2_abc"),
            "vk:audio-1_2"
        );
        assert_eq!(
            canonical_link_key("https://vk.com/music/playlist/-1_2_abc"),
            "vk:playlist-1_2"
        );
        assert_eq!(
            canonical_link_key("https://Example.com/a/?utm_source=x&b=1#frag"),
            "https://example.com/a?b=1"
        );
    }

    #[test]
    fn link_input_splits_lines() {
        assert_eq!(
            link_input_items(" https://a\n\n  https://b \r\n"),
            vec!["https://a".to_string(), "https://b".to_string()]
        );
    }

    #[test]
    fn export_names_are_sanitized() {
        assert_eq!(export_file_name("a/b:c"), "SoundLink — a b c.link");
        assert_eq!(export_file_name("   "), "SoundLink — Плейлист.link");
    }
}
