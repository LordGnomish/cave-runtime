// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What asks whether the server is there has no token.

use crate::server::{NEEDS_A_TOKEN, Server, program};
use tempfile::TempDir;

#[test]
fn two_paths_say_how_it_is_and_nothing_else() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    for path in ["/healthz", "/readyz", "/healthz?verbose"] {
        for token in [None, Some("not-a-token")] {
            assert_eq!(server.get(path, token), (200, "ok".into()), "{path}");
        }
    }
}

#[test]
fn a_path_that_only_looks_like_them_needs_a_token() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    for path in [
        "/healthz/",
        "/healthz/etcd",
        "/healthz/../api/v1/namespaces",
        "/healthzz",
        "/healthz;x",
        "/healthz%2f",
        "/%68ealthz",
        "//healthz",
        "/Healthz",
        "/api/healthz",
        "/readyz/",
        "/readyz/ping",
        "/readyzz",
        "/livez",
        "/livez/",
        "/livez/ping",
        "/live",
        "/health",
        "/ready",
        "/api/health",
        "/api/modules",
        "/api/parity",
        "/api/portal/health",
        "/api/portal/runtime/progress",
        "/version",
        "/metrics",
        NEEDS_A_TOKEN,
    ] {
        let (status, body) = server.get(path, None);
        assert_eq!(status, 401, "{path}: {body}");
    }
}
