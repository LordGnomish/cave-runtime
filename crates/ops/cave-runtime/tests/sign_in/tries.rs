// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Wrong passwords.

use crate::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::time::{Duration, Instant};

/// Much less than the longest wait, and more than a busy computer needs beside
/// what it has needed for the same a moment before.
const SHORT: Duration = Duration::from_secs(4);

/// The sign-in page, the registry and the change of a password count together.
#[test]
fn later_tries_wait_and_nobody_is_locked_out() {
    let (_home, server, password) = first_start();
    let basic = STANDARD.encode("admin:something wrong");
    let basic = format!("Authorization: Basic {basic}\r\n");
    assert_eq!(server.ask("GET", "/service/token", &basic, "").0, 401);
    let change =
        r#"{"name":"admin","present":"something wrong","new":"another password, as long"}"#;
    let cookie = sign_in(&server, "admin", &password);
    let path = "/api/auth/password";
    assert_eq!(admin(&server, &cookie, "POST", path, change).0, 422);
    assert_eq!(try_to_sign_in(&server, "admin", "something wrong").0, 401);
    let begun = Instant::now();
    assert_eq!(try_to_sign_in(&server, "admin", "something wrong").0, 401);
    assert!(begun.elapsed() >= Duration::from_millis(500));
    // The right one is right after a wait as well.
    let begun = Instant::now();
    let cookie = sign_in(&server, "admin", &password);
    let waited = begun.elapsed();
    assert!(waited >= Duration::from_millis(1000));
    // Whoever is signed in waits for nothing.
    let begun = Instant::now();
    assert_eq!(status(&server, TO_READ, &cookie), 200);
    assert!(begun.elapsed() < waited);
}

/// Many can come at the same time, in the morning.
#[test]
fn everybody_with_the_right_password_gets_in() {
    let (_home, server, password) = first_start();
    let begun = Instant::now();
    sign_in(&server, "admin", &password);
    let one = begun.elapsed();
    let status = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..100)
            .map(|_| scope.spawn(|| try_to_sign_in(&server, "admin", &password).0))
            .collect();
        let status = tries.into_iter().map(|one| one.join().unwrap());
        status.collect::<Vec<_>>()
    });
    assert_eq!(status, [302; 100]);
    let begun = Instant::now();
    assert_eq!(try_to_sign_in(&server, "admin", "something wrong").0, 401);
    assert!(begun.elapsed() < one + SHORT, "none was wrong");
}

/// A browser that runs no script sends the form itself, and shows the answer.
#[test]
fn a_browser_sees_the_sign_in_page_again() {
    let (_home, server, _) = first_start();
    let program = Browser::new(&server).sign_in_form("/");
    let browser = SignInForm {
        address: program.address.clone(),
        more: "Accept: text/html,*/*;q=0.8\r\n".into(),
    };
    let (status, page) = browser.send(&server, "<b>ada", "something wrong", None);
    assert_eq!(status, 401);
    assert!(page.contains("content-type: text/html"), "{page}");
    assert!(page.contains("The name or the password is not right"));
    assert!(page.contains(r#"name="username""#));
    // It can be sent again, and has nothing of what was typed.
    assert!(page.contains("form-action 'self'"), "{page}");
    assert!(!page.contains("sandbox") && !page.contains("b>ada") && !page.contains("b&gt;ada"));
    // A program gets what it can read.
    let (_, answer) = program.send(&server, "<b>ada", "something wrong", None);
    assert!(json(&answer)["error"].is_string());
}

#[test]
fn when_too_many_wait_the_next_one_hears_it() {
    let (_home, server, _) = first_start();
    // Now each waits as long as it can be. The last one has to be here before
    // the first one is through, also on a computer that is busy.
    for _ in 0..7 {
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
        first_sign_in(&home, &server);
        let sent = |by: &str, password: &str| {
            let mut browser = Browser::new(&server);
            browser.more = format!("X-Forwarded-For: {by}\r\n");
            let begun = Instant::now();
            let (status, _) = browser.sign_in("/", "admin", password);
            (status, begun.elapsed(), browser.headers())
        };
        // The client can write something in front; the proxy adds the last ones.
        let mut one = Duration::ZERO;
        for (number, made_up) in ["198.51.100.1", "x", "", "y", "z", "1"].iter().enumerate() {
            let (_, waited, _) = sent(&format!("{made_up}, 203.0.113.1, 192.0.2.8"), "wrong");
            if number == 0 {
                one = waited;
            }
        }
        let (_, waited, _) = sent("203.0.113.1", "wrong");
        assert!(waited >= Duration::from_secs(4), "{waited:?}");
        let (status, waited, cookie) = sent("203.0.113.2", OF_THE_ADMINISTRATOR);
        assert_eq!(status, 302);
        assert_eq!(waited < one + SHORT, apart, "{waited:?}");
        let (_, sessions) = server.ask("GET", "/api/auth/sessions", &cookie, "");
        let from = if apart { "203.0.113.2" } else { "127.0.0.1" };
        let sessions = json(&sessions);
        assert_eq!(sessions.as_array().unwrap().last().unwrap()["from"], from);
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
    let made = first_password(&home);
    first_sign_in(&home, &server);
    let password = OF_THE_ADMINISTRATOR;
    let cookie = sign_in(&server, "admin", password);
    let typed = ["Typed-as-name", "Typed-as-password"];
    let [name, wrong] = typed;
    try_to_sign_in(&server, name, wrong);
    let basic = STANDARD.encode(format!("{name}:{wrong}"));
    let headers = format!("Authorization: Basic {basic}\r\n");
    // `docker` has the name in the address as well.
    let path = format!("/service/token?account={name}&service=cave-registry");
    server.ask("GET", &path, &headers, "");
    let change = serde_json::json!({ "name": name, "present": wrong, "new": wrong });
    admin(
        &server,
        &cookie,
        "POST",
        "/api/auth/password",
        &change.to_string(),
    );
    add(&server, &cookie, "ada", "viewer");
    let output = server.stop();
    assert!(output.contains("TRACE"));
    assert!(output.contains("a wrong try to sign in"));
    for typed in [name, wrong, &basic, &made, password, PASSWORD] {
        let line = output.lines().find(|line| line.contains(typed));
        assert!(line.is_none(), "{typed} is in {line:?}");
    }
}

/// A proxy that nobody has named shows itself in what it sends, and somebody has
/// to hear of it: all who come over it wait together.
#[test]
fn a_proxy_that_is_not_named_is_in_the_log_once() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    for by in ["203.0.113.1", "203.0.113.2"] {
        server.ask("GET", "/health", &format!("X-Forwarded-For: {by}\r\n"), "");
    }
    let output = server.stop();
    let lines: Vec<_> = (output.lines())
        .filter(|line| line.contains("CAVE_TRUSTED_PROXIES"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("WARN") && lines[0].contains("127.0.0.1"));
    assert!(!lines[0].contains("203.0.113"));
}
