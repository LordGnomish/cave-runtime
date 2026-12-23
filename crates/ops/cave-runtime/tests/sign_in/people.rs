// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The first administrator, and the people they add.

use crate::server::{Server, program};
use crate::*;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn the_first_administrator_signs_in_with_the_password_of_the_first_start() {
    let (home, server, password) = first_start();
    for name in ["people.json", "first-admin.password"] {
        let about = fs::metadata(home.path().join(".cave").join(name)).unwrap();
        assert_eq!(about.permissions().mode() & 0o777, 0o600, "{name}");
    }
    assert_eq!(try_to_sign_in(&server, "admin", "another").0, 401);
    // The users of the developer mode are for that one only.
    assert_eq!(try_to_sign_in(&server, "admin@platform", "admin").0, 401);
    let cookie = sign_in(&server, "admin", &password);
    let (_, answer) = server.ask("GET", "/api/auth/whoami", &cookie, "");
    let who = json(&answer);
    assert_eq!(who["authenticated"], true);
    assert_eq!(who["sub"], "admin");
    assert_eq!(who["roles"], serde_json::json!(["platform_admin"]));
    for path in [TO_READ, "/admin/people", "/account/password"] {
        assert_eq!(status(&server, path, &cookie), 200, "{path}");
    }
    // The log says where the password is, and not what it is.
    let output = server.stop();
    assert!(output.contains("first-admin.password"), "{output}");
    assert!(!output.contains(&password));
}

