//! HTTP sources for Symphonia: a range-capable seekable reader for VOD streams
//! and a plain streaming reader for live ADTS AAC.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use symphonia::core::io::MediaSource;

use super::{AppError, AppResult};

/// Bytes fetched by one `Range` request.
const CHUNK: usize = 262_144;
/// Bytes pulled per step from a stream that ignores `Range`.
const SEQUENTIAL_CHUNK: usize = 64 * 1024;
/// Upper bound of unread bytes kept in RAM for streams without `Range` support:
/// without it the whole track would pile up in the cache.
const MAX_WINDOW: usize = 8 * 1024 * 1024;

/// Connect budget applied to every client.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// Per-read budget for seekable (VOD) streams.
const VOD_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Per-read budget for live relays: a stalled socket must surface as an error
/// instead of blocking the decoder worker forever.
const LIVE_READ_TIMEOUT: Duration = Duration::from_secs(25);

/// Builds a blocking client bounded by a read timeout.
///
/// `reqwest::blocking` has no `read_timeout` builder method (it is async-only),
/// but its `timeout` is applied per wait on the body: every individual `read()`
/// gets the budget instead of the whole transfer. That is exactly the streaming
/// semantic we need — long sequential downloads are no longer cut off, while a
/// dead socket on a live relay still surfaces as an error. The connect phase is
/// always capped by `CONNECT_TIMEOUT`.
pub fn blocking_client(read_timeout: Option<Duration>) -> AppResult<Client> {
    let mut builder = Client::builder()
        .user_agent(concat!("SoundLink/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(10));
    if let Some(read_timeout) = read_timeout {
        builder = builder.timeout(read_timeout);
    }
    builder
        .build()
        .map_err(|e| AppError::new(format!("Не удалось создать HTTP-клиент: {e}")))
}

/// Every blocking `Client` owns a runtime thread, so readers share one
/// process-wide instance per read timeout instead of building one per open.
fn shared_client(
    slot: &'static OnceLock<Client>,
    read_timeout: Duration,
) -> AppResult<&'static Client> {
    if let Some(client) = slot.get() {
        return Ok(client);
    }
    let built = blocking_client(Some(read_timeout))?;
    Ok(slot.get_or_init(|| built))
}

/// Shared client for seekable VOD reads (30 s per read).
fn vod_client() -> AppResult<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    shared_client(&CLIENT, VOD_READ_TIMEOUT)
}

/// Shared client for live relays (25 s per read).
fn live_client() -> AppResult<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    shared_client(&CLIENT, LIVE_READ_TIMEOUT)
}

pub fn io_error(error: AppError) -> io::Error {
    io::Error::new(io::ErrorKind::Other, error)
}

/// Recovers the `AppError` carried by an I/O failure, including reqwest errors
/// surfaced by blocking body reads (timeouts included).
pub fn app_error_from_io(error: &io::Error) -> Option<AppError> {
    classify(io_payload(error))
}

