// The shipped executable is a GUI application: no console window on launch.
// Diagnostics therefore go into a log file, see `file_log` below.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod events;
mod library;
mod links;
mod model;
mod net;
mod paths;
mod platform;
mod rooms;
mod services;
mod streams;
mod ui;
mod util;

use tokio::sync::mpsc::unbounded_channel;

fn main() -> eframe::Result<()> {
    // Must run before anything logs and before the tokio runtime exists.
    file_log::init();
    file_log::capture_panics();
    paths::ensure_directories();

    let all_args: Vec<String> = std::env::args().skip(1).collect();
    if !platform::is_primary_instance() {
        platform::forward_to_primary(&all_args);
        return Ok(());
    }
    // Reset the IPC queue. The empty file is created right away so that a second
    // instance never races with us on creating it (it only appends).
    let ipc_path = paths::support_dir().join("ipc.txt");
    let _ = std::fs::remove_file(&ipc_path);
    let _ = std::fs::File::create(&ipc_path);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("soundlink-async")
        .build()
        .expect("tokio runtime");
    let handle = runtime.handle().clone();
    let (event_tx, event_rx) = unbounded_channel();
    let net = net::Net::new(handle.clone(), event_tx.clone());

    let (capture_tx, mut capture_rx) = unbounded_channel();
    // P5: the encoder thread hands ADTS frames to the ingest socket through
    // this shared sink, so audio bytes never traverse the UI event channel.
    // `App::new` installs the same Arc into `StreamsState`.
    let ingest_sink = std::sync::Arc::new(streams::IngestSink::new());
    let capture = services::capture::CaptureHandle::spawn(capture_tx, ingest_sink.clone());
    let capture_events = event_tx.clone();
    handle.spawn(async move {
        while let Some(event) = capture_rx.recv().await {
            let _ = capture_events.send(events::Event::Capture(event));
        }
    });

    let player = services::player::PlayerHandle::spawn(0.8);
    platform::spawn_media_keys(&net);

    // Deep links and files opened through the .link association arrive as CLI
    // arguments (Windows has no NSApplication open-URL callback for a running app).
    let startup_links: Vec<String> = all_args
        .into_iter()
        .filter(|arg| {
            if arg.starts_with("soundlink://") {
                return true;
            }
            if arg.starts_with('-') {
                return false;
            }
            let path = std::path::Path::new(arg.as_str());
            path.is_file() && library::supported_config_extension(path)
        })
        .collect();

    let app = app::App::new(net, event_rx, player, capture, ingest_sink, startup_links);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("SoundLink")
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([980.0, 620.0])
        .with_app_id("com.soundlink.app");
    if let Ok(image) = image::load_from_memory(include_bytes!("../assets/icon.png")) {
        let rgba = image.to_rgba8();
        viewport = viewport.with_icon(std::sync::Arc::new(egui::IconData {
            rgba: rgba.as_raw().clone(),
            width: rgba.width(),
            height: rgba.height(),
        }));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let result = eframe::run_native(
        "SoundLink",
        options,
        Box::new(move |cc| {
            ui::theme::install(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    );
    // Nothing prints to a console that does not exist.
    if let Err(err) = &result {
        log::error!("could not run the application: {err}");
    }
    result
}

/// Global logger writing into `paths::log_dir()/soundlink.log`.
///
/// The Windows executable is built without a console (`windows_subsystem`), so
/// `env_logger`'s stderr output would be lost. Filtering is delegated to
/// `env_logger` (RUST_LOG, default `warn`); the records themselves go to a file
/// that is rotated once it grows past 5 MB (`soundlink.log.1` keeps the previous
/// contents, an older backup is replaced). If the log file cannot be written the
/// records silently fall back to stderr. No records are buffered, so the file
/// stays usable after a hard kill.
mod file_log {
    use std::fs::{File, OpenOptions};
    use std::io::Write as _;
    use std::path::Path;
    use std::sync::Mutex;

    use log::{Log, Metadata, Record};

    const FILE_NAME: &str = "soundlink.log";
    const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

    /// Everything that touches the log file, guarded by one mutex.
    struct Sink {
        file: Option<File>,
        size: u64,
        /// Opening the log file failed once: stop trying, only use stderr.
        broken: bool,
    }

    pub struct FileLogger {
        inner: env_logger::Logger,
        sink: Mutex<Sink>,
    }

    /// Installs the global logger; a second call is ignored (like env_logger's).
    pub fn init() {
        let logger = FileLogger {
            inner: env_logger::Builder::from_env(
                env_logger::Env::default().default_filter_or("warn"),
            )
            .build(),
            sink: Mutex::new(Sink {
                file: None,
                size: 0,
                broken: false,
            }),
        };
        let max_level = logger.inner.filter();
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(max_level);
        }
    }

    /// Panics would vanish together with the console.
    pub fn capture_panics() {
        std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    }

    impl Log for FileLogger {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            self.inner.enabled(metadata)
        }

        fn log(&self, record: &Record<'_>) {
            if !self.inner.matches(record) {
                return;
            }
            let line = format!(
                "[{}] {:>5} {} {}\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
                record.level(),
                record.target(),
                record.args(),
            );
            let mut sink = self
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let written = sink.write(line.as_bytes());
            drop(sink);
            if written.is_err() {
                eprint!("{line}");
            }
        }

        fn flush(&self) {
            let mut sink = self
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(file) = sink.file.as_mut() {
                let _ = file.flush();
            }
        }
    }

    impl Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            if self.size.saturating_add(bytes.len() as u64) > MAX_LOG_BYTES {
                self.rotate();
            }
            let file = self.opened()?;
            file.write_all(bytes)?;
            file.flush()?;
            self.size = self.size.saturating_add(bytes.len() as u64);
            Ok(())
        }

        /// Lazily (re)opened append handle for the log file.
        fn opened(&mut self) -> std::io::Result<&mut File> {
            if self.file.is_none() && !self.broken {
                match open_log(&crate::paths::log_dir()) {
                    Ok((file, size)) => {
                        self.file = Some(file);
                        self.size = size;
                    }
                    Err(_) => self.broken = true,
                }
            }
            self.file
                .as_mut()
                .ok_or_else(|| std::io::Error::other("log file is not available"))
        }

        /// `soundlink.log` -> `soundlink.log.1`, dropping an older backup.
        fn rotate(&mut self) {
            // Windows refuses to rename a file that still has an open handle.
            self.file = None;
            self.size = 0;
            let dir = crate::paths::log_dir();
            let path = dir.join(FILE_NAME);
            let backup = dir.join(format!("{FILE_NAME}.1"));
            let _ = std::fs::remove_file(&backup);
            let _ = std::fs::rename(&path, &backup);
        }
    }

    fn open_log(dir: &Path) -> std::io::Result<(File, u64)> {
        std::fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(FILE_NAME))?;
        let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        Ok((file, size))
    }
}
