//! Locates external binaries (`yt-dlp`). Mirrors the macOS search order with
//! the usual Windows install locations added.

use std::path::PathBuf;

use super::AppError;

fn candidates(name: &str) -> Vec<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let mut list = Vec::new();
    if let Ok(override_path) = std::env::var("SOUNDLINK_YTDLP_PATH") {
        if !override_path.trim().is_empty() {
            list.push(PathBuf::from(override_path));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            list.push(dir.join("bin").join(&exe_name));
            list.push(dir.join(&exe_name));
            list.push(dir.join("resources").join(&exe_name));
        }
    }
    if let Some(home) = dirs::home_dir() {
        list.push(home.join(".local").join("bin").join(&exe_name));
        list.push(home.join(".cargo").join("bin").join(&exe_name));
        list.push(home.join("scoop").join("shims").join(&exe_name));
    }
    if let Some(local) = dirs::data_local_dir() {
        list.push(local.join("Programs").join("yt-dlp").join(&exe_name));
        list.push(
            local
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join(&exe_name),
        );
        if let Some(parent) = local.parent() {
            list.push(
                parent
                    .join("Roaming")
                    .join("Python")
                    .join("Scripts")
                    .join(&exe_name),
            );
        }
    }
    if let Some(data) = dirs::data_dir() {
        list.push(data.join("Python").join("Scripts").join(&exe_name));
    }
    if cfg!(windows) {
        list.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin").join(&exe_name));
        list.push(PathBuf::from(r"C:\yt-dlp").join(&exe_name));
    } else {
        list.push(PathBuf::from("/opt/homebrew/bin").join(&exe_name));
        list.push(PathBuf::from("/usr/local/bin").join(&exe_name));
        list.push(PathBuf::from("/usr/bin").join(&exe_name));
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            list.push(dir.join(&exe_name));
        }
    }
    list
}

pub fn locate(name: &str) -> Option<PathBuf> {
    candidates(name)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

pub fn yt_dlp() -> Result<PathBuf, AppError> {
    locate("yt-dlp").ok_or_else(|| {
        AppError::new(
            "Не найден yt-dlp. Установите его (winget install yt-dlp.yt-dlp) и добавьте в PATH — \
             без него работают VK Музыка, прямые ссылки и локальные файлы.",
        )
    })
}

/// Directories that should be prepended to a child process `PATH`, matching the
/// locations `yt-dlp` / `ffmpeg` are commonly installed into.
pub fn augmented_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        if let Some(local) = dirs::data_local_dir() {
            dirs.push(local.join("Programs").join("yt-dlp"));
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        }
        dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
    } else {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
    }
    if let Ok(path) = std::env::var("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let mut seen = std::collections::HashSet::new();
    let dirs: Vec<PathBuf> = dirs
        .into_iter()
        .filter(|d| !d.as_os_str().is_empty() && seen.insert(d.clone()))
        .collect();
    std::env::join_paths(dirs).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}
