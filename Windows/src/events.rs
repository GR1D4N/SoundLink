//! Cross-thread events. Async jobs finish by sending a closure that is applied
//! to the app on the UI thread, plus high-frequency streams (artwork, capture)
//! that carry their payload directly.

use crate::services::artwork::ArtworkData;
use crate::services::capture::CaptureEvent;

pub type UiJob = Box<dyn FnOnce(&mut crate::app::App) + Send>;

pub enum Event {
    Ui(UiJob),
    Artwork { key: String, data: ArtworkData },
    Capture(CaptureEvent),
}
