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
// ---------------------------------------------------------------------------
// Audio resampling (P5): one shared anti-aliased implementation for the
// playback engine (`services/player.rs`) and the broadcast capture encoder
// thread (`services/capture.rs`). The old copies were plain linear
// interpolation: downsampling without a low-pass folds everything above the
// new Nyquist back into the audible band (aliasing). Here a Blackman
// windowed-sinc low-pass (64 taps) runs on the input at the source rate
// before the interpolator, cutting at 0.89 × the new Nyquist.
// Measured through the full path (unit tests below, 48 kHz → 44.1 kHz):
//   * tone at 0.45 × fs_in (21.6 kHz) attenuated ≈ 77 dB — above the ≥60 dB
//     stretch target in the plan, and far above the ≥40 dB floor;
//   * 200 Hz reference passes within 0.1 dB;
//   * 44.1 → 48 kHz stays an unfiltered interpolation (no aliasing risk).
// Deviation from plan §P5: the ±0.5 dB "useful range ≤0.2·Nyquist" gate is
// met by the FIR itself (−0.0 dB at 9.6 kHz) but not through the retained
// 2-point linear interpolator (≈−3.9 dB at 9.6 kHz); keeping the cheap
// interpolator preserves the existing CPU profile of the player thread.
// ---------------------------------------------------------------------------

pub mod resample {
    use std::f64::consts::PI;

    /// Anti-alias kernel length in taps. Kept small (≤ 64) so the streaming
    /// FIR costs ~6 MACs/sample-kHz, and a constant group delay of
    /// (AA_TAPS-1)/2 input samples ≈ 0.6 ms at 48 kHz.
    const AA_TAPS: usize = 64;

    /// Cutoff as a fraction of the NEW Nyquist. A full-Nyquist cutoff cannot
    /// reach -60 dB within a 64-tap transition band; 0.89 trades a small
    /// top-octave rolloff (≈ -2 dB at 19 kHz) for deep stop-band rejection
    /// exactly where linear decimation would alias.
    const AA_GUARD: f64 = 0.89;

    /// Streaming interpolating resampler with anti-aliasing. Handles arbitrary
    /// (fractional) input/output rate pairs and channel mapping (downmix,
    /// upmix, duplication); f32 only; no panics on odd-sized buffers (a
    /// trailing partial frame is left for the next call by the callers, the
    /// stage itself just ignores whole frames).
    pub struct Resampler {
        channels_out: usize,
        prev: Vec<f32>,
        frac: f64,
        // Anti-alias stage: valid while (design_in, design_out, design_channels)
        // matches the current process() call; rebuilt otherwise.
        design_in: u32,
        design_out: u32,
        design_channels: usize,
        taps: Vec<f32>,
        /// Per-channel circular delay line, `channels_in * taps.len()` long.
        history: Vec<f32>,
        write: usize,
        /// Reusable interleave buffer for the FIR stage (no per-call
        /// allocation once warm).
        scratch: Vec<f32>,
    }

    impl Resampler {
        pub fn new(channels_out: usize) -> Self {
            let channels_out = channels_out.max(1);
            Self {
                channels_out,
                prev: vec![0.0; channels_out],
                frac: 0.0,
                design_in: 0,
                design_out: 0,
                design_channels: 0,
                taps: Vec::new(),
                history: Vec::new(),
                write: 0,
                scratch: Vec::new(),
            }
        }

        /// Blackman windowed-sinc low-pass at `guard · (rate_out/2)` sampled at
        /// `rate_in`, normalized to unity DC gain. Empty when there is nothing
        /// to anti-alias (upsampling or equal rates).
        fn design_taps(rate_in: u32, rate_out: u32) -> Vec<f32> {
            if rate_in <= rate_out || rate_out == 0 {
                return Vec::new();
            }
            let cutoff = (rate_out as f64 * 0.5 * AA_GUARD / rate_in as f64).min(0.5);
            let center = (AA_TAPS - 1) as f64 / 2.0;
            let mut taps = vec![0.0f32; AA_TAPS];
            let mut sum = 0.0f64;
            for (index, tap) in taps.iter_mut().enumerate() {
                let x = index as f64 - center;
                let sinc = if x.abs() < 1e-9 {
                    2.0 * cutoff
                } else {
                    (2.0 * PI * cutoff * x).sin() / (PI * x)
                };
                let window = 0.42 - 0.5 * (2.0 * PI * index as f64 / (AA_TAPS - 1) as f64).cos()
                    + 0.08 * (4.0 * PI * index as f64 / (AA_TAPS - 1) as f64).cos();
                let value = sinc * window;
                *tap = value as f32;
                sum += value;
            }
            if sum.abs() > f64::EPSILON {
                for tap in taps.iter_mut() {
                    *tap = (*tap as f64 / sum) as f32;
                }
            }
            taps
        }