/// The custom payload of an `io::Error`, widened to a plain error trait object.
fn io_payload(error: &io::Error) -> Option<&(dyn std::error::Error + 'static)> {
    error
        .get_ref()
        .map(|payload| payload as &(dyn std::error::Error + 'static))
}

/// Walks a wrapped-error chain looking for a classified `AppError`.
fn classify(mut inner: Option<&(dyn std::error::Error + 'static)>) -> Option<AppError> {
    while let Some(error) = inner {
        if let Some(app) = error.downcast_ref::<AppError>() {
            return Some(app.clone());
        }
        if let Some(http) = error.downcast_ref::<reqwest::Error>() {
            return Some(super::network_error(http));
        }
        // Nested I/O errors carry their payload through `get_ref`, not the source chain.
        inner = match error.downcast_ref::<io::Error>() {
            Some(nested) => nested
                .get_ref()
                .map(|payload| payload as &(dyn std::error::Error + 'static)),
            None => error.source(),
        };
    }
    None
}

/// Classifies a body-read failure; timeouts stay retryable so the player can
/// reload the item instead of marking the track broken.
fn read_app_error(error: io::Error) -> AppError {
    match app_error_from_io(&error) {
        Some(app) => app,
        None => AppError::retryable(format!("Не удалось прочитать поток: {error}")),
    }
}

/// Same as [`read_app_error`], for call sites that must keep an `io::Error`.
fn read_error(error: io::Error) -> io::Error {
    io_error(read_app_error(error))
}

fn status_error(status: u16) -> AppError {
    let retryable = status == 403 || status == 408 || status == 429 || (500..600).contains(&status);
    let message = match status {
        401 => "Сервер требует авторизацию для доступа к потоку (HTTP 401).".to_string(),
        403 => "Сервер отклонил доступ к потоку (HTTP 403). Ссылка могла устареть или доступ ограничен.".to_string(),
        404 | 410 => {
            format!("Поток не найден на сервере (HTTP {status}). Возможно, трек удалён или ссылка изменилась.")
        }
        408 => "Сервер потока не ответил вовремя. Проверьте интернет и попробуйте снова.".to_string(),
        429 => "Сервер временно ограничил загрузку (HTTP 429). Попробуйте позже.".to_string(),
        500..=599 => format!("Сервер источника временно недоступен (HTTP {status}). Попробуйте позже."),
        _ => format!("Сервер отклонил запрос потока (HTTP {status})."),
    };
    AppError {
        message,
        http_status: Some(status),
        retryable,
        code: None,
        retry_after_ms: None,
    }
}

/// Seekable HTTP reader backed by `Range` requests and a sliding window cache.
///
/// `pos` is an absolute offset into the stream and `buf_start` the absolute
/// offset of `buf[0]`; already served bytes are dropped from the front of the
/// window, so `buf_start <= pos` always holds while `pos` may still run ahead of
/// the cached tail until the next read fills it.
pub struct HttpRangeReader {
    client: Client,
    url: String,
    headers: Vec<(String, String)>,
    pos: u64,
    buf: Vec<u8>,
    buf_start: u64,
    total: Option<u64>,
    /// Set when the server ignored `Range` and returned the full body (HTTP 200).
    sequential: Option<Response>,
    seekable: bool,
}

impl HttpRangeReader {
    pub fn open(url: &str, headers: Vec<(String, String)>) -> AppResult<Self> {
        let client = vod_client()?.clone();
        let mut request = client
            .get(url)
            .header("Range", format!("bytes=0-{}", CHUNK - 1));
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let mut response = request.send().map_err(|e| super::network_error(&e))?;
        let status = response.status().as_u16();

        if status == 206 {
            let total = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|value| value.rsplit('/').next())
                .and_then(|value| value.trim().parse::<u64>().ok());
            let mut buf = Vec::new();
            std::io::Read::by_ref(&mut response)
                .take(CHUNK as u64)
                .read_to_end(&mut buf)
                .map_err(read_app_error)?;
            return Ok(Self {
                client,
                url: url.to_string(),
                headers,
                pos: 0,
                buf,
                buf_start: 0,
                total,
                sequential: None,
                seekable: true,
            });
        }
        if status == 200 {
            let total = response.content_length();
            let mut buf = Vec::new();
            std::io::Read::by_ref(&mut response)
                .take(CHUNK as u64)
                .read_to_end(&mut buf)
                .map_err(read_app_error)?;
            return Ok(Self {
                client,
                url: url.to_string(),
                headers,
                pos: 0,
                buf,
                buf_start: 0,
                total,
                sequential: Some(response),
                seekable: false,
            });
        }
        Err(status_error(status))
    }

    /// Drops bytes already handed to the decoder and moves the window start, so
    /// a stream without `Range` support keeps only unread data in RAM. Absolute
    /// positions (`pos`, `buf_start`) stay valid.
    fn slide_window(&mut self) {
        let consumed = self
            .pos
            .saturating_sub(self.buf_start)
            .min(self.buf.len() as u64) as usize;
        if consumed > 0 {
            self.buf.drain(..consumed);
            self.buf_start += consumed as u64;
        }
    }

    /// Pulls a non-rangeable body forward into the sliding window.
    fn fill_sequential(&mut self, position: u64) -> io::Result<()> {
        if position < self.buf_start {
            return Err(io_error(AppError::new(
                "Сервер потока не поддерживает перемотку",
            )));
        }
        self.slide_window();
        let need = position.saturating_sub(self.buf_start) as usize;
        if need >= MAX_WINDOW {
            log::warn!("sequential stream window exceeded: {need} bytes");
            return Err(io_error(AppError::new(
                "Сервер потока не поддерживает перемотку",
            )));
        }
        let Some(response) = self.sequential.as_mut() else {
            return Ok(());
        };
        while self.buf.len() <= need {
            if self.buf.len() >= MAX_WINDOW {
                log::warn!(
                    "sequential stream window exceeded: {} bytes",
                    self.buf.len()
                );
                return Err(io_error(AppError::new(
                    "Сервер потока не поддерживает перемотку",
                )));
            }
            // Never fetch more than the requested span plus one read's worth.
            let want = (need + 1 - self.buf.len()).min(SEQUENTIAL_CHUNK);
            let mut chunk = vec![0u8; want];
            let read = response.read(&mut chunk).map_err(read_error)?;
            if read == 0 {
                break; // Body exhausted: the caller sees EOF instead of an error.
            }
            self.buf.extend_from_slice(&chunk[..read]);
        }
        Ok(())
    }

    /// Continues a sequential read after the server ignored `Range` mid-stream:
    /// the body restarts at byte 0 and cannot be re-requested, so the bytes up
    /// to `position` are skipped and the rest is streamed into the window.
    fn adopt_sequential(&mut self, mut response: Response, position: u64) -> io::Result<()> {
        if let Some(total) = response.content_length() {
            self.total = Some(total);
        }
        let mut skipped = 0u64;
        while skipped < position {
            let want = (position - skipped).min(SEQUENTIAL_CHUNK as u64) as usize;
            let mut chunk = vec![0u8; want];
            let read = response.read(&mut chunk).map_err(read_error)?;
            if read == 0 {
                break;
            }
            skipped += read as u64;
        }
        if skipped < position {
            log::warn!("sequential stream ended at {skipped} of {position} bytes");
        }
        self.buf.clear();
        self.buf_start = position;
        self.seekable = false;
        self.sequential = Some(response);
        Ok(())
    }

    fn fill_at(&mut self, position: u64) -> io::Result<()> {
        if self.sequential.is_some() {
            return self.fill_sequential(position);
        }

        let end = position.saturating_add(CHUNK as u64 - 1);
        let mut request = self
            .client
            .get(&self.url)
            .header("Range", format!("bytes={position}-{end}"));
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let mut response = request
            .send()
            .map_err(|e| io_error(super::network_error(&e)))?;
        let status = response.status().as_u16();
        match status {
            206 => {
                if let Some(total) = response
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|value| value.rsplit('/').next())
                    .and_then(|value| value.trim().parse::<u64>().ok())
                {
                    self.total = Some(total);
                }
                // The server may hand out more than the requested range.
                let mut buf = Vec::new();
                std::io::Read::by_ref(&mut response)
                    .take(CHUNK as u64)
                    .read_to_end(&mut buf)
                    .map_err(read_error)?;
                self.buf = buf;
                self.buf_start = position;
            }
            200 => {
                // Range was ignored mid-stream; fall back to sequential reading.
                self.adopt_sequential(response, position)?;
            }
            _ => return Err(io_error(status_error(status))),
        }
        Ok(())
    }
}

impl Read for HttpRangeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let in_buffer =
            self.pos >= self.buf_start && (self.pos - self.buf_start) < self.buf.len() as u64;
        if !in_buffer {
            self.fill_at(self.pos)?;
            let has_data =
                self.pos >= self.buf_start && (self.pos - self.buf_start) < self.buf.len() as u64;
            if !has_data {
                return Ok(0);
            }
        }
        let offset = (self.pos - self.buf_start) as usize;
        let available = self.buf.len() - offset;
        let count = available.min(out.len());
        out[..count].copy_from_slice(&self.buf[offset..offset + count]);
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for HttpRangeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(value) => value as i64,
            SeekFrom::Current(delta) => self.pos as i64 + delta,
            SeekFrom::End(delta) => {
                let Some(total) = self.total else {
                    return Err(io_error(AppError::new("Длина потока неизвестна")));
                };
                total as i64 + delta
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        let target = target as u64;
        if !self.seekable {
            let min = self.buf_start;
            let max = self.buf_start + self.buf.len() as u64;
            if target < min || target > max {
                return Err(io_error(AppError::new(
                    "Сервер потока не поддерживает перемотку",
                )));
            }
        }
        self.pos = target;
        Ok(target)
    }
}

impl MediaSource for HttpRangeReader {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.total
    }
}

/// Non-seekable live HTTP body (ADTS AAC relay).
pub struct LiveHttpReader {
    response: Response,
}

impl LiveHttpReader {
    pub fn open(url: &str, headers: Vec<(String, String)>) -> AppResult<Self> {
        let client = live_client()?.clone();
        let mut request = client.get(url);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let response = request.send().map_err(|e| super::network_error(&e))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(status_error(status));
        }
        Ok(Self { response })
    }
}