#[test]
fn the_sign_in_page_offers_what_there_is() {
    let (_home, server, _) = first_start();
    let (status, page) = server.get("/login", None);
    assert_eq!(status, 200);
    assert!(page.contains(r#"name="username""#));
    assert!(
        !page.contains("admin@platform"),
        "it is not in developer mode"
    );
}

#[test]
fn the_administrator_adds_a_person_in_the_portal() {
    let (_home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    let person = form(&[
        ("name", "ada"),
        ("email", "ada@example.com"),
        ("role", "tenant_admin"),
        ("role", "auditor"),
        ("tenant", "acme"),
        ("password", PASSWORD),
    ]);
    // A browser says of an empty form, too, that it is one.
    let headers = format!("{admin}{FORM}");
    let send_to = |path: &str, fields: &str| server.ask("POST", path, &headers, fields);
    let send = |fields: &str| send_to("/admin/people", fields);
    let (status, answer) = send(&person);
    assert_eq!(status, 303, "{answer}");
    let (_, page) = server.ask("GET", "/admin/people", &admin, "");
    for part in ["ada", "ada@example.com", "tenant_admin", "acme"] {
        assert!(page.contains(part), "{part}");
    }
    // What is wrong is on the page, and what was typed as a password is not.
    let short = "too short";
    let wrong = form(&[("name", "bob"), ("role", "viewer"), ("password", short)]);
    let (status, page) = send(&wrong);
    assert_eq!(status, 400);
    assert!(page.contains("15 characters"), "{page}");
    assert!(!page.contains(short));

    let ada = sign_in(&server, "ada", PASSWORD);
    assert_eq!(crate::status(&server, "/admin/people", &ada), 403);
    assert_eq!(crate::status(&server, "/admin/vault", &ada), 200);

    let (status, _) = send_to("/admin/people/ada/remove", "");
    assert_eq!(status, 303);
    assert_eq!(try_to_sign_in(&server, "ada", PASSWORD).0, 401);
}

#[test]
fn a_person_with_any_role_changes_their_own_password_in_the_portal() {
    let (_home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    add(&server, &admin, "ada", "viewer");
    let ada = sign_in(&server, "ada", PASSWORD);
    let (status, page) = server.ask("GET", "/account/password", &ada, "");
    assert_eq!(status, 200, "{page}");
    assert!(page.contains(r#"action="/account/password""#));
    let change = |present, new, again| {
        let fields = form(&[
            ("currentPassword", present),
            ("newPassword", new),
            ("confirmation", again),
        ]);
        server.ask(
            "POST",
            "/account/password",
            &format!("{ada}{FORM}"),
            &fields,
        )
    };
    for (present, new, again) in [
        (ANOTHER, ANOTHER, ANOTHER),
        (PASSWORD, ANOTHER, PASSWORD),
        (PASSWORD, "short", "short"),
    ] {
        let (status, page) = change(present, new, again);
        assert_eq!(status, 400, "{page}");
        assert!(!page.contains(PASSWORD) && !page.contains(ANOTHER));
    }
    assert_eq!(crate::status(&server, TO_READ, &ada), 200);
    let (status, answer) = change(PASSWORD, ANOTHER, ANOTHER);
    assert_eq!(status, 303, "{answer}");
    assert!(answer.contains("location: /login"), "{answer}");
    assert_eq!(crate::status(&server, TO_READ, &ada), 401);
    assert_eq!(try_to_sign_in(&server, "ada", PASSWORD).0, 401);
    sign_in(&server, "ada", ANOTHER);
}

/// What `cavectl user` sends.
#[test]
fn a_program_of_the_administrator_does_the_same() {
    let (home, server, _) = first_start();
    // The token for the administrator at this computer.
    let token = fs::read_to_string(server.token_file(&home.path().join(".cave"))).unwrap();
    let who = format!("Authorization: Bearer {}\r\n", token.trim_end());
    add(&server, &who, "ada", "viewer");
    let ask = |method: &str, path: &str, body: &str| admin(&server, &who, method, path, body);
    let of_ada = |what: &str| format!("/api/auth/users/ada/{what}");

    let (status, answer) = ask("GET", "/api/auth/users", "");
    assert_eq!(status, 200);
    let people = json(&answer);
    let ada = people
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "ada");
    assert_eq!(ada.unwrap()["roles"], serde_json::json!(["viewer"]));
    assert!(!answer.contains("argon2"), "{answer}");

    let roles = r#"{"roles":["tenant_viewer"],"tenant":"acme"}"#;
    assert_eq!(ask("POST", &of_ada("roles"), roles).0, 204);
    assert_eq!(ask("POST", &of_ada("disable"), "").0, 204);
    assert_eq!(try_to_sign_in(&server, "ada", PASSWORD).0, 401);
    assert_eq!(ask("POST", &of_ada("enable"), "").0, 204);
    let new = format!(r#"{{"password":"{ANOTHER}"}}"#);
    assert_eq!(ask("POST", &of_ada("password"), &new).0, 204);
    let ada = sign_in(&server, "ada", ANOTHER);
    let (_, answer) = server.ask("GET", "/api/auth/me", &ada, "");
    assert_eq!(json(&answer)["roles"], serde_json::json!(["tenant_viewer"]));

    for (method, path, body, expected) in [
        (
            "POST",
            "/api/auth/users",
            r#"{"name":"ada","roles":["viewer"],"password":"a long enough password"}"#,
            409,
        ),
        (
            "POST",
            "/api/auth/users",
            r#"{"name":"b","roles":["root"],"password":"a long enough password"}"#,
            400,
        ),
        ("POST", "/api/auth/users/bob/disable", "", 404),
        ("POST", "/api/auth/users/admin/disable", "", 409),
        ("DELETE", "/api/auth/users/admin", "", 409),
        ("DELETE", "/api/auth/users/ada", "", 204),
        ("DELETE", "/api/auth/users/ada", "", 404),
    ] {
        let (status, answer) = ask(method, path, body);
        assert_eq!(status, expected, "{method} {path}: {answer}");
        if status != 204 {
            assert!(json(&answer)["error"].is_string(), "{answer}");
        }
    }
    assert_eq!(crate::status(&server, TO_READ, &ada), 401);
}

/// The present password is what shows who it is: `cavectl` has no session.
#[test]
fn a_person_changes_their_own_password_with_a_program() {
    let (_home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    add(&server, &admin, "ada", "viewer");
    let change = |name: &str, present: &str, new: &str| {
        let body = serde_json::json!({ "name": name, "present": present, "new": new });
        server
            .ask("POST", "/api/auth/password", JSON, &body.to_string())
            .0
    };
    assert_eq!(change("ada", ANOTHER, ANOTHER), 422);
    assert_eq!(change("nobody", PASSWORD, ANOTHER), 422);
    assert_eq!(change("ada", PASSWORD, "short"), 400);
    assert_eq!(change("ada", PASSWORD, ANOTHER), 204);
    sign_in(&server, "ada", ANOTHER);
}

#[test]
fn the_people_are_there_after_a_restart() {
    let (home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    add(&server, &admin, "ada", "viewer");
    server.stop();
    let server = Server::start(program(home.path()));
    assert_eq!(first_password(&home), password);
    sign_in(&server, "admin", &password);
    sign_in(&server, "ada", PASSWORD);
}

/// The key comes from outside where a volume sets the permissions of the files,
/// as one of Kubernetes does with `fsGroup` at every start. The server does its
/// work there, without the people, and makes nobody in their place.
#[test]
fn without_a_file_it_can_trust_the_server_starts_and_nobody_signs_in() {
    for (mode, text, reason) in [
        (0o660, None, "0660"),
        (0o600, Some("{"), "damaged"),
        (0o600, Some(r#"{"version":99}"#), "another cave-runtime"),
    ] {
        let home = TempDir::new().unwrap();
        let start = || {
            let mut command = program(home.path());
            command.env("CAVE_JWT_SECRET", "x".repeat(32));
            Server::start(command)
        };
        start().stop();
        let password = first_password(&home);
        let file = home.path().join(".cave/people.json");
        if let Some(text) = text {
            fs::write(&file, text).unwrap();
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let before = fs::read(&file).unwrap();

        let server = start();
        let token = fs::read_to_string(server.token_file(&home.path().join(".cave")));
        assert_eq!(server.get(TO_READ, Some(token.unwrap().trim_end())).0, 200);
        let (status, answer) = try_to_sign_in(&server, "admin", &password);
        assert_eq!(status, 403, "{reason}: {answer}");
        assert!(answer.contains("the log says why"), "{answer}");
        let output = server.stop();
        let line = output.lines().find(|line| line.contains("people.json"));
        let line = line.unwrap_or_else(|| panic!("{reason}: {output}"));
        assert!(line.contains("ERROR") && line.contains(reason), "{line}");
        assert_eq!(fs::read(&file).unwrap(), before, "{reason}");
        let about = fs::metadata(&file).unwrap().permissions();
        assert_eq!(about.mode() & 0o777, mode, "{reason}");
    }
}

/// Developer mode has its two users, and makes nobody.
#[test]
fn developer_mode_is_as_it_was() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.env("CAVE_DEV_MODE", "true");
    let server = Server::start(command);
    let cookie = sign_in(&server, "admin@platform", "admin");
    assert_eq!(status(&server, TO_READ, &cookie), 200);
    let page = server.get("/login", None).1;
    assert!(page.contains("admin@platform"));
    assert!(!home.path().join(".cave/people.json").exists());
    let (status, answer) = server.ask("GET", "/api/auth/users", &cookie, "");
    assert_eq!(status, 409, "{answer}");
    assert!(answer.contains("developer mode"), "{answer}");
}

#[test]
fn without_a_data_folder_nobody_signs_in_and_the_page_says_why() {
    let mut command: Command = program("/nowhere".as_ref());
    command
        .env_remove("HOME")
        .env("CAVE_JWT_SECRET", "x".repeat(32));
    let server = Server::start(command);
    let (status, answer) = try_to_sign_in(&server, "admin", PASSWORD);
    assert_eq!(status, 403);
    assert!(answer.contains("data folder"), "{answer}");
}

/// The password of the first start is in a file, and lasts until there is
/// another one.
#[test]
fn whoever_has_the_first_password_is_led_to_another_one() {
    let (_home, server, password) = first_start();
    let admin = sign_in(&server, "admin", &password);
    let html = format!("{admin}Accept: text/html,*/*;q=0.8\r\n");
    for path in ["/", "/admin/people"] {
        let (status, answer) = server.ask("GET", path, &html, "");
        assert_eq!(status, 303, "{path}");
        assert!(answer.contains("location: /account/password"), "{answer}");
    }
    let (status, page) = server.ask("GET", "/account/password", &html, "");
    assert_eq!(status, 200);
    assert!(page.contains("first-admin.password"), "it says why");
    // Programs go on, and so does whoever has a password of their own.
    assert_eq!(crate::status(&server, TO_READ, &html), 200);
    add(&server, &admin, "ada", "platform_admin");
    let fields = form(&[
        ("currentPassword", &password),
        ("newPassword", ANOTHER),
        ("confirmation", ANOTHER),
    ]);
    let (status, _) = server.ask(
        "POST",
        "/account/password",
        &format!("{admin}{FORM}"),
        &fields,
    );
    assert_eq!(status, 303);
    for (name, password) in [("admin", ANOTHER), ("ada", PASSWORD)] {
        let who = sign_in(&server, name, password);
        let html = format!("{who}Accept: text/html,*/*;q=0.8\r\n");
        assert_eq!(
            crate::status(&server, "/admin/people", &html),
            200,
            "{name}"
        );
        let (_, page) = server.ask("GET", "/account/password", &html, "");
        assert!(!page.contains("first-admin.password"), "{name}");
    }
}