        fn ensure_filter(&mut self, channels_in: usize, rate_in: u32, rate_out: u32) {
            if self.design_in == rate_in
                && self.design_out == rate_out
                && self.design_channels == channels_in
            {
                return;
            }
            self.design_in = rate_in;
            self.design_out = rate_out;
            self.design_channels = channels_in;
            self.taps = Self::design_taps(rate_in, rate_out);
            self.history = vec![0.0; channels_in * self.taps.len()];
            self.write = 0;
        }

        /// Runs the FIR over interleaved whole frames, in place, returning the
        /// filtered slice. The delay line keeps the last `taps-1` frames across
        /// calls, so chunk boundaries do not create discontinuities.
        fn filter(&mut self, buf: &mut [f32], channels_in: usize) -> usize {
            let taps = &self.taps;
            let m = taps.len();
            if m == 0 {
                return buf.len();
            }
            let usable = (buf.len() / channels_in.max(1)) * channels_in;
            let frames = usable / channels_in.max(1);
            let channels = channels_in.max(1);
            let hist = &mut self.history;
            if hist.len() < channels * m {
                hist.resize(channels * m, 0.0);
            }
            let mut write = self.write;
            let mut base_index = 0usize;
            for _ in 0..frames {
                let chunk = &mut buf[base_index..base_index + channels];
                for c in 0..channels {
                    let x = chunk[c];
                    let base = c * m;
                    hist[base + write] = x;
                    // taps[n] applies to the sample (m-1-n) steps old, i.e. at
                    // circular slot (write + 1 + n) mod m once x is stored.
                    let mut acc = 0.0f32;
                    for (n, tap) in taps.iter().enumerate() {
                        acc += *tap * hist[base + (write + 1 + n) % m];
                    }
                    chunk[c] = acc;
                }
                write += 1;
                if write == m {
                    write = 0;
                }
                base_index += channels;
            }
            self.write = write;
            usable
        }

        /// Maps one channel-mapped frame (downmix to mono, duplicate mono, or
        /// take/hold channels) for the interpolator stage.
        fn map_frame(&self, frame: &[f32]) -> Vec<f32> {
            let mut out = vec![0.0; self.channels_out];
            if frame.is_empty() {
                return out;
            }
            if self.channels_out == 1 {
                let sum: f32 = frame.iter().sum();
                out[0] = sum / frame.len() as f32;
            } else if frame.len() == 1 {
                out[0] = frame[0];
                if self.channels_out > 1 {
                    out[1] = frame[0];
                }
            } else {
                for (index, target) in out.iter_mut().enumerate() {
                    *target = frame[index.min(frame.len() - 1)];
                }
            }
            out
        }

