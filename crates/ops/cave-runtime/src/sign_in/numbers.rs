// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `GET /api/auth/metrics`: how the sign-ins go, in the text format of
//! Prometheus. The names are those that `observability/alerts/cave-auth.yml`
//! asks for. No name of a person and no address is in it.

use super::{Refused, SignIn};
use axum::Router;
use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What has become of the names and passwords that were sent, since the start.
#[derive(Default)]
pub struct Counts {
    good: AtomicU64,
    wrong: AtomicU64,
    /// Nobody has looked at these.
    busy: AtomicU64,
    failed: AtomicU64,
}

impl Counts {
    pub fn count(&self, refused: Option<&Refused>) {
        let one_more = match refused {
            None => &self.good,
            Some(Refused::Wrong) => &self.wrong,
            Some(Refused::TooMany) => &self.busy,
            Some(Refused::Nobody | Refused::Failed) => &self.failed,
        };
        one_more.fetch_add(1, Relaxed);
    }
}

pub fn router() -> Router<Arc<SignIn>> {
    Router::new().route("/api/auth/metrics", get(show))
}

async fn show(State(server): State<Arc<SignIn>>) -> impl IntoResponse {
    let kind = [(header::CONTENT_TYPE, "text/plain; version=0.0.4")];
    (kind, written(&server))
}

fn written(server: &SignIn) -> String {
    let mut text = String::new();
    let mut family = |name: &str, kind: &str, help: &str, lines: &[(&str, u64)]| {
        // To write into a text does not fail.
        let _ = writeln!(text, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for (labels, value) in lines {
            let _ = writeln!(text, "{name}{labels} {value}");
        }
    };
    let Counts {
        good,
        wrong,
        busy,
        failed,
    } = &server.counts;
    family(
        "cave_auth_login_total",
        "counter",
        "Names and passwords that were sent to sign in",
        &[
            (
                r#"{realm="cave-runtime",outcome="success"}"#,
                good.load(Relaxed),
            ),
            (
                r#"{realm="cave-runtime",outcome="failure",reason="wrong"}"#,
                wrong.load(Relaxed),
            ),
            (
                r#"{realm="cave-runtime",outcome="failure",reason="busy"}"#,
                busy.load(Relaxed),
            ),
            (
                r#"{realm="cave-runtime",outcome="failure",reason="server"}"#,
                failed.load(Relaxed),
            ),
        ],
    );
    let numbers = server
        .gate
        .people()
        .and_then(|people| people.numbers().ok());
    family(
        "cave_auth_realm_up",
        "gauge",
        "Whether people can sign in: 0 if the server has no people",
        &[(r#"{realm="cave-runtime"}"#, numbers.is_some().into())],
    );
    // Without the people nobody knows how many there are.
    if let Some(numbers) = numbers {
        let people = [("", numbers.people as u64)];
        family("cave_auth_people", "gauge", "People who are kept", &people);
        family(
            "cave_auth_sessions",
            "gauge",
            "Sessions that go on",
            &[
                (r#"{kind="portal"}"#, numbers.portal as u64),
                (r#"{kind="registry"}"#, numbers.registry as u64),
            ],
        );
    }
    text
}
