// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which token goes where.

use crate::asked::{Asked, GET, GIVEN, LOCAL, OK, PUT, cavectl, file_in, home, run};
use std::net::SocketAddr;
use tempfile::TempDir;

fn local() -> Option<String> {
    Some(LOCAL.into())
}

fn given() -> Option<String> {
    Some(GIVEN.into())
}

#[test]
fn the_token_of_the_server_here_is_found() {
    let server = Asked::new(OK);
    let home_v4 = home(server.address);
    let port = server.address.port();
    for host in ["127.0.0.1", "localhost", "LocalHost"] {
        for args in [GET, PUT] {
            let url = format!("http://{host}:{port}");
            run(&mut cavectl(home_v4.path(), &url), args);
            assert_eq!(server.tokens(), [local()], "{url}");
        }
    }
    // Not every computer has IPv6.
    if let Ok(server) = Asked::on("[::1]:0", OK) {
        let home = home(server.address);
        for host in ["[::1]", "localhost"] {
            let url = format!("http://{host}:{}", server.address.port());
            run(&mut cavectl(home.path(), &url), PUT);
            assert_eq!(server.tokens(), [local()], "{url}");
        }
    }
}

/// Another program on this computer can be somebody else's.
#[test]
fn what_is_at_another_port_or_address_does_not_get_it() {
    let server = Asked::new(OK);
    let home = home(server.address);
    let other_port = Asked::new(OK);
    run(&mut cavectl(home.path(), &other_port.url()), PUT);
    assert_eq!(other_port.tokens(), [None]);

    // Only Linux has all of 127.0.0.0/8 without being asked.
    let same_port = format!("127.0.0.2:{}", server.address.port());
    if let Ok(other_address) = Asked::on(&same_port, OK) {
        run(&mut cavectl(home.path(), &other_address.url()), PUT);
        assert_eq!(other_address.tokens(), [None]);
    }
    assert!(server.tokens().is_empty());
}

/// `localhost` is two addresses, and somebody else can have the port on one of
/// them. The token goes to the one it is for, and a request without one to the
/// one where a server is that is not told anything else.
#[test]
fn localhost_is_where_the_server_listens() {
    // Not every computer has IPv6.
    let Ok(at_v6) = Asked::on("[::1]:0", OK) else {
        let line = "LEFT OUT sent::localhost_is_where_the_server_listens: there is no IPv6 here\n";
        // To standard error itself: the harness keeps what a passing test prints.
        std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
        return;
    };
    let port = at_v6.address.port();
    let url = format!("http://localhost:{port}");
    let at_v4 = SocketAddr::from(([127, 0, 0, 1], port));
    for home in [home(at_v4), TempDir::new().unwrap()] {
        run(&mut cavectl(home.path(), &url), PUT);
        run(cavectl(home.path(), &url).env("CAVE_TOKEN", GIVEN), PUT);
        assert!(at_v6.tokens().is_empty());
    }
}

