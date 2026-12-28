//! Windows-specific integration: single-instance IPC, dark native caption and
//! media-key hotkeys.

#[cfg(windows)]
use std::io::{Read, Seek, SeekFrom, Write};

use crate::net::Net;
#[cfg(windows)]
use crate::paths;

#[cfg(windows)]
static INSTANCE_LOCK: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
#[cfg(windows)]
static PRIMARY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// First instance keeps an exclusive file lock; later instances forward their
/// command line (deep link / .link file) to it and exit.
#[cfg(windows)]
pub fn is_primary_instance() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_ALWAYS,
    };
    let path = paths::support_dir().join("instance.lock");
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_NONE,
            std::ptr::null(),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return false;
    }
    let _ = INSTANCE_LOCK.set(handle as isize);
    true
}

#[cfg(not(windows))]
pub fn is_primary_instance() -> bool {
    true
}

/// Byte range used as the mutual-exclusion token of `ipc.txt`. Locking a single
/// byte at offset 0 is valid on an empty file, and since every writer claims the
/// very same range it serialises appends against the read+truncate of the primary
/// instance.
#[cfg(windows)]
const IPC_LOCK_FROM: u64 = 0;
#[cfg(windows)]
const IPC_LOCK_LEN: u64 = 1;

/// Advisory byte-range locks for the IPC queue.
///
/// `LockFileEx`/`UnlockFileEx` are declared here instead of imported from
/// `windows_sys`: windows-sys 0.59 gates them behind the `Win32_System_IO`
/// feature, which this crate does not enable (only `Win32_Storage_FileSystem` is
/// available) and must not add. The ABI below is the documented, stable Win32
/// one and `kernel32` is linked by std on every Windows target.
#[cfg(windows)]
mod file_lock {
    use core::ffi::c_void;
    use windows_sys::Win32::Foundation::GetLastError;

    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    /// Already owned by another process.
    const ERROR_LOCK_VIOLATION: u32 = 33;
    /// Already owned by this process through a different handle.
    const ERROR_LOCK_FAILED: u32 = 36;

    /// `OVERLAPPED` used purely for its byte offset (the lock is synchronous).
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut c_void,
    }

    // LockFileEx/UnlockFileEx take the range start out of OVERLAPPED.Offset and
    // .OffsetHigh, so the layout has to match the Win32 structure.
    const _: () = assert!(
        core::mem::offset_of!(Overlapped, offset) == 2 * core::mem::size_of::<usize>()
            && core::mem::size_of::<Overlapped>() == 3 * core::mem::size_of::<usize>() + 8
    );

    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            file: *mut c_void,
            flags: u32,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn UnlockFileEx(
            file: *mut c_void,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }

    /// Outcome of [`lock_range`].
    pub enum Lock {
        /// The range is ours now and must be handed back to [`unlock_range`].
        Granted,
        /// Another instance owns the range at the moment.
        Busy,
        /// The volume or the handle does not do byte-range locks (FAT, some
        /// network shares): callers should continue without a lock.
        Unsupported,
    }

    /// Locks `[from, from + len)` of the file behind `handle`.
    ///
    /// With `wait` the call blocks until the range is granted, otherwise it
    /// reports [`Lock::Busy`] right away when another process owns it.
    ///
    /// # Safety
    /// `handle` must be a live `HANDLE` of a file opened for writing.
    pub unsafe fn lock_range(
        handle: *mut c_void,
        from: u64,
        len: u64,
        exclusive: bool,
        wait: bool,
    ) -> Lock {
        let mut flags = 0;
        if exclusive {
            flags |= LOCKFILE_EXCLUSIVE_LOCK;
        }
        if !wait {
            flags |= LOCKFILE_FAIL_IMMEDIATELY;
        }
        let mut overlapped = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: from as u32,
            offset_high: (from >> 32) as u32,
            event: std::ptr::null_mut(),
        };
        if LockFileEx(
            handle,
            flags,
            0,
            len as u32,
            (len >> 32) as u32,
            &mut overlapped,
        ) != 0
        {
            return Lock::Granted;
        }
        match GetLastError() {
            ERROR_LOCK_VIOLATION | ERROR_LOCK_FAILED => Lock::Busy,
            _ => Lock::Unsupported,
        }
    }

    /// Releases exactly the range handed to [`lock_range`].
    ///
    /// # Safety
    /// `handle` must still be live and must own the given range.
    pub unsafe fn unlock_range(handle: *mut c_void, from: u64, len: u64) {
        let mut overlapped = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: from as u32,
            offset_high: (from >> 32) as u32,
            event: std::ptr::null_mut(),
        };
        UnlockFileEx(handle, 0, len as u32, (len >> 32) as u32, &mut overlapped);
    }
}

