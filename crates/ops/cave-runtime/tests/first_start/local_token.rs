// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The token for the administrator at this computer, which the server keeps
//! beside its key.

use crate::address::address_for_others;
use crate::browser::{Browser, location};
use crate::server::{NEEDS_A_TOKEN, Server, permissive, program, program_on};
use serde_json::Value;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{PermissionsExt, chown};
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// The token for `server`, whose home folder is `home`.
fn token(server: &Server, home: &Path) -> String {
    let text = fs::read_to_string(server.token_file(&home.join(".cave"))).unwrap();
    text.trim_end().to_owned()
}

/// The names of the files with a token in `folder`, in order.
fn token_files(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("token"))
        .collect();
    names.sort();
    names
}

#[test]
fn whoever_can_read_the_file_is_the_administrator() {
    let home = TempDir::new().unwrap();
    let server = Server::start(permissive(&program(home.path())));
    let about = fs::metadata(server.token_file(&home.path().join(".cave"))).unwrap();
    assert_eq!(about.permissions().mode() & 0o7777, 0o600);

    let token = token(&server, home.path());
    // The second path is one of those that ask for the role as well.
    for path in [NEEDS_A_TOKEN, "/api/upstream/tracker"] {
        assert_eq!(server.get(path, None).0, 401, "{path}");
        assert_eq!(server.get(path, Some(&token)).0, 200, "{path}");
    }
    let (_, who) = server.get("/api/auth/me", Some(&token));
    let who: Value = serde_json::from_str(&who).unwrap();
    assert_eq!(who["roles"], serde_json::json!(["platform_admin"]));
    // A server that is killed leaves it behind, so it is not good for long.
    let left = who["exp"].as_i64().unwrap() - chrono::Utc::now().timestamp();
    assert!((60..=120).contains(&left), "{left}");
}

/// The one that is there may be from an earlier key, or may have ended while
/// no server was running.
#[test]
fn a_start_writes_a_token_that_fits() {
    let home = TempDir::new().unwrap();
    let first = Server::start(program(home.path()));
    let earlier = token(&first, home.path());
    let port = first.address.port();
    // It is killed, so the file stays.
    drop(first);
    fs::remove_file(home.path().join(".cave/jwt.key")).unwrap();
    let server = Server::start(program_on(port, home.path()));
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(&earlier)).0, 401);
    let now = token(&server, home.path());
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(&now)).0, 200);
}

/// It is looked for all the time, so that there is a good one as soon as a
/// computer wakes up, whose clock has gone on without the server.
#[test]
fn there_is_a_good_one_within_seconds() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let file = server.token_file(&home.path().join(".cave"));
    fs::remove_file(&file).unwrap();
    let since = Instant::now();
    while !file.exists() {
        assert!(since.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    let token = token(&server, home.path());
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(&token)).0, 200);
}

/// The file says which server it is for: the address and the port where
/// programs on this computer find it.
#[test]
fn the_file_is_named_for_the_address_and_the_port() {
    for (listens, names) in [
        ("127.0.0.1", &["127.0.0.1"][..]),
        ("0.0.0.0", &["127.0.0.1"]),
        ("::1", &["__1"]),
        ("::", &["127.0.0.1", "__1"]),
    ] {
        // Not every computer has IPv6.
        if TcpListener::bind((listens, 0)).is_err() {
            continue;
        }
        let home = TempDir::new().unwrap();
        let mut command = program(home.path());
        command.args(["--bind", listens]);
        let server = Server::start(command);
        let port = server.address.port();
        let expected = names
            .iter()
            .map(|ip| format!("local-admin-{ip}-{port}.token"));
        let found = token_files(&home.path().join(".cave"));
        assert_eq!(found, expected.collect::<Vec<_>>(), "{listens}");
        assert!(server.stop().contains(&found[0]));
    }
}

/// Says that a test is left out here. To standard error itself: the harness
/// keeps to itself what a test that passes prints.
fn left_out(test: &str, why: &str) {
    let line = format!("LEFT OUT {test}: {why}\n");
    std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
}

/// Whoever has the port on 127.0.0.1 is somebody else then.
#[test]
fn a_server_that_is_not_there_for_this_computer_writes_none() {
    let Some(ip) = address_for_others() else {
        let test = "local_token::a_server_that_is_not_there_for_this_computer_writes_none";
        return left_out(test, "this computer has no address for others");
    };
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command.args(["--bind", &ip.to_string()]);
    let server = Server::start(command);
    assert!(token_files(&home.path().join(".cave")).is_empty());
    let output = server.stop();
    let lines = output.lines();
    let notes = lines.filter(|line| line.contains("no token for the administrator"));
    assert_eq!(notes.count(), 1, "{output}");
}