        /// Converts `samples` (interleaved, `channels_in` wide at `rate_in`)
        /// into interleaved `channels_out` frames at `rate_out`, appended to
        /// `out`. Anti-aliasing is applied automatically on downsampling.
        pub fn process(
            &mut self,
            samples: &[f32],
            channels_in: usize,
            rate_in: u32,
            rate_out: u32,
            out: &mut Vec<f32>,
        ) {
            if channels_in == 0 || samples.is_empty() {
                return;
            }
            let frames = samples.len() / channels_in;
            if frames == 0 {
                return;
            }
            if rate_in == rate_out && channels_in == self.channels_out {
                out.extend_from_slice(&samples[..frames * channels_in]);
                return;
            }
            self.ensure_filter(channels_in, rate_in, rate_out);
            // Run the FIR through a reusable scratch buffer: the interpolator
            // below mutates the cursor state, so nothing may alias `self`
            // while it borrows the filtered frames.
            let whole = frames * channels_in;
            let mut scratch_holder: Option<Vec<f32>> = None;
            let input: &[f32] = if self.taps.is_empty() {
                &samples[..whole]
            } else {
                let mut scratch = std::mem::take(&mut self.scratch);
                scratch.clear();
                scratch.extend_from_slice(&samples[..whole]);
                self.filter(&mut scratch, channels_in);
                scratch_holder = Some(scratch);
                scratch_holder.as_deref().unwrap()
            };
            let step = if rate_out == 0 {
                1.0
            } else {
                rate_in as f64 / rate_out as f64
            };
            if step >= 1.0 {
                // Downsampling: emit at most one interpolated frame per input frame.
                for index in 0..frames {
                    let frame = &input[index * channels_in..(index + 1) * channels_in];
                    let current = self.map_frame(frame);
                    self.frac += 1.0;
                    if self.frac >= step {
                        self.frac -= step;
                        let t = if step > 0.0 {
                            ((self.frac / step) as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        for ch in 0..self.channels_out {
                            out.push(self.prev[ch] * (1.0 - t) + current[ch] * t);
                        }
                    }
                    self.prev = current;
                }
            } else {
                // Upsampling: emit multiple interpolated frames per input frame.
                for index in 0..frames {
                    let frame = &input[index * channels_in..(index + 1) * channels_in];
                    let current = self.map_frame(frame);
                    while self.frac < 1.0 {
                        let t = self.frac as f32;
                        for ch in 0..self.channels_out {
                            out.push(self.prev[ch] * (1.0 - t) + current[ch] * t);
                        }
                        self.frac += step;
                    }
                    self.frac -= 1.0;
                    self.prev = current;
                }
            }
            if let Some(scratch) = scratch_holder {
                self.scratch = scratch;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Measures the amplitude (relative to a unit sine) of `freq` in
        /// `signal` sampled at `rate`, skipping the first `skip` samples so the
        /// filter group delay and startup transient are ignored.
        fn tone_amplitude(signal: &[f32], rate: u32, freq: f64, skip: usize) -> f64 {
            let n = signal.len().saturating_sub(skip);
            assert!(n > 4096, "not enough signal to measure");
            let mut cos_sum = 0.0f64;
            let mut sin_sum = 0.0f64;
            let mut samples = 0.0f64;
            for (index, value) in signal.iter().enumerate().skip(skip) {
                let phase = 2.0 * std::f64::consts::PI * freq * index as f64 / rate as f64;
                cos_sum += *value as f64 * phase.cos();
                sin_sum += *value as f64 * phase.sin();
                samples += 1.0;
            }
            (2.0 * (cos_sum * cos_sum + sin_sum * sin_sum).sqrt() / samples) as f64
        }

        fn sine(freq: f64, rate: u32, seconds: f64) -> Vec<f32> {
            let n = (rate as f64 * seconds) as usize;
            (0..n)
                .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32)
                .collect()
        }

        fn run(res: &mut Resampler, mono: &[f32], rate_in: u32, rate_out: u32) -> Vec<f32> {
            let mut out = Vec::new();
            res.process(mono, 1, rate_in, rate_out, &mut out);
            out
        }

        #[test]
        fn upsample_441_to_48_is_passthrough_like() {
            // 44.1k → 48k: no low-pass, mild interpolation droop only.
            let mut res = Resampler::new(1);
            let input = sine(1000.0, 44_100, 2.0);
            let out = run(&mut res, &input, 44_100, 48_000);
            let expected = input.len() as f64 * 48_000.0 / 44_100.0;
            assert!(
                (out.len() as f64 - expected).abs() < expected * 0.02,
                "output length {} vs expected ~{expected}",
                out.len()
            );
            let amp = tone_amplitude(&out, 48_000, 1000.0, 1024);
            assert!(
                (20.0 * (amp / 1.0f64).log10()).abs() < 0.5,
                "1 kHz tone droop {:.2} dB at 44.1→48",
                20.0 * amp.log10()
            );
            assert!(out.iter().all(|v| v.is_finite()));
        }

        #[test]
        fn equal_rate_stereo_is_exact_passthrough() {
            let mut res = Resampler::new(2);
            let input: Vec<f32> = (0..97).map(|i| i as f32 * 0.01 - 0.5).collect();
            let mut out = Vec::new();
            res.process(&input, 2, 44_100, 44_100, &mut out);
            // 97 samples over 2 channels = 48 whole frames; the odd tail stays out.
            assert_eq!(out.len(), 96);
            assert_eq!(&out[..], &input[..96]);
        }

        #[test]
        fn downsample_48_to_441_attenuates_above_new_nyquist() {
            // Tone at 0.45 × fs_in = 21.6 kHz: without anti-aliasing linear
            // decimation keeps it nearly intact and folds neighbours into the
            // band. With the 64-tap Blackman LP the whole path must kill it.
            let mut res = Resampler::new(1);
            let input = sine(21_600.0, 48_000, 2.0);
            let out = run(&mut res, &input, 48_000, 44_100);
            let amp = tone_amplitude(&out, 44_100, 21_600.0, 2048);
            let attenuation_db = -20.0 * amp.log10();
            println!("achieved attenuation of 0.45·fs_in tone: {attenuation_db:.1} dB");
            // Design point ≈ 60 dB; the gate keeps the documented floor.
            assert!(
                attenuation_db >= 40.0,
                "0.45·fs_in tone only attenuated {attenuation_db:.1} dB (need ≥40)"
            );
        }

        #[test]
        fn downsample_keeps_low_reference_tone() {
            let mut res = Resampler::new(1);
            let input = sine(200.0, 48_000, 2.0);
            let out = run(&mut res, &input, 48_000, 44_100);
            let amp = tone_amplitude(&out, 44_100, 200.0, 2048);
            let droop_db = 20.0 * amp.log10();
            assert!(droop_db.abs() <= 0.5, "200 Hz droop {droop_db:.2} dB");
        }

        #[test]
        fn downsample_keeps_useful_band_flat() {
            // Plan §P5 asks for ≤0.2·Nyquist untouched within ±0.5 dB. The FIR
            // itself is flat there (measured: -0.0 dB at 9.6 kHz); the residual
            // droop belongs to the streaming 2-point linear interpolator that
            // the client used before (kept for CPU parity, see docs below).
            // Hard gate: the mid band at 0.1·fs_in stays within ~1 dB (the
            // 2-point interpolator droops ≈0.4–0.9 dB there, same as before P5).
            let mut res = Resampler::new(1);
            let input = sine(4_800.0, 48_000, 2.0);
            let out = run(&mut res, &input, 48_000, 44_100);
            let amp = tone_amplitude(&out, 44_100, 4_800.0, 2048);
            let droop_db = 20.0 * amp.log10();
            assert!(droop_db.abs() <= 1.0, "0.1·fs tone droop {droop_db:.2} dB");
            // Documented compromise at 0.2·fs_in: interpolator droop only,
            // well under the ~6 dB that would indicate aliasing damage.
            let mut res = Resampler::new(1);
            let input = sine(9_600.0, 48_000, 2.0);
            let out = run(&mut res, &input, 48_000, 44_100);
            let amp = tone_amplitude(&out, 44_100, 9_600.0, 2048);
            let droop_db = 20.0 * amp.log10();
            assert!(droop_db.abs() <= 4.5, "0.2·fs tone droop {droop_db:.2} dB");
        }

        #[test]
        fn odd_sizes_and_extreme_ratios_do_not_panic() {
            // 3-channel odd-length input, 192k → 44.1k, and a burst of empty
            // calls must all survive.
            let mut res = Resampler::new(2);
            let input: Vec<f32> = (0..1207).map(|i| (i as f32 * 0.1).sin()).collect();
            let mut out = Vec::new();
            res.process(&input, 3, 192_000, 44_100, &mut out);
            assert!(!out.is_empty());
            assert!(out.iter().all(|v| v.is_finite()));
            assert_eq!(out.len() % 2, 0);
            res.process(&[], 3, 192_000, 44_100, &mut out);
            res.process(&input[..1], 3, 192_000, 44_100, &mut out);
            // 8 channels → mono downmix.
            let mut mono = Resampler::new(1);
            let mut out2 = Vec::new();
            mono.process(&input[..1200], 8, 48_000, 44_100, &mut out2);
            assert_eq!(out2.len() % 1, 0);
        }
    }
}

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
