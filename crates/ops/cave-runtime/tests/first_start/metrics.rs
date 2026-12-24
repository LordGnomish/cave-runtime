// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The numbers of the server, as Prometheus on the same computer reads them.

use crate::server::{Server, program};
use tempfile::TempDir;

#[test]
fn the_token_at_this_computer_reads_the_numbers() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    assert_eq!(server.get("/metrics", None).0, 401);
    assert_eq!(server.get("/healthz", None).0, 200);

    let token = std::fs::read_to_string(server.token_file(&home.path().join(".cave"))).unwrap();
    let (status, numbers) = server.get("/metrics", Some(token.trim()));
    assert_eq!(status, 200, "{numbers}");
    let one = r#"cave_http_requests_total{method="GET",route="/healthz",code="200"} 1"#;
    assert!(numbers.lines().any(|line| line == one), "{numbers}");
    assert!(numbers.contains("\n# TYPE cave_runtime_build_info gauge\n"));
    // What the server itself has made is in no number.
    assert!(!numbers.contains(token.trim()));
}
