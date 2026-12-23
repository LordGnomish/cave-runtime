// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who can reach the server.

use crate::server::{Server, program};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;
use tempfile::TempDir;

fn answers_on(ip: IpAddr, server: &Server) -> bool {
    let address = SocketAddr::new(ip, server.address.port());
    TcpStream::connect_timeout(&address, Duration::from_secs(5)).is_ok()
}

/// The address this computer has for others, if it has one: the one it would
/// send from. Nothing is sent to find out.
pub fn address_for_others() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// The lines of the log with a warning about the address.
fn warnings(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("other computers"))
        .collect()
}

#[test]
fn without_an_address_only_this_computer_reaches_it() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    assert_eq!(server.address.ip(), Ipv4Addr::LOCALHOST);
    assert!(answers_on(Ipv4Addr::LOCALHOST.into(), &server));
    // On Linux all of 127.0.0.0/8 is this computer, and a server that listens
    // everywhere answers there too.
    assert!(!answers_on(Ipv4Addr::new(127, 0, 0, 2).into(), &server));
    if let Some(ip) = address_for_others() {
        assert!(!answers_on(ip, &server), "{ip}");
    }
    let output = server.stop();
    assert!(warnings(&output).is_empty(), "{output}");
}

#[test]
fn an_address_is_given_with_bind_or_in_the_environment() {
    let everywhere = IpAddr::from(Ipv4Addr::UNSPECIFIED);
    for (option, variable, expected) in [
        (Some("0.0.0.0"), None, everywhere),
        (None, Some("0.0.0.0"), everywhere),
        // The option is nearer than the variable.
        (
            Some("127.0.0.1"),
            Some("0.0.0.0"),
            Ipv4Addr::LOCALHOST.into(),
        ),
    ] {
        let home = TempDir::new().unwrap();
        let mut command = program(home.path());
        if let Some(address) = option {
            command.args(["--bind", address]);
        }
        if let Some(address) = variable {
            command.env("CAVE_BIND", address);
        }
        let server = Server::start(command);
        assert_eq!(server.address.ip(), expected);
        if let Some(ip) = address_for_others() {
            assert_eq!(answers_on(ip, &server), expected == everywhere, "{ip}");
        }
    }
}

/// One line, and it says what to do when that was not meant. With
/// `CAVE_DEV_MODE` whoever reaches the server gets a token from it, which is
/// more to know.
#[test]
fn an_address_for_others_is_pointed_out_in_the_log() {
    for dev_mode in [false, true] {
        let home = TempDir::new().unwrap();
        let mut command = program(home.path());
        command.args(["--bind", "0.0.0.0"]);
        if dev_mode {
            command.env("CAVE_DEV_MODE", "true");
        }
        let output = Server::start(command).stop();
        let warnings = warnings(&output);
        assert_eq!(warnings.len(), 1, "{output}");
        assert!(warnings[0].contains("--bind 127.0.0.1"), "{output}");
        assert_eq!(warnings[0].contains("CAVE_DEV_MODE"), dev_mode, "{output}");
    }
}
