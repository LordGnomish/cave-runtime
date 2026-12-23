// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which addresses are for this computer alone: only a server on one of them
//! gets the token that is meant for it.

use cavectl::client::is_this_computer;

#[test]
fn a_loopback_address_is_this_computer() {
    for server in [
        "http://127.0.0.1",
        "http://127.0.0.1:8080",
        "http://127.0.0.1:8080/below/a/path",
        "https://127.0.0.1:6443",
        "http://127.8.9.10:8080",
        "http://[::1]:8080",
        "https://[::1]",
        "http://[0:0:0:0:0:0:0:1]:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://localhost:8080",
        "http://LOCALHOST:8080",
        // The same address in the other ways a URL can have it.
        "http://127.1:8080",
        "http://2130706433:8080",
        "http://user:password@127.0.0.1:8080",
    ] {
        assert!(is_this_computer(server), "{server}");
    }
}

/// What a name stands for is up to a name server, and may be something else a
/// moment later. Of the names only `localhost` is taken.
#[test]
fn everything_else_is_not() {
    for server in [
        "",
        "localhost",
        "localhost:8080",
        "127.0.0.1:8080",
        "http://",
        "file:///localhost",
        "http://server.example.com",
        "http://localhost.example.com",
        "http://localhost.:8080",
        "http://notlocalhost.example.com",
        "http://127.0.0.1.example.com",
        "http://localhost@server.example.com",
        "http://127.0.0.1:8080@server.example.com",
        "http://server.example.com/#@localhost",
        "http://server.example.com?@127.0.0.1",
        "http://server.example.com/127.0.0.1",
        "http://0.0.0.0:8080",
        "http://[::]:8080",
        "http://192.0.2.1:8080",
        "http://[2001:db8::1]:8080",
        "http://[::ffff:192.0.2.1]:8080",
    ] {
        assert!(!is_this_computer(server), "{server}");
    }
}
