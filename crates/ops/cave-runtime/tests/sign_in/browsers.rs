// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What browsers do beside the plain way: links from other sites, proxies with
//! a password of their own, forms that come late, and codes that come twice.

use crate::server::{Server, program};
use crate::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::os::unix::fs::PermissionsExt;

const HTML: &str = "Accept: text/html,*/*;q=0.8\r\n";

/// A browser leaves a cookie with `SameSite=Strict` out when a page of another
/// site leads here. A page of this server gets it.
#[test]
fn a_link_from_another_site_finds_the_session() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    browser.sign_in("/", "admin", &password);
    let from_elsewhere = format!("{HTML}Sec-Fetch-Site: cross-site\r\n");
    let (status, answer) = server.ask("GET", "/admin/people?a=1&b=2", &from_elsewhere, "");
    assert_eq!(status, 302, "{answer}");
    let login = location(&answer).to_owned();
    let (status, page) = server.ask("GET", &login, &from_elsewhere, "");
    assert_eq!(status, 200, "{page}");
    let again = format!(r#"<meta http-equiv="refresh" content="0;url={login}">"#);
    assert!(page.contains(&again), "{page}");
    assert!(header(&page, "set-cookie").is_none());
    // The browser asks from here now, and has the cookie.
    let (status, answer) = browser.get(&login);
    assert_eq!(status, 302);
    assert_eq!(location(&answer), "/admin/people?a=1&b=2");
    // Whoever has none gets the form.
    let from_here = format!("{HTML}Sec-Fetch-Site: same-origin\r\n");
    let (status, answer) = server.ask("GET", &login, &from_here, "");
    assert_eq!(status, 302);
    assert!(location(&answer).starts_with("/realms/"), "{answer}");
    // What was written into the address stays what it is.
    let strange = "/auth/login?page=%22%3E%3Cscript%3E";
    let (_, page) = server.ask("GET", strange, &from_elsewhere, "");
    assert!(!page.contains("<script"), "{page}");
}

/// A proxy that asks for a password itself passes it on.
#[test]
fn a_password_for_a_proxy_does_not_hide_the_session() {
    let (_home, server, password) = first_start();
    let headers = sign_in(&server, "admin", &password);
    let of_proxy = STANDARD.encode("proxy:the password of the proxy");
    let of_proxy = format!("Authorization: Basic {of_proxy}\r\n");
    let both = format!("{of_proxy}{headers}");
    assert_eq!(status(&server, TO_READ, &both), 200);
    let add = |headers: &str, name: &str| {
        let person = serde_json::json!({
            "name": name, "roles": ["viewer"], "password": PASSWORD,
        });
        let (status, _) = admin(
            &server,
            headers,
            "POST",
            "/api/auth/users",
            &person.to_string(),
        );
        status
    };
    assert_eq!(add(&both, "ada"), 201);
    // It is a session of a browser all the same.
    let token = headers.lines().find(|line| line.starts_with("X-CSRF"));
    let without = both.replace(&format!("{}\r\n", token.unwrap()), "");
    assert_eq!(add(&without, "bob"), 403);
    // A token counts more than a cookie, also one that is not good.
    let bearer = format!("Authorization: Bearer something\r\n{headers}");
    assert_eq!(status(&server, TO_READ, &bearer), 401);
    assert_eq!(status(&server, TO_READ, &of_proxy), 401);
}

#[test]
fn a_form_that_comes_after_the_session_leads_to_the_sign_in() {
    let (_home, server, password) = first_start();
    let who = sign_in(&server, "admin", &password);
    server.ask("POST", "/auth/logout", &who, "");
    let here = format!("http://localhost:{}", server.address.port());
    let send = |more: &str| {
        let headers = format!("{who}{FORM}{more}");
        server.ask("POST", "/admin/people", &headers, "name=ada")
    };
    let (status, answer) = send(&format!("{HTML}Referer: {here}/admin/people?a=1\r\n"));
    assert_eq!(status, 303, "{answer}");
    assert_eq!(
        location(&answer),
        "/auth/login?page=%2Fadmin%2Fpeople%3Fa%3D1"
    );
    let (status, answer) = send(HTML);
    assert_eq!((status, location(&answer)), (303, "/auth/login"));
    // A program hears that it has no session.
    assert_eq!(send("").0, 401);
}