impl Read for LiveHttpReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        // Timeouts and dropped sockets are reported as retryable read errors so
        // the store can reconnect to the live edge instead of stalling.
        self.response.read(out).map_err(read_error)
    }
}

impl Seek for LiveHttpReader {
    fn seek(&mut self, _from: SeekFrom) -> io::Result<u64> {
        Err(io_error(AppError::new("Живой поток нельзя перемотать")))
    }
}

impl MediaSource for LiveHttpReader {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader() -> HttpRangeReader {
        HttpRangeReader {
            client: vod_client().expect("client").clone(),
            url: "https://example.com/a.mp3".into(),
            headers: Vec::new(),
            pos: 0,
            buf: Vec::new(),
            buf_start: 0,
            total: None,
            sequential: None,
            seekable: true,
        }
    }

    #[test]
    fn clients_are_shared_per_role() {
        let vod = vod_client().expect("vod client");
        assert!(std::ptr::eq(vod, vod_client().expect("vod client")));
        assert!(!std::ptr::eq(vod, live_client().expect("live client")));
    }

    #[test]
    fn sliding_window_drops_consumed_bytes() {
        let mut reader = reader();
        reader.buf = (0..100u32).map(|v| v as u8).collect();
        reader.buf_start = 10;
        reader.pos = 60;
        reader.slide_window();
        assert_eq!(reader.buf_start, 60);
        // Absolute read position is untouched, only the window moved forward.
        assert_eq!(reader.pos, 60);
        assert_eq!(reader.buf.len(), 50);
        // `buf[i]` now describes absolute offset `60 + i`.
        assert_eq!(reader.buf.first().copied(), Some(50));
    }

