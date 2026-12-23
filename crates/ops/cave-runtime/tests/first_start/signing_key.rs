// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Nobody has to invent a secret: the server makes a key at its first start,
//! keeps it, and uses that one everywhere.

use crate::server::{NEEDS_A_TOKEN, Server, program};
use cave_auth::jwt_middleware::JwtClaims;
use jsonwebtoken::{EncodingKey, Header, encode};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// A token that `key` signs.
fn token(key: &str) -> String {
    let claims = JwtClaims {
        sub: "someone".into(),
        email: "someone@example.com".into(),
        roles: vec![],
        exp: (chrono::Utc::now().timestamp() + 600) as usize,
    };
    let key = EncodingKey::from_secret(key.as_bytes());
    encode(&Header::default(), &claims, &key).unwrap()
}

/// The key in `folder`.
fn key(folder: &Path) -> String {
    let text = fs::read_to_string(folder.join("jwt.key")).unwrap();
    text.trim_end().to_owned()
}

/// Whether `key` is the one `server` checks tokens with.
fn checks_with(server: &Server, key: &str) -> bool {
    let (status, body) = server.get(NEEDS_A_TOKEN, Some(&token(key)));
    assert!(matches!(status, 200 | 401), "{status} {body}");
    status == 200
}

/// `command` under a umask that takes no permission away.
fn permissive(command: &Command) -> Command {
    let mut shell = Command::new("sh");
    shell
        .args(["-c", r#"umask 000; exec "$0" "$@""#])
        .arg(command.get_program())
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    shell
}

#[test]
fn the_first_start_makes_a_key_that_only_its_owner_reads() {
    let home = TempDir::new().unwrap();
    let server = Server::start(permissive(&program(home.path())));
    let folder = home.path().join(".cave");
    assert!(checks_with(&server, &key(&folder)));
    for (path, mode) in [(folder.join("jwt.key"), 0o600), (folder, 0o700)] {
        let found = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(found & 0o7777, mode, "{}", path.display());
    }
}

#[test]
fn the_next_start_goes_on_with_the_key() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join(".cave");
    drop(Server::start(program(home.path())));
    let first = key(&folder);
    let server = Server::start(program(home.path()));
    assert_eq!(key(&folder), first);
    assert!(checks_with(&server, &first));
}

#[test]
fn starts_at_the_same_moment_end_with_one_key() {
    let home = TempDir::new().unwrap();
    let servers: Vec<_> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| Server::start(program(home.path()))))
            .collect();
        starts
            .into_iter()
            .map(|start| start.join().unwrap())
            .collect()
    });
    let key = key(&home.path().join(".cave"));
    for server in &servers {
        assert!(checks_with(server, &key));
    }
}

#[test]
fn the_folder_is_the_one_that_is_named() {
    let home = TempDir::new().unwrap();
    let [option, variable, below_home] = ["a", "b", ".cave"].map(|name| home.path().join(name));
    let folders = [&option, &variable, &below_home];
    for (named, set, expected) in [
        (true, Some(&variable), &option),
        (false, Some(&variable), &variable),
        (false, None, &below_home),
    ] {
        let mut command = program(home.path());
        if named {
            command.arg("--data-dir").arg(&option);
        }
        if let Some(folder) = set {
            command.env("CAVE_DATA_DIR", folder);
        }
        drop(Server::start(command));
        for folder in folders {
            let has_key = folder.join("jwt.key").exists();
            assert_eq!(has_key, folder == expected, "{}", folder.display());
        }
        fs::remove_dir_all(expected).unwrap();
    }

    // A variable that is empty names no folder.
    let mut command = program(home.path());
    command.env("CAVE_DATA_DIR", "").current_dir(home.path());
    drop(Server::start(command));
    assert!(below_home.join("jwt.key").exists());
    assert!(!home.path().join("jwt.key").exists());
}

#[test]
fn a_key_that_others_can_read_ends_the_start() {
    let home = TempDir::new().unwrap();
    drop(Server::start(program(home.path())));
    let file = home.path().join(".cave/jwt.key");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let output = Server::refused(program(home.path()));
    assert!(output.contains(file.to_str().unwrap()), "{output}");
    let key = key(&home.path().join(".cave"));
    assert!(!output.contains(&key[..8]), "{output}");
}

/// RFC 7518, section 3.2: a key for HS256 has at least 256 bits.
#[test]
fn a_secret_that_is_too_short_ends_the_start() {
    let home = TempDir::new().unwrap();
    for secret in ["", "Quite-Short", "Quite-Short-and-31-bytes-long-0"] {
        let mut command = program(home.path());
        command.env("CAVE_JWT_SECRET", secret);
        let output = Server::refused(command);
        for part in ["CAVE_JWT_SECRET", "32", "RFC 7518"] {
            assert!(output.contains(part), "{output}");
        }
        assert!(!output.contains("Quite-Short"), "{output}");
    }
    assert!(!home.path().join(".cave").join("jwt.key").exists());
}

#[test]
fn a_secret_of_32_bytes_is_the_key_and_needs_no_file() {
    let home = TempDir::new().unwrap();
    let secret = "x".repeat(32);
    let mut command = program(home.path());
    command.env("CAVE_JWT_SECRET", &secret);
    let server = Server::start(command);
    assert!(checks_with(&server, &secret));
    assert!(!home.path().join(".cave").join("jwt.key").exists());
}

#[test]
fn without_a_folder_there_is_no_key() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.env_remove("HOME");
    let output = Server::refused(command);
    for way_out in ["--data-dir", "CAVE_DATA_DIR", "CAVE_JWT_SECRET"] {
        assert!(output.contains(way_out), "{output}");
    }
}

/// The two places that sign a token, `/api/auth/token` and the sign-in page,
/// and the check in front of every path.
#[test]
fn there_is_one_key_for_every_place() {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.env("CAVE_DEV_MODE", "true");
    let server = Server::start(command);

    let (status, answer) = server.ask(
        "POST",
        "/api/auth/token",
        "Content-Type: application/json\r\n",
        r#"{"sub":"someone","email":"someone@example.com","roles":[]}"#,
    );
    assert_eq!(status, 201, "{answer}");
    let (_, rest) = answer.split_once(r#""token":""#).unwrap();
    let (issued, _) = rest.split_once('"').unwrap();
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(issued)).0, 200);

    let (status, answer) = server.ask(
        "POST",
        "/api/auth/login",
        "Content-Type: application/x-www-form-urlencoded\r\n",
        "username=admin%40platform&password=admin",
    );
    assert_eq!(status, 303, "{answer}");
    let (_, rest) = answer.split_once("cave_session=").unwrap();
    let (session, _) = rest.split_once(';').unwrap();
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(session)).0, 200);

    assert!(checks_with(&server, &key(&home.path().join(".cave"))));
}