/// RFC 6749, section 4.1.2.
#[test]
fn a_code_that_comes_twice_ends_what_it_has_begun() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    let form = browser.sign_in_form("/");
    let (_, answer) = form.send(&server, "admin", &password, None);
    let back = location(&answer).to_owned();
    let before = browser.headers();
    assert_eq!(browser.get(&back).0, 302);
    let session = browser.headers();
    assert_eq!(status(&server, TO_READ, &session), 200);
    // Somebody opens the address again: the browser has no cookie for it now.
    assert_eq!(browser.get(&back).0, 400);
    assert_eq!(status(&server, TO_READ, &session), 200);
    // Somebody who has all of it sends it once more.
    assert_eq!(server.ask("GET", &back, &before, "").0, 400);
    assert_eq!(status(&server, TO_READ, &session), 401);
}

/// Somebody opens the file with the people to others while the server runs.
#[test]
fn the_log_says_why_nobody_is_signed_in() {
    let (home, server, password) = first_start();
    let who = sign_in(&server, "admin", &password);
    let file = home.path().join(".cave/people.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o660)).unwrap();
    for _ in 0..5 {
        assert_eq!(status(&server, TO_READ, &who), 401);
    }
    let output = server.stop();
    let lines: Vec<_> = (output.lines())
        .filter(|line| line.contains("nobody is signed in"))
        .collect();
    assert_eq!(lines.len(), 1, "{output}");
    assert!(lines[0].contains("people.json"), "{lines:?}");
}

/// Section 4 of `docs/adr/ADR-PORTAL-AUTH-001.md`.
#[test]
fn the_log_says_who_has_done_what() {
    let (_home, server, password) = first_start();
    let who = sign_in(&server, "admin", &password);
    add(&server, &who, "ada", "viewer");
    let ada = sign_in(&server, "ada", PASSWORD);
    assert_eq!(status(&server, "/admin/people", &ada), 403);
    assert_eq!(status(&server, "/admin/people", ""), 401);
    let basic = STANDARD.encode(format!("admin:{password}"));
    let basic = format!("Authorization: Basic {basic}\r\n");
    let scope = "/service/token?scope=repository:a/b:push";
    let token = json(&server.ask("GET", scope, &basic, "").1);
    let push = format!(
        "Authorization: Bearer {}\r\n",
        token["token"].as_str().unwrap()
    );
    let (status, _) = server.ask("POST", "/v2/a/b/blobs/uploads/", &push, "");
    assert_eq!(status, 202);
    let hook = "X-Gitlab-Token: something\r\n";
    assert_eq!(server.ask("POST", "/api/deploy/webhook", hook, "{}").0, 401);
    let output = server.stop();
    let lines: Vec<Value> = output
        .lines()
        .filter(|line| line.contains("cave_runtime::audit"))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let is_there = |message: &str, by: Option<&str>, method: &str, route: &str| {
        lines.iter().any(|line| {
            let fields = &line["fields"];
            fields["message"] == message
                && fields["by"].as_str() == by
                && fields["method"] == method
                && fields["route"] == route
        })
    };
    for (message, by, method, route) in [
        ("done", Some("admin"), "POST", "/api/auth/users"),
        ("refused", Some("ada"), "GET", "/admin/people"),
        ("refused", None, "GET", "/admin/people"),
        ("done", Some("admin"), "POST", "/v2/{*path}"),
        ("refused", None, "POST", "/api/deploy/webhook"),
    ] {
        assert!(
            is_there(message, by, method, route),
            "{message} {by:?} {method} {route}: {lines:#?}"
        );
    }
    let signed_in = |name: &str| {
        let is = |line: &&Value| {
            line["fields"]["message"] == "signed in" && line["fields"]["by"] == name
        };
        lines.iter().filter(is).count()
    };
    assert_eq!((signed_in("admin"), signed_in("ada")), (1, 1));
}
