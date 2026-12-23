// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A session ends at the server, and not only in the browser.

use crate::server::{Server, program};
use crate::*;

#[test]
fn whoever_signs_out_is_signed_out_at_the_server() {
    let (home, server, password) = first_start();
    let one = sign_in(&server, "admin", &password);
    let other = sign_in(&server, "admin", &password);
    let (status, answer) = server.ask("POST", "/api/auth/logout", &one, "");
    assert_eq!(status, 303, "{answer}");
    assert!(answer.contains("cave_session=;") && answer.contains("Max-Age=0"));
    // The browser has kept it all the same.
    let ended = |server: &Server| {
        assert_eq!(crate::status(server, TO_READ, &one), 401);
        let (_, answer) = server.ask("GET", "/api/auth/whoami", &one, "");
        assert_eq!(json(&answer)["authenticated"], false);
        assert_eq!(crate::status(server, TO_READ, &other), 200);
    };
    ended(&server);
    server.stop();
    ended(&Server::start(program(home.path())));
}

#[test]
fn a_person_sees_their_sessions_and_ends_them() {
    let (_home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    add(&server, &admin, "ada", "viewer");
    let [here, there, third] = [(); 3].map(|()| sign_in(&server, "ada", PASSWORD));
    let (status, answer) = server.ask("GET", "/api/auth/sessions", &here, "");
    assert_eq!(status, 200);
    let sessions = json(&answer);
    let sessions = sessions.as_array().unwrap();
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[0]["here"], true);
    assert_eq!(sessions[1]["here"], false);
    assert_eq!(sessions[1]["from"], "127.0.0.1");
    let id = sessions[1]["id"].as_str().unwrap();

    // Somebody else cannot.
    let (_, page) = server.ask("GET", "/account/sessions", &here, "");
    let end = format!("/account/sessions/{id}/revoke");
    assert!(page.contains(&end), "{page}");
    assert_eq!(server.ask("POST", &end, &admin, "").0, 404);
    assert_eq!(crate::status(&server, TO_READ, &there), 200);
    assert_eq!(server.ask("POST", &end, &here, "").0, 303);
    assert_eq!(crate::status(&server, TO_READ, &there), 401);
    assert_eq!(crate::status(&server, TO_READ, &third), 200);

    // On all devices.
    let (status, answer) = server.ask("POST", "/account/sessions/revoke-all", &here, "");
    assert_eq!(status, 303);
    assert!(answer.contains("location: /login"), "{answer}");
    for session in [&here, &third] {
        assert_eq!(crate::status(&server, TO_READ, session), 401);
    }
    assert_eq!(crate::status(&server, TO_READ, &admin), 200);
}

#[test]
fn a_change_by_the_administrator_ends_the_sessions() {
    let (_home, server, password) = first_start();
    let who = sign_in(&server, "admin", &password);
    add(&server, &who, "ada", "viewer");
    for (method, what, body) in [
        ("POST", "/roles", r#"{"roles":["developer"]}"#),
        (
            "POST",
            "/password",
            r#"{"password":"a long enough password"}"#,
        ),
        ("DELETE", "/sessions", ""),
        ("POST", "/disable", ""),
    ] {
        let ada = sign_in(&server, "ada", PASSWORD);
        let path = format!("/api/auth/users/ada{what}");
        assert_eq!(admin(&server, &who, method, &path, body).0, 204, "{what}");
        assert_eq!(status(&server, TO_READ, &ada), 401, "{what}");
    }
    assert_eq!(status(&server, TO_READ, &who), 200);
}

/// A program has no session, and is told so.
#[test]
fn a_token_of_a_program_has_no_session() {
    let (home, server, _) = first_start();
    let token = fs::read_to_string(server.token_file(&home.path().join(".cave"))).unwrap();
    let who = format!("Authorization: Bearer {}\r\n", token.trim_end());
    for path in ["/account/sessions", "/account/password"] {
        let (status, page) = server.ask("GET", path, &who, "");
        assert_eq!(status, 200);
        assert!(page.contains("a program"), "{path}: {page}");
    }
    let (status, answer) = server.ask("GET", "/api/auth/sessions", &who, "");
    assert_eq!((status, json(&answer)), (200, serde_json::json!([])));
}

#[test]
fn the_cookie_is_for_https_where_the_page_is() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.env("CAVE_ALLOWED_ORIGINS", "https://portal.example.com");
    let server = Server::start(command);
    let password = first_password(&home);
    let fields = form(&[("username", "admin"), ("password", &password)]);
    for (origin, secure) in [
        ("", false),
        ("Origin: https://portal.example.com\r\n", true),
    ] {
        let headers = format!("{FORM}{origin}");
        let (status, answer) = server.ask("POST", "/api/auth/login", &headers, &fields);
        assert_eq!(status, 303, "{answer}");
        let cookie = answer.lines().find(|line| line.starts_with("set-cookie:"));
        let cookie = cookie.unwrap();
        assert!(cookie.contains("; HttpOnly"), "{cookie}");
        assert!(cookie.contains("; SameSite=Lax"), "{cookie}");
        assert_eq!(cookie.contains("; Secure"), secure, "{cookie}");
    }
}
