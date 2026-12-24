// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `docker login` with the name and the password of a person.

use crate::*;
use base64::{Engine, engine::general_purpose::STANDARD};

/// What the server answers to `docker login`.
fn login(server: &Server, name: &str, password: &str, more: &str) -> (u16, String) {
    let basic = STANDARD.encode(format!("{name}:{password}"));
    let path = format!("/service/token?service=cave-registry&scope=repository:a/b:push{more}");
    let headers = format!("Authorization: Basic {basic}\r\n");
    server.ask("GET", &path, &headers, "")
}

fn renew(server: &Server, refresh: &str) -> (u16, String) {
    let fields = form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("scope", "repository:a/b:push"),
    ]);
    server.ask("POST", "/service/token", FORM, &fields)
}

/// Whether the token is good for a push.
fn pushes(server: &Server, token: &str) -> bool {
    let headers = format!("Authorization: Bearer {token}\r\n");
    let path = "/v2/a/b/blobs/uploads/";
    match server.ask("POST", path, &headers, "").0 {
        202 => true,
        401 => false,
        status => panic!("{status}"),
    }
}

#[test]
fn a_sign_in_at_the_registry_ends_with_the_person() {
    let (home, server, password) = first_start();
    let who = sign_in(&server, "admin", &password);
    add(&server, &who, "ada", "developer");
    assert_eq!(login(&server, "ada", ANOTHER, "").0, 401);

    let (status, answer) = login(&server, "ada", PASSWORD, "&offline_token=true");
    assert_eq!(status, 200, "{answer}");
    let answer = json(&answer);
    let refresh = answer["refresh_token"].as_str().unwrap();
    let token = answer["token"].as_str().unwrap();
    assert!(pushes(&server, token));
    assert_eq!(renew(&server, refresh).0, 200);
    // Without the question for a refresh token there is none, and no session.
    let (_, answer) = login(&server, "ada", PASSWORD, "");
    let short = json(&answer);
    assert!(short["refresh_token"].is_null());
    let short = short["token"].as_str().unwrap();
    assert!(pushes(&server, short));
    let ada = sign_in(&server, "ada", PASSWORD);
    let (_, answer) = server.ask("GET", "/api/auth/sessions", &ada, "");
    let kinds = json(&answer);
    let kinds: Vec<_> = kinds
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["kind"])
        .collect();
    assert_eq!(kinds, ["registry", "portal"]);

    let path = "/api/auth/users/ada/disable";
    assert_eq!(admin(&server, &who, "POST", path, "").0, 204);
    let over = |server: &Server| {
        assert_eq!(renew(server, refresh).0, 401);
        assert!(!pushes(server, token));
        assert!(!pushes(server, short));
    };
    over(&server);
    server.stop();
    over(&Server::start(program(home.path())));
}

/// The server has made it, and it is in a file: the page asks for another one.
#[test]
fn the_first_password_is_for_the_page_only() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let made = first_password(&home);
    for more in ["", "&offline_token=true"] {
        let (status, answer) = login(&server, "admin", &made, more);
        assert_eq!(status, 403, "{answer}");
        let error = &json(&answer)["errors"][0];
        assert_eq!(error["code"], "DENIED");
        assert!(error["message"].as_str().unwrap().contains("portal"));
    }
    first_sign_in(&home, &server);
    assert_eq!(login(&server, "admin", OF_THE_ADMINISTRATOR, "").0, 200);
}

/// What a person may do is what it is now, and not what it was at the sign-in.
#[test]
fn a_change_of_roles_counts_at_the_registry() {
    let (_home, server, password) = first_start();
    let who = sign_in(&server, "admin", &password);
    add(&server, &who, "ada", "developer");
    let sign_in = || {
        let (_, answer) = login(&server, "ada", PASSWORD, "&offline_token=true");
        json(&answer)
    };
    let before = sign_in();
    let roles = r#"{"roles":["viewer"]}"#;
    let path = "/api/auth/users/ada/roles";
    assert_eq!(admin(&server, &who, "POST", path, roles).0, 204);
    let refresh = before["refresh_token"].as_str().unwrap();
    assert_eq!(renew(&server, refresh).0, 401);
    assert!(!pushes(&server, sign_in()["token"].as_str().unwrap()));
}
