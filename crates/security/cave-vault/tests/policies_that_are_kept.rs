// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A policy is refused when it is written if this server cannot keep it, and
//! the log says why a request was refused.

mod common;

use common::Vault;
use serde_json::json;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing::Level;

#[tokio::test]
async fn a_policy_that_this_server_cannot_keep_is_refused() {
    let vault = Vault::open().await;
    for (rule, named) in [
        (r#"min_wrapping_ttl = "1m""#, "min_wrapping_ttl"),
        (r#"max_wrapping_ttl = "1m""#, "max_wrapping_ttl"),
        (r#"pagination_limit = 10"#, "pagination_limit"),
        (r#"expiration = "2027-01-01T00:00:00Z""#, "expiration"),
        (r#"mfa_methods = ["a"]"#, "mfa_methods"),
        (r#"control_group = { ttl = "1h" }"#, "control_group"),
        (r#"control_group { ttl = "1h" }"#, "control_group"),
        (
            r#"list_scan_response_keys_filter_path = "a""#,
            "list_scan_response_keys_filter_path",
        ),
        (r#""denied_parameters" = { "a" = [] }"#, "denied_parameters"),
        (r#"denied_parameter = { "a" = [] }"#, "denied_parameter"),
    ] {
        let hcl = format!(r#"path "secret/a" {{ capabilities = ["read"] {rule} }}"#);
        let body = json!({"policy": hcl});
        let (status, answer) = vault
            .ask("POST", "sys/policies/acl/p", &vault.root, body)
            .await;
        assert_eq!(status, 400, "{rule}");
        let answer = answer["errors"][0].as_str().unwrap();
        assert!(
            answer.contains(named) && answer.contains("secret/a"),
            "{answer}"
        );
    }
    for path in ["secret/{{identity.entity.id}}/*", "secret/+*"] {
        let hcl = format!(r#"path "{path}" {{ capabilities = ["deny"] }}"#);
        let body = json!({"policy": hcl});
        let status = vault.status("POST", "sys/policies/acl/p", &vault.root, body);
        assert_eq!(status.await, 400, "{path}");
    }
    let good = r#"path "secret/a" {
        comment = "min_wrapping_ttl = 1"
        capabilities = ["create"]
        min_wrapping_ttl = 0
        allowed_parameters = { "expiration" = [], "b" = [] }
        required_parameters = ["b"]
    }"#;
    let body = json!({"policy": good});
    let (status, answer) = vault
        .ask("POST", "sys/policies/acl/p", &vault.root, body)
        .await;
    assert_eq!(status, 200, "{answer}");
}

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
    let _guard = tracing::subscriber::set_default(subscriber);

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

/// Some settings have two names. A rule about one is about the other as well.
#[tokio::test]
async fn a_rule_about_a_setting_is_about_all_its_names() {
    let vault = Vault::open().await;
    for path in ["auth/userpass/users/a", "auth/approle/role/a"] {
        for (rule, expected) in [
            (r#"denied_parameters = { "NAME" = [] }"#, 403),
            (
                r#"allowed_parameters = { "NAME" = [], "password" = [] }"#,
                200,
            ),
            (r#"required_parameters = ["NAME"]"#, 200),
        ] {
            for (ruled, sent) in [
                ("policies", "token_policies"),
                ("token_policies", "policies"),
            ] {
                let rule = rule.replace("NAME", ruled);
                let hcl = format!(r#"path "auth/*" {{ capabilities = ["update"] {rule} }}"#);
                let token = vault.with_policy("rule", &hcl).await;
                let mut body = json!({sent: ["rule"]});
                if path.contains("userpass") {
                    body["password"] = json!("one");
                }
                let (status, answer) = vault.ask("POST", path, &token, body).await;
                assert_eq!(status, expected, "{path} {rule} {sent}: {answer}");
            }
        }
    }
    let hcl = r#"path "auth/*" { capabilities = ["update"]
                                 denied_parameters = { "token_period" = [] } }"#;
    let token = vault.with_policy("rule", hcl).await;
    let body = json!({"period": "1h"});
    let status = vault.status("POST", "auth/approle/role/a", &token, body);
    assert_eq!(status.await, 403);
}
