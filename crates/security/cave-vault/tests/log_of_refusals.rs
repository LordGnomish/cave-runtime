// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The log says why a request was refused. Alone in its program: the log is one
//! for all tests of a program.

mod common;

use common::Vault;
use serde_json::json;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing::Level;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(text)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    /// The lines since the last call.
    fn lines(&self) -> Vec<String> {
        let text = std::mem::take(&mut *self.0.lock().unwrap());
        let text = String::from_utf8(text).unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

#[tokio::test]
async fn the_log_says_why_a_request_was_refused() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(Level::DEBUG)
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let vault = Vault::open().await;
    let hcl = r#"path "secret/a" {
                   capabilities = ["read", "update", "create"]
                   denied_parameters = { "owner" = [] }
                 }
                 path "sys/seal" { capabilities = ["update"] }
                 path "auth/*" { capabilities = ["update"] }"#;
    let token = vault.with_policy("reader", hcl).await;
    log.lines();
    for (method, path, body, expected) in [
        (
            "DELETE",
            "secret/a",
            json!({}),
            vec!["secret/a", "delete", "reader"],
        ),
        (
            "GET",
            "secret/b%0Ac",
            json!({}),
            vec![r"secret/b\nc", "read"],
        ),
        ("POST", "sys/seal", json!({}), vec!["sys/seal", "sudo"]),
        (
            "POST",
            "secret/a",
            json!({"owner": "x"}),
            vec!["secret/a", "owner"],
        ),
        (
            "POST",
            "auth/token/create",
            json!({"policies": ["other"]}),
            vec!["auth/token/create", "other"],
        ),
        (
            "POST",
            "auth/token/create",
            json!({"period": "1h"}),
            vec!["auth/token/create", "sudo"],
        ),
        (
            "POST",
            "auth/approle/role/a",
            json!({"token_policies": ["other"]}),
            vec!["auth/approle/role/a", "other"],
        ),
    ] {
        let (status, answer) = vault.ask(method, path, &token, body).await;
        assert_eq!(status, 403);
        assert_eq!(answer["errors"], json!(["permission denied"]));
        let lines = log.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        for word in expected {
            assert!(lines[0].contains(word), "{word}: {}", lines[0]);
        }
        assert!(lines[0].contains("DEBUG") && !lines[0].contains(&token));
    }
    let unknown = "not-a-token-of-this-vault";
    assert_eq!(
        vault.status("GET", "secret/a", unknown, json!({})).await,
        403
    );
    let lines = log.lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("secret/a") && !lines[0].contains(unknown));
}
