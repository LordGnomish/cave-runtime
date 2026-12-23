// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cavectl user`: what it sends, and where the passwords come from.

use httpmock::{Method, MockServer};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const PASSWORD: &str = "a long enough password";
const ANOTHER: &str = "another password, as long";

/// Runs `cavectl user` with `typed` on its standard input.
fn user(server: &MockServer, args: &[&str], typed: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cavectl"));
    let mut child = command
        .args(["--server", &server.base_url(), "--token", "a-token", "user"])
        .args(args)
        .env_remove("CAVE_SERVER")
        .env_remove("CAVE_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It can have ended already, with an error.
    let _ = child.stdin.take().unwrap().write_all(typed.as_bytes());
    child.wait_with_output().unwrap()
}

fn sends(args: &[&str], typed: &str, method: Method, path: &str, body: Option<Value>) {
    let server = MockServer::start();
    let mock = server.mock(|when, then| {
        let when = when.method(method).path(path);
        if let Some(body) = body {
            when.json_body(body);
        }
        then.status(204);
    });
    let output = user(&server, args, typed);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {said}");
    assert_eq!(mock.calls(), 1, "{args:?}");
    let shown = [output.stdout, output.stderr].concat();
    let shown = String::from_utf8(shown).unwrap();
    assert!(!shown.contains(PASSWORD) && !shown.contains(ANOTHER));
}

#[test]
fn every_command_asks_for_its_route() {
    let one = format!("{PASSWORD}\n");
    let two = format!("{PASSWORD}\n{ANOTHER}\n");
    let user = "/api/auth/users";
    let ada = |what: &str| format!("{user}/ada{what}");
    sends(
        &["add", "ada", "--role", "viewer"],
        &one,
        Method::POST,
        user,
        Some(json!({
            "name": "ada", "email": "", "roles": ["viewer"], "tenant": null, "password": PASSWORD,
        })),
    );
    sends(
        &[
            "add",
            "ada",
            "--role",
            "tenant_admin,auditor",
            "--tenant",
            "acme",
            "--email",
            "ada@example.com",
        ],
        &one,
        Method::POST,
        user,
        Some(json!({
            "name": "ada", "email": "ada@example.com", "roles": ["tenant_admin", "auditor"],
            "tenant": "acme", "password": PASSWORD,
        })),
    );
    sends(
        &["passwd", "ada"],
        &one,
        Method::POST,
        &ada("/password"),
        Some(json!({ "password": PASSWORD })),
    );
    sends(
        &["passwd", "ada", "--own"],
        &two,
        Method::POST,
        "/api/auth/password",
        Some(json!({ "name": "ada", "present": PASSWORD, "new": ANOTHER })),
    );
    sends(
        &["roles", "ada", "--role", "developer"],
        "",
        Method::POST,
        &ada("/roles"),
        Some(json!({ "roles": ["developer"], "tenant": null })),
    );
    sends(
        &["disable", "ada"],
        "",
        Method::POST,
        &ada("/disable"),
        None,
    );
    sends(&["enable", "ada"], "", Method::POST, &ada("/enable"), None);
    sends(
        &["sign-out", "ada"],
        "",
        Method::DELETE,
        &ada("/sessions"),
        None,
    );
    sends(&["remove", "ada"], "", Method::DELETE, &ada(""), None);
}

#[test]
fn the_list_has_the_roles_of_everybody() {
    let server = MockServer::start();
    let ada = json!({
        "name": "ada", "email": "ada@example.com", "roles": ["tenant_admin", "auditor"],
        "tenant": "acme", "disabled": true, "added": 1_000_000_000, "sessions": 2,
    });
    server.mock(|when, then| {
        when.method(Method::GET).path("/api/auth/users");
        then.status(200).json_body(json!([ada]));
    });
    let output = user(&server, &["list"], "");
    let shown = String::from_utf8(output.stdout).unwrap();
    for part in [
        "ada",
        "tenant_admin, auditor",
        "acme",
        "2001-09-09",
        "disabled",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // A program gets what the server says.
    let output = user(&server, &["list", "--format", "json"], "");
    let shown: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(shown, json!([ada]));
}

/// For a script: the file is one that only its owner reads.
#[test]
fn a_password_can_be_in_a_file() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(&file, format!("{PASSWORD}\n")).unwrap();
    let file = file.path().to_str().unwrap();
    sends(
        &["passwd", "ada", "--password-file", file],
        "something else",
        Method::POST,
        "/api/auth/users/ada/password",
        Some(json!({ "password": PASSWORD })),
    );
}

#[test]
fn without_a_password_nothing_is_sent() {
    let server = MockServer::start();
    let any = server.mock(|when, then| {
        when.path_includes("/");
        then.status(204);
    });
    for (args, typed) in [
        (&["add", "ada", "--role", "viewer"][..], ""),
        (&["passwd", "ada"], "\n"),
        (&["passwd", "ada", "--own"], "only the present one\n"),
        // It would be another path.
        (&["remove", "ada/../admin"], ""),
        (&["remove", ""], ""),
        // A person without a role can do nothing.
        (&["add", "ada"], PASSWORD),
    ] {
        let output = user(&server, args, typed);
        assert!(!output.status.success(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
    assert_eq!(any.calls(), 0);
}

/// A server can say that another one leads. A password is for the one that was
/// named.
#[test]
fn a_password_goes_to_no_other_server() {
    let [named, other] = [MockServer::start(), MockServer::start()];
    let elsewhere = other.mock(|when, then| {
        when.path_includes("/");
        then.status(204);
    });
    let there = other.base_url();
    let asked = named.mock(|when, then| {
        when.path_includes("/");
        then.status(503).header("Location", &there);
    });
    let typed = format!("{PASSWORD}\n{ANOTHER}\n");
    let commands = [
        &["add", "ada", "--role", "viewer"][..],
        &["passwd", "ada"],
        &["passwd", "ada", "--own"],
    ];
    for args in commands {
        let output = user(&named, args, &typed);
        assert_eq!(output.status.code(), Some(6), "{args:?}");
    }
    assert_eq!((asked.calls(), elsewhere.calls()), (3, 0));
}

#[test]
fn the_reason_of_the_server_is_shown() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/api/auth/users/admin");
        then.status(409)
            .json_body(json!({ "error": "nobody would be left" }));
    });
    let output = user(&server, &["remove", "admin"], "");
    assert_eq!(output.status.code(), Some(5));
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains("nobody would be left"), "{said}");
}
