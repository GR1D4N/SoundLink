//! Shared HTTP/Tokio context passed to every background job.

use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedSender;

use crate::events::{Event, UiJob};

#[derive(Clone)]
pub struct Net {
    pub client: reqwest::Client,
    pub handle: Handle,
    pub events: UnboundedSender<Event>,
}

impl Net {
    pub fn new(handle: Handle, events: UnboundedSender<Event>) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static(concat!(
                "SoundLink/",
                env!("CARGO_PKG_VERSION")
            )),
        );
        // General-purpose client for API/WS-adjacent requests. File downloads
        // use their own blocking clients in services (with bespoke read
        // timeouts), so this global timeout only needs to cover regular
        // request/response traffic. fetch_config_data in app/import.rs
        // overrides .timeout() per request.
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("HTTP client");
        Self {
            client,
            handle,
            events,
        }
    }

    pub fn ui<F>(&self, job: F)
    where
        F: FnOnce(&mut crate::app::App) + Send + 'static,
    {
        let _ = self.events.send(Event::Ui(Box::new(job) as UiJob));
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.handle.spawn(future);
    }
}