#[cfg(windows)]
pub fn forward_to_primary(args: &[String]) -> bool {
    use std::os::windows::io::AsRawHandle;

    let path = paths::support_dir().join("ipc.txt");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return false;
    };
    // Wait for the primary instance to finish its read+truncate, then keep the
    // range to ourselves while the whole command batch is appended, so the queue
    // can neither be read apart nor truncated away underneath us.
    let handle = file.as_raw_handle();
    let locked = matches!(
        unsafe { file_lock::lock_range(handle, IPC_LOCK_FROM, IPC_LOCK_LEN, true, true) },
        file_lock::Lock::Granted
    );
    let _ = writeln!(file, "__activate__");
    for arg in args {
        let _ = writeln!(file, "{arg}");
    }
    let _ = file.flush();
    if locked {
        unsafe { file_lock::unlock_range(handle, IPC_LOCK_FROM, IPC_LOCK_LEN) };
    }
    true
}

#[cfg(not(windows))]
pub fn forward_to_primary(_args: &[String]) -> bool {
    false
}

#[cfg(windows)]
pub fn activate_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    let raw = PRIMARY_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if raw != 0 {
        let hwnd = raw as *mut core::ffi::c_void;
        unsafe {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(windows))]
pub fn activate_window() {}

/// Where the primary instance has already read to in `ipc.txt`. The cursor makes
/// a failing truncate harmless: consumed commands are never handed out twice.
#[cfg(windows)]
static IPC_READ_POS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub fn poll_ipc() -> Vec<String> {
    use std::os::windows::io::AsRawHandle;

    let path = paths::support_dir().join("ipc.txt");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    else {
        return Vec::new();
    };
    let handle = file.as_raw_handle();
    // The UI thread never waits for another process: while a second instance is
    // appending, the queue is drained on the next tick instead. Nothing is lost,
    // because the file is only emptied while this lock is held.
    match unsafe { file_lock::lock_range(handle, IPC_LOCK_FROM, IPC_LOCK_LEN, true, false) } {
        file_lock::Lock::Busy => Vec::new(),
        file_lock::Lock::Granted => {
            let commands = drain_ipc(&mut file, &path);
            unsafe { file_lock::unlock_range(handle, IPC_LOCK_FROM, IPC_LOCK_LEN) };
            commands
        }
        // Volumes without byte-range locks (FAT, some network shares): drain the
        // queue unlocked like older builds did instead of losing the deep links.
        file_lock::Lock::Unsupported => drain_ipc(&mut file, &path),
    }
}

