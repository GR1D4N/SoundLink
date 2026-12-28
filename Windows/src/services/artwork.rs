//! Artwork cache: per-track disk files named by `id-thumbnailHash`, remote
//! downloads with a timeout, embedded artwork saved by the extractor, pruning
//! of files whose tracks are gone.
//!
//! The disk cache stores the original bytes; [`decode_image`] downscales to
//! [`MAX_ARTWORK_SIDE`] before the RGBA texture is handed to the UI so large
//! covers do not blow up GPU memory.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use crate::model::Track;
use crate::paths;
use crate::util::fnv1a_hex;

/// VK CDN and several radio covers reject the default `SoundLink/*` agent.
const CHROME_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Hard cap for a single downloaded artwork body (M9b).
const MAX_ARTWORK_BYTES: u64 = 12 * 1024 * 1024;
/// Longest texture side after downscaling (M9c); the disk cache keeps originals.
pub const MAX_ARTWORK_SIDE: u32 = 640;
/// Total size budget of the artwork directory (M9d): the oldest files are
/// evicted once the cache grows past it.
const MAX_CACHE_DIR_BYTES: u64 = 300 * 1024 * 1024;

/// One process-wide client: every cover used to build a fresh connection pool.
fn shared_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(CHROME_USER_AGENT)
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub fn cache_key(track: &Track) -> String {
    format!(
        "{}-{}",
        track.id,
        fnv1a_hex(track.thumbnail_url.as_deref().unwrap_or(""))
    )
}

fn disk_url(key: &str) -> PathBuf {
    paths::artwork_dir().join(format!("{key}.img"))
}

pub struct ArtworkData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decodes artwork bytes into RGBA for a texture, downscaling so the longest
/// side is at most [`MAX_ARTWORK_SIDE`] (M9c): covers are displayed small, and
/// a 3000×3000 RGBA buffer is ~36 MB per track. Small images stay untouched.
pub fn decode_image(data: &[u8]) -> Option<ArtworkData> {
    let image = image::load_from_memory(data).ok()?;
    let image = if image.width() > MAX_ARTWORK_SIDE || image.height() > MAX_ARTWORK_SIDE {
        image.thumbnail(MAX_ARTWORK_SIDE, MAX_ARTWORK_SIDE)
    } else {
        image
    };
    let image = image.to_rgba8();
    Some(ArtworkData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}

/// Loads artwork bytes: disk cache first, then the thumbnail URL.
pub async fn load_bytes(track: &Track) -> Option<Vec<u8>> {
    let key = cache_key(track);
    let path = disk_url(&key);
    if let Ok(data) = tokio::fs::read(&path).await {
        if !data.is_empty() && image::load_from_memory(&data).is_ok() {
            return Some(data);
        }
        // Empty or corrupt cache file (truncated write, disk rot): drop it so
        // the download below can rebuild it instead of failing every repaint.
        let _ = tokio::fs::remove_file(&path).await;
    }
    let remote = track.thumbnail_url.as_deref()?.to_string();
    let mut response = shared_client().get(&remote).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    // Cap before touching the body, then stream with the same limit (M9b).
    if response.content_length().unwrap_or(0) > MAX_ARTWORK_BYTES {
        return None;
    }
    let mut data: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        data.extend_from_slice(&chunk);
        if data.len() as u64 > MAX_ARTWORK_BYTES {
            return None;
        }
    }
    if data.is_empty() {
        return None;
    }
    // Only keep bytes that actually decode; otherwise every repaint retries.
    if image::load_from_memory(&data).is_err() {
        return None;
    }
    let _ = tokio::fs::create_dir_all(paths::artwork_dir()).await;
    let _ = tokio::fs::write(&path, &data).await;
    Some(data)
}

pub fn save_embedded(track: &Track, data: &[u8]) {
    if image::load_from_memory(data).is_err() {
        return;
    }
    let path = disk_url(&cache_key(track));
    let _ = std::fs::create_dir_all(paths::artwork_dir());
    let _ = std::fs::write(path, data);
}

pub fn remove(track: &Track) {
    let path = disk_url(&cache_key(track));
    let _ = std::fs::remove_file(path);
}

/// Drops cache files no track references, then enforces the total directory
/// cap (M9d): if the surviving files still exceed [`MAX_CACHE_DIR_BYTES`], the
/// oldest by mtime are removed first until the folder fits again. Evicted
/// covers re-download on demand from their thumbnail URL; metadata errors are
/// silently skipped.
pub fn prune_orphans(keeping: &std::collections::HashSet<String>) {
    let dir = paths::artwork_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kept: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".img") else {
            continue;
        };
        if keeping.contains(stem) {
            let Ok(metadata) = path.metadata() else {
                continue;
            };
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            kept.push((path, metadata.len(), modified));
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
    let mut total: u64 = kept.iter().map(|(_, size, _)| *size).sum();
    if total <= MAX_CACHE_DIR_BYTES {
        return;
    }
    kept.sort_by_key(|(_, _, modified)| *modified);
    for (path, size, _) in kept {
        if total <= MAX_CACHE_DIR_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn png(width: u32, height: u32) -> Vec<u8> {
        use image::ImageEncoder;
        let img = image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut out = Cursor::new(Vec::new());
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgb8)
            .expect("encode png");
        out.into_inner()
    }

    #[test]
    fn decode_image_downsizes_large_covers() {
        let data = png(1200, 800);
        let decoded = decode_image(&data).expect("decodes");
        assert!(
            decoded.width <= MAX_ARTWORK_SIDE && decoded.height <= MAX_ARTWORK_SIDE,
            "{}x{} exceeds the cap",
            decoded.width,
            decoded.height
        );
        // Aspect ratio preserved (1200x800 → 640x~427).
        assert_eq!(decoded.width, MAX_ARTWORK_SIDE);
        assert!(decoded.height > 400 && decoded.height < 450);
        assert_eq!(
            decoded.rgba.len(),
            (decoded.width * decoded.height * 4) as usize
        );
    }

    #[test]
    fn decode_image_keeps_small_covers() {
        let data = png(100, 60);
        let decoded = decode_image(&data).expect("decodes");
        assert_eq!((decoded.width, decoded.height), (100, 60));
    }

    #[test]
    fn decode_image_rejects_garbage() {
        assert!(decode_image(b"not an image").is_none());
        assert!(decode_image(&[]).is_none());
    }

    #[test]
    fn shared_client_is_reused() {
        assert!(std::ptr::eq(shared_client(), shared_client()));
    }
}
