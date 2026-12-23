// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The folder where `cave-runtime` keeps what outlives it, and where `cavectl`
//! finds what the server on the same computer has for it.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// The file with the key the server signs its tokens with.
pub const SIGNING_KEY: &str = "jwt.key";

/// The name of the file with a token for the administrator at this computer.
/// The token is for the server at `address` and for no other one: what is on
/// another port, or on the same port of another address, can be a program of
/// somebody else.
pub fn local_token(address: SocketAddr) -> String {
    // Not every file system takes a name with a colon.
    let ip = address.ip().to_canonical().to_string().replace(':', "_");
    format!("local-admin-{ip}-{}.token", address.port())
}

/// The folder `given` (`--data-dir`), or else `$CAVE_DATA_DIR`, or else
/// `$HOME/.cave`. `None` if there is none of the three.
pub fn find(given: Option<&Path>) -> Option<PathBuf> {
    // A variable that is empty names nothing.
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    given
        .map(Path::to_owned)
        .or_else(|| set("CAVE_DATA_DIR").map(PathBuf::from))
        .or_else(|| set("HOME").map(|home| Path::new(&home).join(".cave")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn name(address: &str) -> String {
        local_token(address.parse().unwrap())
    }

    #[test]
    fn the_file_with_a_token_is_named_for_one_server() {
        assert_eq!(name("127.0.0.1:8080"), "local-admin-127.0.0.1-8080.token");
        let addresses = [
            "127.0.0.1:8080",
            "127.0.0.1:80",
            "127.0.0.2:8080",
            "[::1]:8080",
            "[::1]:80",
        ];
        let names: HashSet<_> = addresses.map(name).into();
        assert_eq!(names.len(), addresses.len(), "{names:?}");
        // Neither a folder nor something a file system does not take.
        for name in names {
            let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
            assert!(name.bytes().all(plain), "{name}");
        }
    }

    /// Two ways to write one address are one server.
    #[test]
    fn an_address_has_one_name() {
        let mapped = name("[::ffff:127.0.0.1]:8080");
        assert_eq!(mapped, name("127.0.0.1:8080"));
        assert_eq!(name("[0:0:0:0:0:0:0:1]:8080"), name("[::1]:8080"));
    }
}
