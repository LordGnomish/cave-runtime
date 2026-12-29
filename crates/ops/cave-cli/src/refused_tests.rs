// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An answer that is not 2xx is an error, whichever verb asked.
//!
//! The verbs come from the parser, so one that is added is covered as well.

use super::{Cli, run};
use axum::Router;
use axum::http::StatusCode;
use clap::{Arg, Command, CommandFactory, Parser};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Verbs that do their work without the server.
const LOCAL: &[&str] = &["bench", "falco", "local-llm", "parity init"];

/// A value the verb takes for an argument it cannot do without.
fn value_for(arg: &Arg) -> String {
    match arg.get_id().as_str() {
        "file" | "password_file" => concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into(),
        "filename" => concat!(env!("CARGO_MANIFEST_DIR"), "/tests/manifests/one.yaml").into(),
        "json" => "{}".into(),
        "resource" => "pods".into(),
        _ => "1".into(),
    }
}

fn takes_a_manifest(command: &Command) -> bool {
    command
        .get_arguments()
        .any(|arg| arg.get_id() == "filename")
}

/// A command line for every verb below `command`, with the arguments it needs.
pub(super) fn command_lines(command: &Command, path: &[String], lines: &mut Vec<Vec<String>>) {
    for sub in command.get_subcommands() {
        let path = [path, &[sub.get_name().to_owned()]].concat();
        command_lines(sub, &path, lines);
    }
    if command.has_subcommands() || LOCAL.iter().any(|verb| path.join(" ").starts_with(verb)) {
        return;
    }
    let mut line = path.to_vec();
    for arg in command.get_arguments() {
        // `--content` is one of two, and the verb wants either. So is a password
        // from a file, which can be typed instead, and what `delete` calls the
        // object: its name, or a file.
        let id = arg.get_id().as_str();
        let one_of_two = matches!(id, "content" | "password_file")
            || matches!(id, "resource" | "name") && takes_a_manifest(command);
        if !arg.is_required_set() && !one_of_two {
            continue;
        }
        if let Some(long) = arg.get_long() {
            line.push(format!("--{long}"));
        }
        line.push(value_for(arg));
    }
    lines.push(line);
}

#[tokio::test]
async fn every_verb_reports_an_answer_that_is_not_2xx() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let app = Router::new().fallback(move || {
        count.fetch_add(1, Ordering::SeqCst);
        async { (StatusCode::INTERNAL_SERVER_ERROR, "the reason") }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut lines = Vec::new();
    command_lines(&Cli::command(), &[], &mut lines);
    let mut silent = Vec::new();
    for line in &lines {
        let args = ["cavectl", "--server", &url].map(String::from);
        let cli = Cli::try_parse_from(args.iter().chain(line)).unwrap_or_else(|e| panic!("{e}"));
        let before = asked.load(Ordering::SeqCst);
        let result = run(cli).await;
        assert_ne!(
            asked.load(Ordering::SeqCst),
            before,
            "asks nobody: {line:?}"
        );
        match result.map_err(|e| format!("{e:#}")) {
            Err(e) if e.contains("500") && e.contains("the reason") => {}
            other => silent.push(format!("{}: {other:?}", line.join(" "))),
        }
    }
    assert!(!lines.is_empty());
    assert!(silent.is_empty(), "\n{}", silent.join("\n"));
}

/// etcd's gateway answers with JSON; what a person needs of it is the message.
#[tokio::test]
async fn the_message_of_an_error_in_json_is_what_is_shown() {
    for (body, shown) in [
        (
            r#"{"code":5,"message":"etcdserver: requested lease not found"}"#,
            "HTTP 404 Not Found: etcdserver: requested lease not found",
        ),
        // Without such a message the answer is shown as it is.
        (
            r#"{"code":5,"message":""}"#,
            r#"HTTP 404 Not Found: {"code":5,"message":""}"#,
        ),
        (
            r#"{"error":"none"}"#,
            r#"HTTP 404 Not Found: {"error":"none"}"#,
        ),
        ("no JSON", "HTTP 404 Not Found: no JSON"),
    ] {
        let app = Router::new().fallback(move || async move { (StatusCode::NOT_FOUND, body) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let line = [
            "cavectl", "--server", &url, "etcd", "put", "k", "v", "--lease", "7",
        ];
        let error = run(Cli::try_parse_from(line).unwrap()).await.unwrap_err();
        assert_eq!(error.to_string(), shown);
    }
}
