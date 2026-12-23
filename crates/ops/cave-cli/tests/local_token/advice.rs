// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `cavectl` says when the server wants a token, or another one. It is
//! one line with what to do, and no token in it.

use crate::asked::{Asked, GIVEN, LOCAL, PUT, cavectl, file_in, home, run};
use std::fs;
use std::net::{Ipv6Addr, SocketAddr};
use std::process::Command;

const REFUSED: &str = "401 Unauthorized";

/// What `command` says when it is refused.
fn advice(command: &mut Command) -> String {
    let output = run(command, PUT);
    let message = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(3), "{message}");
    assert!(output.stdout.is_empty(), "{message}");
    assert_eq!(message.lines().count(), 1, "{message}");
    for token in [LOCAL, GIVEN] {
        assert!(!message.contains(token), "{message}");
    }
    // Whatever is wrong, this is one way out.
    for way_out in ["CAVE_TOKEN", "--token"] {
        assert!(message.contains(way_out), "{message}");
    }
    message
}

#[test]
fn without_a_token_it_says_where_there_should_be_one() {
    let server = Asked::new(REFUSED);
    let home = home(server.address);
    let file = file_in(home.path(), server.address);
    fs::remove_file(&file).unwrap();
    let message = advice(&mut cavectl(home.path(), &server.url()));
    assert_eq!(server.tokens(), [None]);
    // The server can be at another port, or have another folder.
    for part in [file.to_str().unwrap(), "--server", "CAVE_DATA_DIR"] {
        assert!(message.contains(part), "{message}");
    }

    // `localhost` is two addresses.
    let url = format!("http://localhost:{}", server.address.port());
    let message = advice(&mut cavectl(home.path(), &url));
    let at_v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, server.address.port()));
    for file in [file, file_in(home.path(), at_v6)] {
        assert!(message.contains(file.to_str().unwrap()), "{message}");
    }

    // Without a folder there is no such place.
    let mut command = cavectl(home.path(), &server.url());
    advice(command.env_remove("HOME"));
}

#[test]
fn a_file_that_cannot_be_read_is_named() {
    let server = Asked::new(REFUSED);
    let home = home(server.address);
    let file = file_in(home.path(), server.address);
    for damaged in [&b""[..], b"\n", b"two words", b"one\ntwo", &[0xff; 9]] {
        fs::write(&file, damaged).unwrap();
        let message = advice(&mut cavectl(home.path(), &server.url()));
        assert_eq!(server.tokens(), [None], "{message}");
        assert!(message.contains(file.to_str().unwrap()), "{message}");
    }
    // Nobody can read this one, not even root.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let message = advice(&mut cavectl(home.path(), &server.url()));
    assert!(message.contains(file.to_str().unwrap()), "{message}");
}

#[test]
fn a_local_token_that_is_refused_is_named_by_its_file() {
    let server = Asked::new(REFUSED);
    let home = home(server.address);
    let message = advice(&mut cavectl(home.path(), &server.url()));
    let file = file_in(home.path(), server.address);
    // It can be from a server that was killed, and this is another one.
    for part in [file.to_str().unwrap(), "--server", "CAVE_DATA_DIR"] {
        assert!(message.contains(part), "{message}");
    }

    // One that was given is not in that file.
    let message = advice(cavectl(home.path(), &server.url()).env("CAVE_TOKEN", GIVEN));
    assert!(!message.contains(file.to_str().unwrap()), "{message}");
}

#[test]
fn a_server_elsewhere_does_not_get_the_local_one() {
    let proxy = Asked::new(REFUSED);
    let home = home(proxy.address);
    let mut command = cavectl(home.path(), "http://server.example.com");
    let message = advice(command.env("http_proxy", proxy.url()));
    assert!(message.contains("this computer"), "{message}");
}

/// Where the request ended up, for whoever wants to ask there.
#[test]
fn an_address_that_was_not_named_is_named() {
    let next = Asked::new(REFUSED);
    let location = format!("503 Service Unavailable\r\nLocation: {}", next.url());
    let first = Asked::new(&location);
    let home = home(first.address);
    let message = advice(&mut cavectl(home.path(), &first.url()));
    assert!(message.contains(&next.url()), "{message}");
}

/// They are sent instead of a token, and are as secret as one.
#[test]
fn a_user_and_a_password_in_the_address_are_the_reason() {
    let server = Asked::new(REFUSED);
    let home = home(server.address);
    let url = format!("http://user:open-sesame@{}", server.address);
    for token in ["", GIVEN] {
        let message = advice(cavectl(home.path(), &url).env("CAVE_TOKEN", token));
        assert!(message.contains("password"), "{message}");
        assert!(!message.contains("open-sesame"), "{message}");
    }
    // Nobody is there any more.
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://user:open-sesame@{}", gone.local_addr().unwrap());
    drop(gone);
    let output = run(&mut cavectl(home.path(), &url), PUT);
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("127.0.0.1"), "{message}");
    assert!(!message.contains("open-sesame"), "{message}");

    // Whoever has forgotten to write a slash as `%2F` has no address.
    let output = run(
        &mut cavectl(home.path(), "http://user:open/sesame@127.0.0.1:1"),
        PUT,
    );
    let message = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(message.contains("127.0.0.1:1"), "{message}");
    for part in ["open", "sesame"] {
        assert!(!message.contains(part), "{message}");
    }
}

/// The help shows the values of the environment, and this one is a secret.
#[test]
fn the_help_does_not_show_a_token() {
    let home = home("127.0.0.1:8080".parse().unwrap());
    for args in [&["--help"][..], &["etcd", "put", "--help"]] {
        let mut command = cavectl(home.path(), "http://localhost:8080");
        let output = run(command.env("CAVE_TOKEN", GIVEN), args);
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains("CAVE_TOKEN"), "{help}");
        assert!(!help.contains(GIVEN), "{help}");
    }
}
