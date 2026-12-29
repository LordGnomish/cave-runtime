// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a script sees when a command does not do what it was asked to: a
//! message on standard error, nothing on standard output, and an exit code
//! that is not 0. The codes are the ones `cavectl::exit_code` lists.

use httpmock::MockServer;
use std::path::Path;
use std::process::{Command, Output};

fn cavectl(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cavectl"));
    command
        .args(args)
        .env_remove("CAVE_SERVER")
        .env_remove("CAVE_TOKEN");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Asserts that the command failed with `code`, and returns what it said.
fn failed(output: &Output, code: i32) -> String {
    let message = stderr(output);
    assert_eq!(output.status.code(), Some(code), "{message}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "", "{message}");
    message
}

#[test]
fn an_answer_that_is_not_2xx_ends_in_an_error() {
    let server = MockServer::start();
    for (status, code) in [
        (304, 1),
        (400, 1),
        (401, 3),
        (403, 3),
        (404, 4),
        (409, 5),
        (422, 1),
        (500, 6),
        (503, 6),
    ] {
        let mut mock = server.mock(|when, then| {
            when.path("/health");
            then.status(status).body("why it was refused");
        });
        let output = cavectl(&["--server", &server.base_url(), "status", "health"])
            .output()
            .unwrap();
        mock.delete();
        let message = failed(&output, code);
        assert!(message.contains(&status.to_string()), "{message}");
        // An answer of 304 has no body.
        assert!(
            status == 304 || message.contains("why it was refused"),
            "{message}"
        );
        assert_eq!(message.lines().count(), 1, "{message}");
    }
}

#[test]
fn a_refused_token_still_says_where_to_put_one() {
    let server = MockServer::start();
    for status in [401, 403] {
        let mut mock = server.mock(|when, then| {
            when.path("/health");
            then.status(status);
        });
        let output = cavectl(&["--server", &server.base_url(), "status", "health"])
            .output()
            .unwrap();
        mock.delete();
        let message = failed(&output, 3);
        assert!(
            message.contains("CAVE_TOKEN") && message.contains("--token"),
            "{message}"
        );
    }
}

/// The server answers with its styled page where it has no such path. That is
/// for browsers; here the path itself says what is missing.
#[test]
fn a_web_page_is_not_printed_as_the_reason() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/health");
        then.status(404)
            .header("content-type", "text/html; charset=utf-8")
            .body("<!doctype html><title>404</title>");
    });
    let output = cavectl(&["--server", &server.base_url(), "status", "health"])
        .output()
        .unwrap();
    let message = failed(&output, 4);
    assert!(
        message.contains("404") && message.contains("/health"),
        "{message}"
    );
    assert!(!message.contains("<!doctype"), "{message}");
}

#[test]
fn an_answer_of_2xx_ends_in_0_and_leaves_standard_error_empty() {
    let server = MockServer::start();
    for status in [200, 201, 204] {
        let mut mock = server.mock(|when, then| {
            when.path("/health");
            then.status(status);
        });
        let output = cavectl(&["--server", &server.base_url(), "status", "health"])
            .output()
            .unwrap();
        mock.delete();
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(stderr(&output), "");
    }
}

#[test]
fn a_server_that_is_not_there_is_an_unavailable_one() {
    // A port that was free a moment ago.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let output = cavectl(&["--server", &url, "status", "health"])
        .output()
        .unwrap();
    let message = failed(&output, 6);
    assert!(message.contains(&url), "{message}");
}

#[test]
fn an_address_that_is_none_is_not_a_missing_server() {
    let output = cavectl(&["--server", "localhost", "status", "health"])
        .output()
        .unwrap();
    failed(&output, 1);
}

#[test]
fn parity_init_fails_where_it_writes_nothing() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("parity_init");
    std::fs::create_dir_all(&dir).unwrap();

    let output = cavectl(&["parity", "init", "--upstream", "no-slash"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(failed(&output, 1).contains("org/repo"));
    assert!(!dir.join("parity.manifest.toml").exists());

    let output = cavectl(&["parity", "init", "--upstream", "org/repo"])
        .args(["--output", "missing/parity.manifest.toml"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(failed(&output, 1).contains("missing/parity.manifest.toml"));
}

#[test]
fn parity_init_writes_the_version_it_is_given() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("parity_init_version");
    std::fs::create_dir_all(&dir).unwrap();
    let output = cavectl(&["parity", "init", "--upstream", "org/repo"])
        .args(["--version", "v1.2.3"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let written = std::fs::read_to_string(dir.join("parity.manifest.toml")).unwrap();
    assert!(written.contains("version = \"v1.2.3\""), "{written}");
}

/// `cavectl local-llm daemon start` runs another program in the foreground and
/// ends when that one does.
#[cfg(unix)]
#[test]
fn a_daemon_that_fails_is_not_a_success() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("daemon");
    std::fs::create_dir_all(&dir).unwrap();
    let daemon = dir.join("cave-local-llm-daemon");
    for (script, succeeds) in [
        ("#!/bin/sh\nexit 7\n", false),
        ("#!/bin/sh\nexit 0\n", true),
    ] {
        std::fs::write(&daemon, script).unwrap();
        std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = cavectl(&["local-llm", "daemon", "start"])
            .env("PATH", &dir)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), succeeds, "{script}");
        assert_eq!(stderr(&output).contains('7'), !succeeds, "{script}");
    }
}
