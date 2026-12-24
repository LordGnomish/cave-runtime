// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What somebody who watches the server sees of the sign-ins.

use crate::server::{Server, program};
use crate::*;
use std::os::unix::fs::PermissionsExt;

/// The value in the line that begins with `name`.
fn value(numbers: &str, name: &str) -> u64 {
    let line = numbers
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '));
    let line = line.unwrap_or_else(|| panic!("{name}: {numbers}"));
    line.trim().parse().unwrap()
}

fn numbers(server: &Server, home: &TempDir) -> String {
    let token = fs::read_to_string(server.token_file(&home.path().join(".cave"))).unwrap();
    let (status, numbers) = server.get("/metrics", Some(token.trim_end()));
    assert_eq!(status, 200, "{numbers}");
    numbers
}

#[test]
fn the_numbers_say_who_got_in_and_who_did_not() {
    let (home, server, password) = first_start();
    let count = |numbers: &str, result: &str| {
        let name = format!("cave_password_checks_total{{result=\"{result}\"}}");
        value(numbers, &name)
    };
    let before = numbers(&server, &home);
    // Nobody has come yet, and that is known.
    for result in ["wrong", "too_many", "failed"] {
        assert_eq!(count(&before, result), 0, "{result}");
    }
    let admin = sign_in(&server, "admin", &password);
    add(&server, &admin, "lovelace", "viewer");
    sign_in(&server, "lovelace", PASSWORD);
    try_to_sign_in(&server, "lovelace", "something wrong");
    let after = numbers(&server, &home);
    assert_eq!(count(&after, "right"), count(&before, "right") + 2);
    assert_eq!(count(&after, "wrong"), 1);
    assert_eq!(value(&after, "cave_sessions{kind=\"portal\"}"), 2);
    assert_eq!(value(&after, "cave_sessions{kind=\"registry\"}"), 0);
    assert_eq!(value(&after, "cave_people"), 2);
    assert_eq!(value(&after, "cave_people_readable"), 1);
    assert!(!after.contains("lovelace"));
    // They are at one place.
    assert_eq!(server.ask("GET", "/api/auth/metrics", &admin, "").0, 404);
}

#[test]
fn a_server_without_its_people_says_so() {
    let home = TempDir::new().unwrap();
    Server::start(program(home.path())).stop();
    let file = home.path().join(".cave/people.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o660)).unwrap();
    let server = Server::start(program(home.path()));
    let numbers = numbers(&server, &home);
    assert_eq!(value(&numbers, "cave_people_readable"), 0);
    // What nobody knows has no number.
    assert!(!numbers.contains("cave_sessions"));
}
