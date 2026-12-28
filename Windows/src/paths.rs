//! Data locations. Everything lives in the per-user data directory:
//! `%APPDATA%\SoundLink` on Windows, `~/Library/Application Support/SoundLink`
//! on macOS (used for development checks).

use std::path::PathBuf;
use std::sync::OnceLock;

pub const APP_NAME: &str = "SoundLink";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

static SUPPORT_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn support_dir() -> PathBuf {
    SUPPORT_DIR.get_or_init(compute_support_dir).clone()
}

fn compute_support_dir() -> PathBuf {
    let env = |key: &str| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    if let Some(override_dir) = env("SOUNDLINK_SUPPORT_DIR").or_else(|| env("LINKPLAY_SUPPORT_DIR"))
    {
        return PathBuf::from(override_dir);
    }
    let base = dirs::data_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library")
            .join("Application Support")
    });
    let target = base.join(APP_NAME);
    let legacy = base.join("LinkPlay");
    let target_library = target.join("library.json");
    let legacy_library = legacy.join("library.json");
    // Carry an existing LinkPlay library over on the first SoundLink launch
    // without modifying the legacy folder.
    if !target_library.exists() && legacy_library.exists() {
        if !target.exists() {
            if copy_dir(&legacy, &target).is_ok() {
                return target;
            }
            return legacy;
        }
        if std::fs::copy(&legacy_library, &target_library).is_ok() {
            return target;
        }
        return legacy;
    }
    target
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let dest = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &dest)?;
        } else if path.is_file() {
            std::fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

pub fn ensure_directories() {
    let _ = std::fs::create_dir_all(support_dir());
    let _ = std::fs::create_dir_all(artwork_dir());
}

pub fn library_url() -> PathBuf {
    support_dir().join("library.json")
}

pub fn artwork_dir() -> PathBuf {
    support_dir().join("Artwork")
}

pub fn rooms_url() -> PathBuf {
    support_dir().join("rooms.json")
}

pub fn streams_url() -> PathBuf {
    support_dir().join("streams.json")
}

pub fn log_dir() -> PathBuf {
    support_dir().join("Logs")
}
