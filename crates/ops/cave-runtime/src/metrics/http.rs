// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the front door measures: how many requests, with which answer, and how
//! long it takes until an answer begins.
//!
//! The label `route` is the pattern of a route (`/api/v1/namespaces/{name}`),
//! and never what somebody has asked for. It is
//!
//! - `none` where there is no route,
//! - `refused` when the front door has not let the request in, because then
//!   anybody could make a series for each route without a token,
//! - `preflight` when a browser asks what a page of another origin may do, which
//!   the front door answers itself,
//! - `other` from the [`MOST`]th combination of labels on. `code` is then the
//!   class only, `5xx`.

use crate::front_door::quiet::Quiet;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// So many series `cave_http_requests_total` has at the most, and a few more
/// with the route `other`. The server has about 2300 methods of routes, and
/// most of them give one or two answers.
pub const MOST: usize = 5000;

/// What a client that has gone gets, in the log of nginx and here.
const GONE: u16 = 499;

/// The bounds that the client libraries of Prometheus have (`DefBuckets`).
const SECONDS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct Answered {
    method: &'static str,
    route: String,
    code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct Route {
    route: String,
}

#[derive(Clone)]
pub struct Requests {
    answered: Family<Answered, Counter>,
    series: Arc<AtomicUsize>,
    seconds: Family<Route, Histogram>,
    in_flight: Gauge,
    /// What the front door writes to the log about requests without a session.
    pub quiet: Arc<Quiet>,
}

impl Requests {
    pub fn register(registry: &mut Registry) -> Self {
        let requests = Self {
            answered: Family::default(),
            series: Arc::default(),
            seconds: Family::new_with_constructor(|| Histogram::new(SECONDS)),
            in_flight: Gauge::default(),
            quiet: Arc::default(),
        };
        registry.register(
            "cave_http_requests",
            "Requests to the front door, by method, pattern of the route and status; 499 is a \
             client that has gone before the answer",
            requests.answered.clone(),
        );
        registry.register(
            "cave_http_request_duration_seconds",
            "Time from a request to the front door to the beginning of the answer",
            requests.seconds.clone(),
        );
        registry.register(
            "cave_http_requests_in_flight",
            "Requests to the front door whose answer has not begun",
            requests.in_flight.clone(),
        );
        registry.register(
            "cave_log_lines_folded",
            "Requests without a session that the log counts in one line with others like them",
            requests.quiet.folded.clone(),
        );
        requests
    }

    fn count(&self, method: &'static str, route: String, code: u16) {
        let labels = Answered {
            method,
            route,
            code: code.to_string(),
        };
        // `get` keeps a lock that the other branch needs.
        let known = self.answered.get(&labels).map(|counter| counter.inc());
        if known.is_some() {
            return;
        }
        let labels = match self.series.fetch_add(1, Relaxed) {
            before if before < MOST => labels,
            _ => Answered {
                method,
                route: "other".into(),
                code: format!("{}xx", code / 100),
            },
        };
        self.answered.get_or_create(&labels).inc();
    }
}

/// Goes with a request, and says that a module has got it.
#[derive(Clone, Default)]
struct Reached(Arc<AtomicBool>);

/// Stands directly before the modules.
pub async fn reached(request: Request, next: Next) -> Response {
    if let Some(Reached(reached)) = request.extensions().get() {
        reached.store(true, Relaxed);
    }
    next.run(request).await
}

/// Stands before everything else.
pub async fn measure(
    State(requests): State<Requests>,
    mut request: Request,
    next: Next,
) -> Response {
    let route = request.extensions().get::<MatchedPath>();
    let mut open = Open::new(requests, request.method(), route);
    request.extensions_mut().insert(open.reached.clone());
    let response = next.run(request).await;
    open.status = Some(response.status());
    response
}

/// A request whose answer has not begun. It counts when it is dropped: also if
/// the client goes away, and nobody waits for the answer any more.
struct Open {
    requests: Requests,
    method: &'static str,
    route: Option<String>,
    reached: Reached,
    begun: Instant,
    status: Option<StatusCode>,
}

impl Open {
    fn new(requests: Requests, method: &Method, route: Option<&MatchedPath>) -> Self {
        requests.in_flight.inc();
        Self {
            requests,
            method: name_of(method),
            route: route.map(|route| route.as_str().to_owned()),
            reached: Reached::default(),
            begun: Instant::now(),
            status: None,
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.requests.in_flight.dec();
        // The front door says itself what a page of another origin may do.
        let is_answered = self.status.is_some_and(|status| status.is_success());
        let route = match (self.reached.0.load(Relaxed), self.route.take()) {
            (false, _) if self.method == "OPTIONS" && is_answered => "preflight".to_owned(),
            (false, _) => "refused".to_owned(),
            (true, None) => "none".to_owned(),
            (true, Some(route)) => route,
        };
        let seconds = self.begun.elapsed().as_secs_f64();
        let of = Route { route };
        self.requests.seconds.get_or_create(&of).observe(seconds);
        let code = match self.status {
            Some(status) => status.as_u16(),
            // A module has made a mistake. The client gets no answer, but it
            // has not gone.
            None if std::thread::panicking() => 500,
            None => GONE,
        };
        self.requests.count(self.method, of.route, code);
    }
}

/// A client can send any word as the method.
fn name_of(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        Method::TRACE => "TRACE",
        Method::CONNECT => "CONNECT",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_of_series_has_a_limit() {
        let mut registry = Registry::default();
        let requests = Requests::register(&mut registry);
        for number in 0..MOST + 500 {
            for code in [200, 503] {
                requests.count("GET", format!("/{number}"), code);
            }
        }
        let mut out = String::new();
        prometheus_client::encoding::prometheus_text::encode(&mut out, &registry).unwrap();
        let series = |of: &str| out.lines().filter(|line| line.contains(of)).count();
        assert_eq!(series("route=\"/"), MOST);
        assert_eq!(series("route=\"other\""), 2);
        // Nothing is left out, only its name.
        let other = MOST / 2 + 500;
        for class in ["2xx", "5xx"] {
            let labels = format!(r#"method="GET",route="other",code="{class}""#);
            let line = format!("cave_http_requests_total{{{labels}}} {other}\n");
            assert!(out.contains(&line), "{line}");
        }
        // Whoever is known already goes on.
        requests.count("GET", "/0".into(), 200);
        let first = Answered {
            method: "GET",
            route: "/0".into(),
            code: "200".into(),
        };
        assert_eq!(requests.answered.get_or_create(&first).get(), 2);
    }
}
