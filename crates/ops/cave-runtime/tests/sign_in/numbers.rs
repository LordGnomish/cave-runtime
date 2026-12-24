// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What somebody who watches the server sees of the sign-ins.

use crate::server::{Server, program};
use crate::*;
use std::os::unix::fs::PermissionsExt;

/// The value in the line that begins with `name`.
fn value(numbers: &str, name: &str) -> u64 {
    let line = numbers.lines().find_map(|line| line.strip_prefix(name));
    let line = line.unwrap_or_else(|| panic!("{name}: {numbers}"));
    line.trim().parse().unwrap()
}

fn numbers(server: &Server, home: &TempDir) -> String {
    let token = fs::read_to_string(server.token_file(&home.path().join(".cave"))).unwrap();
    let (status, numbers) = server.get("/api/auth/metrics", Some(token.trim_end()));
    assert_eq!(status, 200, "{numbers}");
    numbers
}

const LOGIN: &str = "cave_auth_login_total{realm=\"cave-runtime\",";

#[test]
fn the_numbers_say_who_got_in_and_who_did_not() {
    let (home, server, password) = first_start();
    let count = |numbers: &str, rest: &str| value(numbers, &format!("{LOGIN}{rest}}}"));
    let before = numbers(&server, &home);
    let [good, wrong, busy] = [
        "outcome=\"success\"",
        "outcome=\"failure\",reason=\"wrong\"",
        "outcome=\"failure\",reason=\"busy\"",
    ];
    assert_eq!((count(&before, wrong), count(&before, busy)), (0, 0));
    let admin = sign_in(&server, "admin", &password);
    add(&server, &admin, "ada", "viewer");
    sign_in(&server, "ada", PASSWORD);
    try_to_sign_in(&server, "ada", "something wrong");
    let after = numbers(&server, &home);
    assert_eq!(count(&after, good), count(&before, good) + 2);
    assert_eq!(count(&after, wrong), 1);
    assert_eq!(value(&after, "cave_auth_sessions{kind=\"portal\"}"), 2);
    assert_eq!(value(&after, "cave_auth_sessions{kind=\"registry\"}"), 0);
    assert_eq!(value(&after, "cave_auth_people"), 2);
    assert_eq!(
        value(&after, "cave_auth_realm_up{realm=\"cave-runtime\"}"),
        1
    );
    assert!(!after.contains("ada"));
    // They are not for everybody.
    assert_eq!(server.get("/api/auth/metrics", None).0, 401);
}

#[test]
fn a_server_without_its_people_says_so() {
    let home = TempDir::new().unwrap();
    Server::start(program(home.path())).stop();
    let file = home.path().join(".cave/people.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o660)).unwrap();
    let server = Server::start(program(home.path()));
    let numbers = numbers(&server, &home);
    assert_eq!(
        value(&numbers, "cave_auth_realm_up{realm=\"cave-runtime\"}"),
        0
    );
}
