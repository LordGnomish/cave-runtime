// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The numbers of the program, at `/metrics`.
//!
//! Each part of the program has a [`Registry`] with what it measures, and a
//! port has a [`Page`] with the parts that belong there. The names, and why
//! they are so, are in `docs/adr/ADR-RUNTIME-METRICS-001.md`; every one of them
//! is in `observability/metrics.txt`, which a test here compares with the
//! program.
//!
//! What is not measured has no line. No label has the name of a person, of a
//! tenant or of an object.

pub mod cluster;
pub mod disk;
pub mod http;
pub mod node;
mod process;
pub mod raft;

// The numbers of the process are from Linux, and so is the list of the names.
#[cfg(all(test, target_os = "linux"))]
pub mod tests;

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use prometheus_client::encoding::{prometheus_text, text};
use prometheus_client::registry::Registry;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

pub const PATH: &str = "/metrics";

/// What a port says about the program.
#[derive(Clone, Default)]
pub struct Page(Arc<RwLock<Vec<Arc<Registry>>>>);

impl Page {
    /// Adds the numbers of a part of the program. No other part on the page has
    /// the same names.
    pub fn add(&self, part: Arc<Registry>) {
        let mut parts = self.0.write().unwrap_or_else(PoisonError::into_inner);
        parts.push(part);
    }

    pub fn router(&self) -> Router {
        let page = self.clone();
        Router::new().route(PATH, get(async move |headers| page.answer(&headers)))
    }

    fn answer(&self, headers: &HeaderMap) -> Response {
        let format = Format::wanted(headers);
        match self.write(format) {
            Ok(text) => ([(header::CONTENT_TYPE, format.content_type())], text).into_response(),
            Err(_) => {
                tracing::error!("a number does not fit into the format of /metrics");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }

    fn write(&self, format: Format) -> Result<String, fmt::Error> {
        let parts = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let mut out = String::new();
        for part in parts.iter() {
            match format {
                Format::Prometheus => prometheus_text::encode(&mut out, part)?,
                Format::OpenMetrics => text::encode_registry(&mut out, part)?,
            }
        }
        if format == Format::OpenMetrics {
            text::encode_eof(&mut out)?;
        }
        Ok(out)
    }
}

fn the_process() -> Arc<Registry> {
    let mut registry = Registry::default();
    process::register(&mut registry);
    Arc::new(registry)
}

/// The parts that every server has: the process, and the front door.
pub struct Parts {
    pub page: Page,
    pub http: http::Requests,
}

impl Parts {
    pub fn new() -> Self {
        let page = Page::default();
        page.add(the_process());
        let mut registry = Registry::default();
        let http = http::Requests::register(&mut registry);
        page.add(Arc::new(registry));
        Self { page, http }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Prometheus,
    OpenMetrics,
}

impl Format {
    /// What the client likes best of the two (RFC 9110, section 12.5.1). It is
    /// the format of Prometheus if it does not say.
    fn wanted(headers: &HeaderMap) -> Self {
        let accepts = headers.get_all(header::ACCEPT).iter();
        let accepts = accepts.filter_map(|value| value.to_str().ok());
        let mut best = (0.0, Self::Prometheus);
        for entry in accepts.flat_map(|value| value.split(',')) {
            let mut parts = entry.split(';').map(str::trim);
            let kind = parts.next().unwrap_or_default().to_ascii_lowercase();
            let (mut weight, mut version) = (1.0, "");
            for (name, value) in parts.filter_map(|part| part.split_once('=')) {
                match name.trim() {
                    "q" => weight = value.trim().parse().unwrap_or(0.0),
                    "version" => version = value.trim().trim_matches('"'),
                    _ => {}
                }
            }
            let format = match (&*kind, version) {
                ("application/openmetrics-text", "" | "0.0.1" | "1.0.0") => Self::OpenMetrics,
                ("text/plain" | "text/*" | "*/*", _) => Self::Prometheus,
                _ => continue,
            };
            if weight > best.0 {
                best = (weight, format);
            }
        }
        best.1
    }

    fn content_type(self) -> &'static str {
        match self {
            Self::Prometheus => prometheus_text::CONTENT_TYPE,
            Self::OpenMetrics => "application/openmetrics-text; version=1.0.0; charset=utf-8",
        }
    }
}