/// Ctrl-C, and what `kill`, launchd and a container runtime send. Whoever waits
/// for the server sees that it ended by that.
#[test]
fn a_server_that_ends_takes_it_along() {
    for (signal, number) in [("INT", 2), ("TERM", 15)] {
        for listens in ["127.0.0.1", "0.0.0.0"] {
            let home = TempDir::new().unwrap();
            let folder = home.path().join(".cave");
            let mut command = program(home.path());
            command.args(["--bind", listens]);
            let server = Server::start(command);
            let file = server.token_file(&folder);
            assert!(file.exists());
            let address = (std::net::Ipv4Addr::LOCALHOST, server.address.port());
            std::thread::scope(|scope| {
                // Somebody else can have the port as soon as it is free. The
                // file is gone by then.
                let gone_first = scope.spawn(|| {
                    while TcpStream::connect(address).is_ok() {}
                    !file.exists()
                });
                server.end_by(signal, number);
                assert!(gone_first.join().unwrap(), "{signal} {listens}");
            });
            assert!(token_files(&folder).is_empty(), "{signal} {listens}");
            assert!(folder.join("jwt.key").exists());
        }
    }
}

/// One has a key from outside, the other makes its own.
#[test]
fn two_servers_with_one_folder_have_a_file_each() {
    let home = TempDir::new().unwrap();
    let first = Server::start(program(home.path()));
    let mut command = program(home.path());
    command.env("CAVE_JWT_SECRET", "x".repeat(32));
    let second = Server::start(command);
    let [of_first, of_second] = [&first, &second].map(|server| token(server, home.path()));
    for (server, token, status) in [
        (&first, &of_first, 200),
        (&first, &of_second, 401),
        (&second, &of_second, 200),
        (&second, &of_first, 401),
    ] {
        assert_eq!(server.get(NEEDS_A_TOKEN, Some(token)).0, status);
    }
    second.end_by("TERM", 15);
    assert_eq!(token(&first, home.path()), of_first);
}

/// With a key from outside nothing in the folder ends the start, and there is
/// no token where another user decides what is in it. Only root can give a
/// folder away here.
#[test]
fn a_folder_of_another_user_gets_none() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join(".cave");
    fs::create_dir(&folder).unwrap();
    if chown(&folder, Some(12345), None).is_err() {
        let test = "local_token::a_folder_of_another_user_gets_none";
        return left_out(test, "it needs root");
    }
    let output = Server::refused(program(home.path()));
    for part in [folder.to_str().unwrap(), "12345", "CAVE_JWT_SECRET"] {
        assert!(output.contains(part), "{output}");
    }
    let mut command = program(home.path());
    command.env("CAVE_JWT_SECRET", "x".repeat(32));
    let output = Server::start(command).stop();
    assert!(
        output.contains("no token for the administrator"),
        "{output}"
    );
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// What a cluster has in memory is on the disk when the server has ended.
#[test]
fn a_server_with_a_cluster_ends_in_order_too() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join(".cave");
    // The port of its etcd is 4064 below that of its apiserver. Both are
    // below those the system gives to whoever asks for any port (from 32768),
    // as the other tests do at the same time.
    let is_free = |port| TcpListener::bind(("127.0.0.1", port)).is_ok();
    let first = 20_000 + (std::process::id() % 10_000) as u16;
    let port = (first..32_000)
        .find(|port| is_free(*port) && is_free(port - 4064))
        .unwrap();
    let made = std::process::Command::new(env!("CARGO_BIN_EXE_cave-runtime"))
        .args(["cluster", "init", "--cluster-name", "for-a-test"])
        .args(["--advertise-address", &format!("127.0.0.1:{port}")])
        .arg("--data-dir")
        .arg(&folder)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    for (signal, number) in [("INT", 2), ("TERM", 15)] {
        let server = Server::start(program(home.path()));
        let snapshot = folder.join("etcd/snapshot.bin");
        let _ = fs::remove_file(&snapshot);
        server.end_by(signal, number);
        assert!(snapshot.exists(), "{signal}");
        assert!(
            token_files(&folder)
                .iter()
                .all(|name| !name.starts_with("local-admin"))
        );
    }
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
    let server = Server::start(command);
    let file = server.token_file(&folder);
    let output = server.stop();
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
    command.env("RUST_LOG", "trace");
    let server = Server::start(command);
    let token = token(&server, home.path());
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
    let made = home.path().join(".cave/first-admin.password");
    let made = fs::read_to_string(made).unwrap().trim_end().to_owned();
    let chosen = "what the administrator has chosen";
    let mut browser = Browser::new(&server);
    let form = browser.sign_in_form("/");
    let (_, answer) = form.send(&server, "admin", &made, Some(chosen));
    browser.get(location(&answer));
    let headers = browser.headers();
    let cookies = browser.cookies;
    assert_eq!(server.ask("GET", NEEDS_A_TOKEN, &headers, "").0, 200);

    let key = fs::read_to_string(home.path().join(".cave/jwt.key")).unwrap();
    let output = server.stop();
    assert!(output.contains("TRACE"), "{output}");
    for (name, secret) in [
        ("key", key.trim_end()),
        ("token", signature),
        ("session", &cookies["__Host-cave_session"]),
        ("token of the page", &cookies["__Host-cave_csrf"]),
        ("first password", &made),
        ("password", chosen),
    ] {
        assert!(!output.contains(secret), "the {name} is in the output");
        assert!(!answers.contains(secret), "the {name} is in an answer");
    }
}