#[test]
fn the_folder_is_the_one_the_server_is_told() {
    let server = Asked::new(OK);
    let home = home(server.address);
    let elsewhere = TempDir::new().unwrap();
    let name = file_in(home.path(), server.address);
    let file = elsewhere.path().join(name.file_name().unwrap());
    std::fs::write(file, GIVEN).unwrap();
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
    let server = Asked::new(OK);
    let home = home(server.address);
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

/// Somebody has named them for this server, and there is one header for all of
/// it: a request with two is refused by some servers, and others take the
/// wrong one.
#[test]
fn a_user_and_a_password_in_the_address_go_without_a_token() {
    let server = Asked::new("503 Service Unavailable\r\nLocation: {itself}/");
    let home = home(server.address);
    // `user:password` and `me@example.com:p:w` in base 64.
    for (named, value) in [
        ("user:password", "Basic dXNlcjpwYXNzd29yZA=="),
        ("me%40example.com:p%3Aw", "Basic bWVAZXhhbXBsZS5jb206cDp3"),
    ] {
        let url = format!("http://{named}@{}", server.address);
        run(&mut cavectl(home.path(), &url), GET);
        assert_eq!(server.shown(), [[value]], "{url}");
        // Also when the server sends the request on to itself.
        run(cavectl(home.path(), &url).env("CAVE_TOKEN", GIVEN), PUT);
        assert_eq!(server.shown(), vec![[value]; 4], "{url}");

        let next = Asked::new(OK);
        let first = Asked::new(&format!(
            "503 Service Unavailable\r\nLocation: {}",
            next.url()
        ));
        let url = format!("http://{named}@{}", first.address);
        run(&mut cavectl(home.path(), &url), PUT);
        assert_eq!(first.shown(), [[value]], "{url}");
        assert_eq!(next.shown(), [[""; 0]], "{url}");
    }
}

/// These requests go through a proxy, which writes them down: no test asks a
/// computer outside.
#[test]
fn the_local_token_stays_on_this_computer() {
    let proxy = Asked::new(OK);
    let home = home("127.0.0.1:8080".parse().unwrap());
    for server in [
        "http://server.example.com",
        "http://localhost.example.com:8080",
        "http://127.0.0.1.example.com:8080",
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
        assert_eq!(proxy.tokens(), [given()], "{server}");
    }
    // What stands before an `@` is a user.
    for server in [
        "http://localhost@server.example.com",
        "http://127.0.0.1:8080@server.example.com",
    ] {
        run(
            cavectl(home.path(), server).env("http_proxy", proxy.url()),
            PUT,
        );
        let shown = proxy.shown();
        assert!(shown[0][0].starts_with("Basic "), "{server}: {shown:?}");
        assert_eq!((shown.len(), shown[0].len()), (1, 1), "{server}: {shown:?}");
    }
}

/// A proxy is another computer, and for it 127.0.0.1 is another one again.
#[test]
fn what_is_for_this_computer_goes_through_no_proxy() {
    let proxy = Asked::new(OK);
    let server = Asked::new(OK);
    let home = home(server.address);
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

/// A server that is not the leader of its cluster names the one that is. The
/// request goes there, the token does not, and it does not come back when that
/// one sends the request on to itself.
#[test]
fn no_token_goes_on_to_a_leader_at_another_address() {
    for (answer, times) in [
        (OK, 1),
        ("302 Found\r\nLocation: /again", 11),
        ("307 Temporary Redirect\r\nLocation: /again", 11),
        ("503 Service Unavailable\r\nLocation: {itself}", 3),
    ] {
        let next = Asked::new(answer);
        let port = next.address.port();
        for location in [next.url(), format!("http://localhost:{port}")] {
            let unavailable = "503 Service Unavailable";
            let first = Asked::new(&format!("{unavailable}\r\nLocation: {location}"));
            let home = home(first.address);
            run(&mut cavectl(home.path(), &first.url()), PUT);
            assert_eq!(first.tokens(), [local()], "{answer} {location}");
            assert_eq!(next.tokens(), vec![None; times], "{answer} {location}");

            run(
                cavectl(home.path(), &first.url()).env("CAVE_TOKEN", GIVEN),
                PUT,
            );
            assert_eq!(first.tokens(), [given()], "{answer} {location}");
            assert_eq!(next.tokens(), vec![None; times], "{answer} {location}");
        }
    }
}

/// Where HTTP has a server send a request on, it goes on within that server
/// only: nobody has named the other one, and what is in the request is not for
/// it either.
#[test]
fn no_request_goes_on_to_a_server_that_was_not_named() {
    for (status, args) in [
        ("301 Moved Permanently", PUT),
        ("302 Found", PUT),
        ("307 Temporary Redirect", PUT),
        ("308 Permanent Redirect", PUT),
        ("302 Found", GET),
        ("303 See Other", GET),
        ("307 Temporary Redirect", GET),
    ] {
        let next = Asked::new(OK);
        let port = next.address.port();
        for location in [next.url(), format!("http://localhost:{port}")] {
            let first = Asked::new(&format!("{status}\r\nLocation: {location}/path"));
            let home = home(first.address);
            for token in ["", GIVEN] {
                let output = run(
                    cavectl(home.path(), &first.url()).env("CAVE_TOKEN", token),
                    args,
                );
                assert_eq!(first.tokens().len(), 1, "{status} {location}");
                assert!(next.shown().is_empty(), "{status} {location}");
                assert_eq!(output.status.code(), Some(1), "{status} {location}");
                // Whoever wants to ask there knows how.
                let message = String::from_utf8(output.stderr).unwrap();
                for part in [&status[..3], &location, "--server"] {
                    assert!(message.contains(part), "{message}");
                }
                assert!(!message.contains("/path"), "{message}");
            }
        }
    }
}

/// The same address is the same server, also when it says so itself.
#[test]
fn the_token_goes_again_to_the_server_that_was_named() {
    for (answer, args, times) in [
        ("503 Service Unavailable\r\nLocation: {itself}/", PUT, 4),
        (
            "307 Temporary Redirect\r\nLocation: {itself}/again",
            PUT,
            11,
        ),
        ("302 Found\r\nLocation: /again", GET, 11),
    ] {
        let server = Asked::new(answer);
        let home = home(server.address);
        let output = run(&mut cavectl(home.path(), &server.url()), args);
        assert_eq!(server.tokens(), vec![local(); times], "{answer}");
        assert!(!output.status.success(), "{answer}");
    }
}