/// Reads and empties the pending commands; call while holding the IPC lock.
#[cfg(windows)]
fn drain_ipc(file: &mut std::fs::File, path: &std::path::Path) -> Vec<String> {
    use std::sync::atomic::Ordering::Relaxed;

    let Ok(size) = file.metadata().map(|meta| meta.len()) else {
        return Vec::new();
    };
    let mut from = IPC_READ_POS.load(Relaxed);
    // The queue was rebuilt behind our back, so start over.
    if from > size {
        from = 0;
    }
    if from == size {
        return Vec::new();
    }
    if file.seek(SeekFrom::Start(from)).is_err() {
        return Vec::new();
    }
    let mut text = String::new();
    if let Err(err) = file.read_to_string(&mut text) {
        // Not text at all (something else wrote into the queue): skip it instead of
        // tripping over the same bytes on every tick.
        IPC_READ_POS.store(size, Relaxed);
        log::warn!("could not read {}: {err}", path.display());
        return Vec::new();
    }
    IPC_READ_POS.store(size, Relaxed);
    // Everything queued is consumed: hand the file back empty.
    let _ = file.seek(SeekFrom::Start(0));
    match file.set_len(0) {
        Ok(()) => IPC_READ_POS.store(0, Relaxed),
        Err(err) => log::warn!("could not clear {}: {err}", path.display()),
    }
    parse_commands(&text)
}

/// One command per line. Only the `\r` of a CRLF pair is dropped: arguments are
/// file paths and URLs, so inner spaces must survive untouched.
#[cfg(windows)]
fn parse_commands(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(not(windows))]
pub fn poll_ipc() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
pub fn style_window(frame: &eframe::Frame) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let Ok(handle) = frame.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win) = handle.as_raw() else {
        return;
    };
    let hwnd = win.hwnd.get() as *mut core::ffi::c_void;
    PRIMARY_HWND.store(hwnd as isize, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            20, // DWMWA_USE_IMMERSIVE_DARK_MODE
            &dark as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        // Win11 caption/text colours (COLORREF = 0x00BBGGRR).
        let caption: u32 = 0x001a1a1c;
        let _ = DwmSetWindowAttribute(
            hwnd,
            35, // DWMWA_CAPTION_COLOR
            &caption as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let text: u32 = 0x00f2f2f2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            36, // DWMWA_TEXT_COLOR
            &text as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[cfg(not(windows))]
pub fn style_window(_frame: &eframe::Frame) {}

#[cfg(windows)]
pub fn spawn_media_keys(net: &Net) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_NOREPEAT, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
        VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    let net = net.clone();
    std::thread::Builder::new()
        .name("soundlink-media-keys".into())
        .spawn(move || unsafe {
            let keys = [
                (1, VK_MEDIA_PLAY_PAUSE),
                (2, VK_MEDIA_NEXT_TRACK),
                (3, VK_MEDIA_PREV_TRACK),
                (4, VK_MEDIA_STOP),
            ];
            let mut registered = Vec::new();
            for &(id, key) in keys.iter() {
                // MOD_NOREPEAT: a held-down media key must not flood us with events.
                if RegisterHotKey(std::ptr::null_mut(), id, MOD_NOREPEAT, key as u32) != 0 {
                    registered.push(id);
                }
            }
            if registered.is_empty() {
                log::warn!(
                    "media keys: no hotkey could be registered, another application owns them; \
                     media-key control is disabled"
                );
                return;
            }
            if registered.len() < keys.len() {
                log::debug!(
                    "media keys: registered {} of {} hotkeys",
                    registered.len(),
                    keys.len()
                );
            }
            loop {
                let mut message: MSG = std::mem::zeroed();
                let result = GetMessageW(&mut message, std::ptr::null_mut(), 0, 0);
                if result <= 0 {
                    break;
                }
                if message.message == WM_HOTKEY {
                    match message.wParam as i32 {
                        1 => {
                            let net = net.clone();
                            net.ui(|app| app.toggle_play_pause());
                        }
                        2 => {
                            let net = net.clone();
                            net.ui(|app| app.next_track());
                        }
                        3 => {
                            let net = net.clone();
                            net.ui(|app| app.previous_track());
                        }
                        4 => {
                            let net = net.clone();
                            net.ui(|app| app.stop_playback());
                        }
                        _ => {}
                    }
                }
            }
        })
        .ok();
}

#[cfg(not(windows))]
pub fn spawn_media_keys(_net: &Net) {}