    #[test]
    fn sliding_window_keeps_unread_tail() {
        let mut reader = reader();
        reader.buf = vec![1u8; 8];
        reader.buf_start = 100;
        // A position running ahead of the cached tail must not drop buffered data
        // beyond what has actually been served.
        reader.pos = 120;
        reader.slide_window();
        assert_eq!(reader.buf_start, 108);
        assert_eq!(reader.buf.len(), 0);
        assert_eq!(reader.pos, 120);
    }

    #[test]
    fn sequential_fill_rejects_positions_before_window() {
        let mut reader = reader();
        reader.seekable = false;
        reader.buf = vec![3u8; 16];
        reader.buf_start = 100;
        let error = reader
            .fill_sequential(99)
            .expect_err("backward read must fail");
        let app = app_error_from_io(&error).expect("app error");
        assert_eq!(app.message, "Сервер потока не поддерживает перемотку");
        assert_eq!(reader.buf.len(), 16);
    }

    #[test]
    fn sequential_fill_caps_the_window() {
        let mut reader = reader();
        reader.seekable = false;
        reader.buf_start = 0;
        reader.pos = MAX_WINDOW as u64;
        let error = reader
            .fill_sequential(MAX_WINDOW as u64)
            .expect_err("oversized window must fail");
        assert!(app_error_from_io(&error).is_some());
    }

    #[test]
    fn sequential_fill_without_body_is_eof() {
        let mut reader = reader();
        reader.seekable = false;
        // No buffered data and no body left: the caller sees EOF, not an error.
        assert!(reader.fill_sequential(0).is_ok());
        assert_eq!(reader.buf.len(), 0);
    }

    #[test]
    fn unknown_length_rejects_end_seek() {
        let mut reader = reader();
        reader.buf = vec![0u8; 16];
        assert!(reader.seek(SeekFrom::End(-4)).is_err());
        reader.total = Some(100);
        assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), 96);
        assert_eq!(reader.pos, 96);
    }

    #[test]
    fn read_timeouts_stay_retryable() {
        let error = io_error(AppError::retryable("Сервер потока не ответил вовремя."));
        let app = app_error_from_io(&error).expect("app error");
        assert!(app.retryable);
    }

    #[test]
    fn nested_io_errors_keep_their_classification() {
        let inner = io_error(AppError::retryable("Сервер потока не ответил вовремя."));
        let outer = io::Error::new(io::ErrorKind::Other, inner);
        let app = app_error_from_io(&outer).expect("nested app error");
        assert!(app.retryable);
        // Unknown I/O failures must stay unclassified so the caller can wrap them.
        assert!(app_error_from_io(&io::Error::from(io::ErrorKind::UnexpectedEof)).is_none());
    }
}
