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
#[derive(Clone, Debug)]
pub struct AppError {
    pub message: String,
    pub http_status: Option<u16>,
    pub retryable: bool,
}

impl AppError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
            retryable: false,
        }
    }

    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
            retryable: true,
        }
    }

    pub fn with_status(message: impl Into<String>, status: u16, retryable: bool) -> Self {
        Self {
            message: message.into(),
            http_status: Some(status),
            retryable,
        }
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
    }
}
