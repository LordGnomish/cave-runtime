// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Wrong passwords.

use crate::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::time::{Duration, Instant};

/// The sign-in page, the registry and the change of a password count together.
#[test]
fn later_tries_wait_and_nobody_is_locked_out() {
    let (_home, server, password) = first_start();
    let basic = STANDARD.encode("admin:something wrong");
    let basic = format!("Authorization: Basic {basic}\r\n");
    assert_eq!(server.ask("GET", "/service/token", &basic, "").0, 401);
    let change =
        r#"{"name":"admin","present":"something wrong","new":"another password, as long"}"#;
    assert_eq!(
        server.ask("POST", "/api/auth/password", JSON, change).0,
        422
    );
    assert_eq!(try_to_sign_in(&server, "admin", "something wrong").0, 401);
    let begun = Instant::now();
    assert_eq!(try_to_sign_in(&server, "admin", "something wrong").0, 401);
    assert!(begun.elapsed() >= Duration::from_millis(500));
    // The right one is right after a wait as well.
    let begun = Instant::now();
    let cookie = sign_in(&server, "admin", &password);
    assert!(begun.elapsed() >= Duration::from_millis(1000));
    // Whoever is signed in waits for nothing.
    let begun = Instant::now();
    assert_eq!(status(&server, TO_READ, &cookie), 200);
    assert!(begun.elapsed() < Duration::from_millis(500));
}

#[test]
fn when_too_many_wait_the_next_one_hears_it() {
    let (_home, server, _) = first_start();
    for _ in 0..5 {
        try_to_sign_in(&server, "admin", "something wrong");
    }
    let answers: Vec<_> = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..264)
            .map(|_| scope.spawn(|| try_to_sign_in(&server, "admin", "something wrong")))
            .collect();
        tries.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let count = |status| answers.iter().filter(|(s, _)| *s == status).count();
    assert_eq!((count(401), count(429)), (256, 8));
    let (_, refused) = answers.iter().find(|(s, _)| *s == 429).unwrap();
    assert!(refused.contains("retry-after: 8"), "{refused}");
}

/// A proxy in front of the server says in `X-Forwarded-For` who asks. That
/// counts if the setting names the proxy, and only what it has added itself.
#[test]
fn behind_a_proxy_everybody_has_their_own_address() {
    for (proxies, apart) in [("127.0.0.0/8, 192.0.2.8", true), ("192.0.2.8", false)] {
        let home = TempDir::new().unwrap();
        let mut command = program(home.path());
        command.env("CAVE_TRUSTED_PROXIES", proxies);
        let server = Server::start(command);
        let sent = |by: &str, password: &str| {
            let fields = form(&[("username", "admin"), ("password", password)]);
            let headers = format!("{FORM}X-Forwarded-For: {by}\r\n");
            let begun = Instant::now();
            let (status, answer) = server.ask("POST", "/api/auth/login", &headers, &fields);
            (status, begun.elapsed(), answer)
        };
        // The client can write something in front; the proxy adds the last ones.
        for made_up in ["198.51.100.1", "198.51.100.2", "x", "198.51.100.4"] {
            sent(&format!("{made_up}, 203.0.113.1, 192.0.2.8"), "wrong");
        }
        let (_, waited, _) = sent("203.0.113.1", "wrong");
        assert!(waited >= Duration::from_millis(1000), "{waited:?}");
        let (status, waited, answer) = sent("203.0.113.2", &first_password(&home));
        assert_eq!(status, 303);
        assert_eq!(waited < Duration::from_millis(1000), apart, "{waited:?}");
        let (_, rest) = answer.split_once("cave_session=").unwrap();
        let cookie = format!(
            "Cookie: cave_session={}\r\n",
            rest.split_once(';').unwrap().0
        );
        let (_, sessions) = server.ask("GET", "/api/auth/sessions", &cookie, "");
        let from = if apart { "203.0.113.2" } else { "127.0.0.1" };
        assert_eq!(json(&sessions)[0]["from"], from);
    }
}

#[test]
fn a_proxy_that_is_no_address_ends_the_start() {
    let home = TempDir::new().unwrap();
    for wrong in ["proxy.example.com", "192.0.2.0/33", "192.0.2.1/", "::1/129"] {
        let mut command = program(home.path());
        command.env("CAVE_TRUSTED_PROXIES", wrong);
        let output = Server::refused(command);
        assert!(output.contains("CAVE_TRUSTED_PROXIES"), "{output}");
    }
}

/// Somebody can type the password into the field for the name.
#[test]
fn nothing_that_was_typed_is_in_the_log() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.env("RUST_LOG", "trace");
    let server = Server::start(command);
    let password = first_password(&home);
    let cookie = sign_in(&server, "admin", &password);
    let typed = ["Typed-as-name", "Typed-as-password"];
    let [name, wrong] = typed;
    try_to_sign_in(&server, name, wrong);
    let basic = STANDARD.encode(format!("{name}:{wrong}"));
    let headers = format!("Authorization: Basic {basic}\r\n");
    // `docker` has the name in the address as well.
    let path = format!("/service/token?account={name}&service=cave-registry");
    server.ask("GET", &path, &headers, "");
    let change = serde_json::json!({ "name": name, "present": wrong, "new": wrong });
    server.ask("POST", "/api/auth/password", JSON, &change.to_string());
    add(&server, &cookie, "ada", "viewer");
    let output = server.stop();
    assert!(output.contains("TRACE"));
    assert!(output.contains("a wrong try to sign in"));
    for typed in [name, wrong, &basic, &password, PASSWORD] {
        let line = output.lines().find(|line| line.contains(typed));
        assert!(line.is_none(), "{typed} is in {line:?}");
    }
}
