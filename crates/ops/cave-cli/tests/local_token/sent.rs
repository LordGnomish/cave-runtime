// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which token goes where.

use crate::asked::{Asked, GET, GIVEN, LOCAL, OK, PUT, cavectl, home, run};
use tempfile::TempDir;

fn local() -> Option<String> {
    Some(LOCAL.into())
}

fn given() -> Option<String> {
    Some(GIVEN.into())
}

#[test]
fn the_token_of_the_server_here_is_found() {
    let home = home();
    let server = Asked::new(OK);
    let port = server.address.port();
    for host in ["127.0.0.1", "localhost", "LocalHost"] {
        for args in [GET, PUT] {
            let url = format!("http://{host}:{port}");
            run(&mut cavectl(home.path(), &url), args);
            assert_eq!(server.tokens(), [local()], "{url}");
        }
    }
    // Not every computer has IPv6.
    if let Ok(server) = Asked::on("[::1]:0", OK) {
        run(&mut cavectl(home.path(), &server.url()), PUT);
        assert_eq!(server.tokens(), [local()]);
    }
}

/// Something else can listen on `::1` while the server has 127.0.0.1.
#[test]
fn localhost_is_where_the_server_listens() {
    let home = home();
    // Not every computer has IPv6.
    if let Ok(other) = Asked::on("[::1]:0", OK) {
        let url = format!("http://localhost:{}", other.address.port());
        run(&mut cavectl(home.path(), &url), PUT);
        assert!(other.tokens().is_empty());
    }
}

#[test]
fn the_folder_is_the_one_the_server_is_told() {
    let home = home();
    let elsewhere = TempDir::new().unwrap();
    std::fs::write(elsewhere.path().join("local-admin.token"), GIVEN).unwrap();
    let server = Asked::new(OK);
    run(
        cavectl(home.path(), &server.url()).env("CAVE_DATA_DIR", elsewhere.path()),
        PUT,
    );
    assert_eq!(server.tokens(), [given()]);
    // It is that folder or none, as for the server.
    run(
        cavectl(home.path(), &server.url()).env("CAVE_DATA_DIR", elsewhere.path().join("none")),
        PUT,
    );
    assert_eq!(server.tokens(), [None]);
    run(
        cavectl(home.path(), &server.url()).env("CAVE_DATA_DIR", ""),
        PUT,
    );
    assert_eq!(server.tokens(), [local()]);
}

#[test]
fn a_token_that_is_given_comes_first() {
    let home = home();
    let server = Asked::new(OK);
    let url = server.url();
    run(cavectl(home.path(), &url).env("CAVE_TOKEN", GIVEN), PUT);
    assert_eq!(server.tokens(), [given()]);
    let option = [&["--token", GIVEN], PUT].concat();
    run(cavectl(home.path(), &url).env("CAVE_TOKEN", "x"), &option);
    assert_eq!(server.tokens(), [given()]);
    // Nothing is not a token.
    run(cavectl(home.path(), &url).env("CAVE_TOKEN", ""), PUT);
    assert_eq!(server.tokens(), [local()]);
}

/// These requests go through a proxy, which writes them down: no test asks a
/// computer outside.
#[test]
fn the_local_token_stays_on_this_computer() {
    let home = home();
    let proxy = Asked::new(OK);
    for server in [
        "http://server.example.com",
        "http://localhost.example.com:8080",
        "http://127.0.0.1.example.com:8080",
        "http://localhost@server.example.com",
        "http://127.0.0.1:8080@server.example.com",
        "http://server.example.com/localhost",
        "http://192.0.2.7:8080",
        "http://0.0.0.0:8080",
        "http://[2001:db8::1]:8080",
    ] {
        for args in [GET, PUT] {
            run(
                cavectl(home.path(), server).env("http_proxy", proxy.url()),
                args,
            );
            assert_eq!(proxy.tokens(), [None], "{server}");
        }
        // One that is given is for the server that is named.
        run(
            cavectl(home.path(), server)
                .env("http_proxy", proxy.url())
                .env("CAVE_TOKEN", GIVEN),
            PUT,
        );
        assert_eq!(proxy.tokens().len(), 1, "{server}");
    }
}

/// A proxy is another computer, and for it 127.0.0.1 is another one again.
#[test]
fn what_is_for_this_computer_goes_through_no_proxy() {
    let home = home();
    let proxy = Asked::new(OK);
    let server = Asked::new(OK);
    let port = server.address.port();
    for host in ["127.0.0.1", "localhost"] {
        for variable in ["http_proxy", "HTTP_PROXY", "ALL_PROXY"] {
            let url = format!("http://{host}:{port}");
            run(cavectl(home.path(), &url).env(variable, proxy.url()), PUT);
            assert_eq!(server.tokens(), [local()], "{variable} {url}");
            assert!(proxy.tokens().is_empty(), "{variable} {url}");
        }
    }
}

/// A server can send a request on: to the leader of its cluster, or as HTTP
/// has it. It goes on, and the token does not.
#[test]
fn no_token_goes_on_to_another_address() {
    let home = home();
    for (status, args) in [
        ("503 Service Unavailable", PUT),
        ("307 Temporary Redirect", PUT),
        ("308 Permanent Redirect", PUT),
        ("302 Found", GET),
        ("307 Temporary Redirect", GET),
    ] {
        let next = Asked::new(OK);
        let port = next.address.port();
        for location in [next.url(), format!("http://localhost:{port}")] {
            let first = Asked::new(&format!("{status}\r\nLocation: {location}"));
            run(&mut cavectl(home.path(), &first.url()), args);
            assert_eq!(first.tokens(), [local()], "{status} {location}");
            assert_eq!(next.tokens(), [None], "{status} {location}");

            run(
                cavectl(home.path(), &first.url()).env("CAVE_TOKEN", GIVEN),
                args,
            );
            assert_eq!(first.tokens(), [given()], "{status} {location}");
            assert_eq!(next.tokens(), [None], "{status} {location}");
        }
    }
}

/// The same address is the same server, also when it says so itself.
#[test]
fn the_token_goes_again_to_the_server_that_was_named() {
    let home = home();
    let server = Asked::new("503 Service Unavailable\r\nLocation: {itself}/");
    run(&mut cavectl(home.path(), &server.url()), PUT);
    assert_eq!(server.tokens(), vec![local(); 4]);
}
