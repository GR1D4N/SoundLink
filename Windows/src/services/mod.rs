//! Services: link extraction (VK Music, yt-dlp, direct URLs, local files),
//! artwork cache, audio playback, live-stream capture and child processes.

pub mod artwork;
pub mod binary;
pub mod capture;
pub mod extractor;
pub mod http_reader;
pub mod player;
pub mod process;
pub mod vk;

/// One user-facing error. `message` is shown in toasts / playback banners;
/// `http_status` lets playback retries classify ticket/upstream failures the
/// same way the macOS client does.
///
/// §2.2 (P5 chat policy): `code` carries the machine-readable server error
/// code (`chat_too_long`, `rate_limited`, `chat_muted`, `chat_kicked`, …) and
/// `retry_after_ms` the server's `retryAfter` (from the WS frame or the REST
/// `Retry-After` header) so the client can apply the same cooldown policy over
/// both transports.
#[derive(Clone, Debug)]
pub struct AppError {
    pub message: String,
    pub http_status: Option<u16>,
    pub retryable: bool,
    pub code: Option<String>,
    pub retry_after_ms: Option<u64>,
}

impl AppError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
            retryable: false,
            code: None,
            retry_after_ms: None,
        }
    }

    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
            retryable: true,
            code: None,
            retry_after_ms: None,
        }
    }

    pub fn with_status(message: impl Into<String>, status: u16, retryable: bool) -> Self {
        Self {
            message: message.into(),
            http_status: Some(status),
            retryable,
            code: None,
            retry_after_ms: None,
        }
    }

    /// Attaches a machine-readable code (and optionally `retryAfter`) to an
    /// otherwise classified error (chat policy, §2.2).
    pub fn with_code(mut self, code: impl Into<String>, retry_after_ms: Option<u64>) -> Self {
        self.code = Some(code.into());
        self.retry_after_ms = retry_after_ms;
        self
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

pub type AppResult<T> = Result<T, AppError>;

pub fn network_error(error: &reqwest::Error) -> AppError {
    let status = error.status().map(|s| s.as_u16());
    let text = if error.is_timeout() {
        "Сервер потока не ответил вовремя. Проверьте интернет и попробуйте снова.".to_string()
    } else if error.is_connect() {
        "Не удалось подключиться к серверу. Проверьте подключение к интернету.".to_string()
    } else if error.is_body() || error.is_decode() {
        "Не удалось загрузить данные потока. Попробуйте ещё раз.".to_string()
    } else {
        format!("Сетевая ошибка: {error}")
    };
    AppError {
        message: text,
        http_status: status,
        retryable: true,
        code: None,
        retry_after_ms: None,
    }
}
