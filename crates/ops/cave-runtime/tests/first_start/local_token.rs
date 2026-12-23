// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The token for the administrator at this computer, which the server keeps
//! beside its key.

use crate::server::{NEEDS_A_TOKEN, Server, permissive, program};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

const FILE: &str = ".cave/local-admin.token";

fn token(home: &Path) -> String {
    let text = fs::read_to_string(home.join(FILE)).unwrap();
    text.trim_end().to_owned()
}

#[test]
fn whoever_can_read_the_file_is_the_administrator() {
    let home = TempDir::new().unwrap();
    let server = Server::start(permissive(&program(home.path())));
    let about = fs::metadata(home.path().join(FILE)).unwrap();
    assert_eq!(about.permissions().mode() & 0o7777, 0o600);

    let token = token(home.path());
    // The second path is one of those that ask for the role as well.
    for path in [NEEDS_A_TOKEN, "/api/upstream/tracker"] {
        assert_eq!(server.get(path, None).0, 401, "{path}");
        assert_eq!(server.get(path, Some(&token)).0, 200, "{path}");
    }
    let (_, who) = server.get("/api/auth/me", Some(&token));
    let who: Value = serde_json::from_str(&who).unwrap();
    assert_eq!(who["roles"], serde_json::json!(["platform_admin"]));
    let left = who["exp"].as_i64().unwrap() - chrono::Utc::now().timestamp();
    assert!((1800..=3600).contains(&left), "{left}");
}

/// The one that is there may be from an earlier key, or may have ended while
/// no server was running.
#[test]
fn a_start_writes_a_token_that_fits() {
    let home = TempDir::new().unwrap();
    drop(Server::start(program(home.path())));
    let earlier = token(home.path());
    fs::remove_file(home.path().join(".cave/jwt.key")).unwrap();
    let server = Server::start(program(home.path()));
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(&earlier)).0, 401);
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(&token(home.path()))).0, 200);
}

/// The server has done without the file before, so it is not a reason to stop.
#[test]
fn a_folder_that_takes_no_file_does_not_end_the_start() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("a file/data");
    fs::write(home.path().join("a file"), "").unwrap();
    let mut command = program(home.path());
    command
        .env("CAVE_JWT_SECRET", "x".repeat(32))
        .env("CAVE_DATA_DIR", &folder);
    let output = Server::start(command).stop();
    let file = folder.join("local-admin.token");
    let warnings = output
        .lines()
        .filter(|line| line.contains("WARN") && line.contains(file.to_str().unwrap()));
    assert_eq!(warnings.count(), 1, "{output}");
}

/// The key and the token open everything, so nothing the program writes has
/// them in it, however much it is asked to write.
#[test]
fn no_secret_in_what_the_program_writes() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command
        .env("RUST_LOG", "trace")
        .env("CAVE_DEV_MODE", "true");
    let server = Server::start(command);
    let token = token(home.path());
    let (start, signature) = token.rsplit_once('.').unwrap();
    let mut answers = String::new();
    for token in [&token, "not-a-token", &format!("{start}.AAAA")] {
        for path in [
            NEEDS_A_TOKEN,
            "/api/auth/me",
            "/api/auth/whoami",
            "/nowhere",
        ] {
            answers += &server.get(path, Some(token)).1;
        }
    }
    let login = "username=admin%40platform&password=admin";
    let form = "Content-Type: application/x-www-form-urlencoded\r\n";
    let (_, answer) = server.ask("POST", "/api/auth/login", form, login);
    let (_, session) = answer.split_once("cave_session=").unwrap();
    let (_, session) = session.split_once('.').unwrap();
    let (_, session) = session.split_once('.').unwrap();
    let (session, _) = session.split_once(';').unwrap();

    let key = fs::read_to_string(home.path().join(".cave/jwt.key")).unwrap();
    let output = server.stop();
    assert!(output.contains("TRACE"), "{output}");
    for (name, secret) in [
        ("key", key.trim_end()),
        ("token", signature),
        ("session", session),
    ] {
        assert!(!output.contains(secret), "the {name} is in the output");
        assert!(!answers.contains(secret), "the {name} is in an answer");
    }
}
