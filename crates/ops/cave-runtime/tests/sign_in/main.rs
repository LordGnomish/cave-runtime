// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! People sign in to the program: every test starts it with a home folder of
//! its own, and asks it over HTTP as a browser, `docker` or `cavectl` does.
#![cfg(unix)]

mod docker;
mod numbers;
mod people;
#[path = "../first_start/server.rs"]
#[allow(dead_code)]
mod server;
mod sessions;
mod tries;

use serde_json::Value;
use server::{Server, program};
use std::fs;
use tempfile::TempDir;

/// What a viewer may read.
const TO_READ: &str = "/api/v1/namespaces";
const PASSWORD: &str = "a long enough password";
const ANOTHER: &str = "another password, as long";
const FORM: &str = "Content-Type: application/x-www-form-urlencoded\r\n";
const JSON: &str = "Content-Type: application/json\r\n";

/// A server, and the password of the administrator it has made.
fn first_start() -> (TempDir, Server, String) {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let password = first_password(&home);
    (home, server, password)
}

fn first_password(home: &TempDir) -> String {
    let file = home.path().join(".cave/first-admin.password");
    fs::read_to_string(file).unwrap().trim_end().to_owned()
}

/// Fields of a form, written as a browser writes them.
fn form(fields: &[(&str, &str)]) -> String {
    let escaped = |text: &str| -> String {
        let one = |byte: u8| match byte {
            b if b.is_ascii_alphanumeric() => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        };
        text.bytes().map(one).collect()
    };
    let field = |(name, value): &(&str, &str)| format!("{name}={}", escaped(value));
    fields.iter().map(field).collect::<Vec<_>>().join("&")
}

/// The answer to somebody who fills in the sign-in page.
fn try_to_sign_in(server: &Server, name: &str, password: &str) -> (u16, String) {
    let fields = form(&[("username", name), ("password", password)]);
    server.ask("POST", "/api/auth/login", FORM, &fields)
}

/// The line that a browser sends after that.
fn sign_in(server: &Server, name: &str, password: &str) -> String {
    let (status, answer) = try_to_sign_in(server, name, password);
    assert_eq!(status, 303, "{answer}");
    let (_, rest) = answer.split_once("cave_session=").unwrap();
    let (token, _) = rest.split_once(';').unwrap();
    format!("Cookie: cave_session={token}\r\n")
}

fn status(server: &Server, path: &str, who: &str) -> u16 {
    server.ask("GET", path, who, "").0
}

fn json(answer: &str) -> Value {
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {answer}"))
}

/// The administrator asks for something with JSON.
fn admin(server: &Server, who: &str, method: &str, path: &str, body: &str) -> (u16, String) {
    server.ask(method, path, &format!("{who}{JSON}"), body)
}

/// Adds somebody with [`PASSWORD`].
fn add(server: &Server, who: &str, name: &str, role: &str) {
    let person = serde_json::json!({ "name": name, "roles": [role], "password": PASSWORD });
    let (status, answer) = admin(server, who, "POST", "/api/auth/users", &person.to_string());
    assert_eq!(status, 201, "{answer}");
}
