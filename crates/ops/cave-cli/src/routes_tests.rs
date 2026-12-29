// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Every verb asks for something that the server has.
//!
//! The verbs come from the parser and the routes from the list that the tests
//! of the server hold against its routers, so nothing here is written twice.

use super::refused_tests::command_lines;
use super::{Cli, run};
use axum::Router;
use axum::extract::Request;
use clap::{CommandFactory, Parser};
use parking_lot::Mutex;
use std::sync::Arc;

const ROUTES: &str = include_str!("../../cave-runtime/tests/fixtures/routes.txt");

/// Whether `route` takes `path`: `{name}` is one part, and `{*name}` the rest.
fn takes(route: &str, path: &str) -> bool {
    let (mut route, mut path) = (route.split('/'), path.split('/'));
    loop {
        match (route.next(), path.next()) {
            (None, None) => return true,
            (Some(part), Some(_)) if part.starts_with("{*") => return true,
            (Some(part), Some(given)) if part.starts_with('{') => {
                if given.is_empty() {
                    return false;
                }
            }
            (Some(part), Some(given)) if part == given => {}
            _ => return false,
        }
    }
}

fn is_there(method: &str, path: &str) -> bool {
    ROUTES.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some(method) && words.next().is_some_and(|route| takes(route, path))
    })
}

#[tokio::test]
async fn every_verb_asks_for_a_route_that_the_server_has() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let list = asked.clone();
    let app = Router::new().fallback(move |request: Request| {
        let asked = (
            request.method().to_string(),
            request.uri().path().to_owned(),
        );
        list.lock().push(asked);
        async { "{}" }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut lines = Vec::new();
    command_lines(&Cli::command(), &[], &mut lines);
    let mut nowhere = Vec::new();
    for line in &lines {
        let args = ["cavectl", "--server", &url].map(String::from);
        let cli = Cli::try_parse_from(args.iter().chain(line)).unwrap_or_else(|e| panic!("{e}"));
        // What the verb makes of the answer is not the subject here.
        let _ = run(cli).await;
        for (method, path) in std::mem::take(&mut *asked.lock()) {
            if !is_there(&method, &path) {
                nowhere.push(format!("{}: {method} {path}", line.join(" ")));
            }
        }
    }
    assert!(
        nowhere.is_empty(),
        "{}\n{}",
        nowhere.len(),
        nowhere.join("\n")
    );
}

/// The two verbs of `auth` that the server has a route for.
#[test]
fn what_has_worked_is_still_a_command() {
    for verb in ["sessions", "users"] {
        let said = Cli::try_parse_from(["cavectl", "auth", verb]);
        assert!(said.is_ok(), "{verb}");
    }
}

#[test]
fn a_part_in_braces_takes_one_part_and_a_star_the_rest() {
    assert!(takes("/a/{id}/b", "/a/1/b"));
    assert!(!takes("/a/{id}/b", "/a/1/2/b"));
    assert!(!takes("/a/{id}", "/a/"));
    assert!(takes("/a/{*rest}", "/a/1/2"));
    assert!(!takes("/a", "/a/1"));
}
