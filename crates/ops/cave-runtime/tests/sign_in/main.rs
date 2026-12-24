// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! People sign in to the program: every test starts it with a home folder of
//! its own, and asks it over HTTP as a browser, `docker` or `cavectl` does.
#![cfg(unix)]

#[path = "../first_start/browser.rs"]
mod browser;
mod browsers;
mod docker;
mod numbers;
mod outside;
mod people;
mod portal;
#[path = "../first_start/server.rs"]
#[allow(dead_code)]
mod server;
mod sessions;
mod tries;

use browser::{Browser, FORM, SignInForm, form, header, location};
use serde_json::Value;
use server::{Server, program};
use std::fs;
use tempfile::TempDir;

/// What a viewer may read.
const TO_READ: &str = "/api/v1/namespaces";
const PASSWORD: &str = "a long enough password";
const ANOTHER: &str = "another password, as long";
const OF_THE_ADMINISTRATOR: &str = "what the administrator has chosen";
const JSON: &str = "Content-Type: application/json\r\n";

/// A server whose administrator has signed in once, and their password.
fn first_start() -> (TempDir, Server, String) {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    first_sign_in(&home, &server);
    (home, server, OF_THE_ADMINISTRATOR.into())
}

/// The first administrator changes the password that the server has made.
fn first_sign_in(home: &TempDir, server: &Server) {
    let made = first_password(home);
    let mut browser = Browser::new(server);
    let form = browser.sign_in_form("/");
    let (status, page) = form.send(server, "admin", &made, None);
    assert_eq!(status, 200, "{page}");
    assert!(page.contains(r#"name="new_password""#), "{page}");
    let (status, answer) = form.send(server, "admin", &made, Some(OF_THE_ADMINISTRATOR));
    assert_eq!(status, 303, "{answer}");
}

fn first_password(home: &TempDir) -> String {
    let file = home.path().join(".cave/first-admin.password");
    fs::read_to_string(file).unwrap().trim_end().to_owned()
}

/// The answer to somebody who fills in the sign-in page.
fn try_to_sign_in(server: &Server, name: &str, password: &str) -> (u16, String) {
    Browser::new(server).sign_in("/", name, password)
}

/// The headers of a browser that is signed in.
fn sign_in(server: &Server, name: &str, password: &str) -> String {
    let mut browser = Browser::new(server);
    let (status, answer) = browser.sign_in("/", name, password);
    assert_eq!(status, 302, "{answer}");
    assert!(
        browser.cookies.contains_key("__Host-cave_session"),
        "{answer}"
    );
    browser.headers()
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
