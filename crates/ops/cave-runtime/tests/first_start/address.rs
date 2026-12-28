// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who can reach the server.

use crate::server::{NEEDS_A_TOKEN, Server, program, program_on};
#[cfg(target_os = "linux")]
use std::io::{Read, Write};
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
    let modes: &[bool] = match cfg!(feature = "developer-mode") {
        true => &[false, true],
        false => &[false],
    };
    for &dev_mode in modes {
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

/// It ends with what to do. The file with a token is for the server that has
/// the port: it stays, also when the other one has another key.
#[test]
fn a_port_that_is_taken_ends_the_start() {
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let port = server.address.port();
    let mut command = program_on(port, home.path());
    command.env("CAVE_JWT_SECRET", "x".repeat(32));
    let output = Server::refused(command);
    for part in [&port.to_string(), "--port", "--bind"] {
        assert!(output.contains(part), "{output}");
    }
    let file = server.token_file(&home.path().join(".cave"));
    let token = std::fs::read_to_string(file).unwrap();
    assert_eq!(server.get(NEEDS_A_TOKEN, Some(token.trim_end())).0, 200);
}

/// In the morning, or when a proxy starts again. The system keeps those who
/// come until the server has time for them, and what they have sent, also when
/// that is in pieces.
#[cfg(target_os = "linux")]
#[test]
fn many_who_come_at_once_wait_for_the_server() {
    let most = std::fs::read_to_string("/proc/sys/net/core/somaxconn").unwrap();
    // The system has room for so many, and for 128 when a server does not ask.
    let many = most.trim().parse::<usize>().unwrap().min(300);
    let home = TempDir::new().unwrap();
    let server = Server::start(program(home.path()));
    let come = |waiting| {
        let client = TcpStream::connect_timeout(&server.address, Duration::from_secs(5));
        let mut client = client.unwrap_or_else(|e| panic!("there is room for {waiting}: {e}"));
        for piece in ["GET", " /healthz HTTP/1.1\r\n", "Host: localhost\r\n"] {
            client.write_all(piece.as_bytes()).unwrap();
        }
        client
    };
    let clients: Vec<_> = server.pause_for(|| (0..many).map(come).collect());
    for mut client in clients {
        client.write_all(b"Connection: close\r\n\r\n").unwrap();
        let time = Duration::from_secs(60);
        client.set_read_timeout(Some(time)).unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    }
}

/// The image gives the program its settings in the `Dockerfile`: other
/// arguments after its name take the place of the ones there, and a variable
/// that is set for a container counts.
#[test]
fn the_image_listens_for_others_unless_it_is_told_otherwise() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Dockerfile");
    let text = std::fs::read_to_string(file).unwrap();
    let setting = |name| text.lines().find_map(|line| line.strip_prefix(name));
    let arguments: Vec<String> = serde_json::from_str(setting("CMD ").unwrap()).unwrap();
    let bind = setting("ENV CAVE_BIND=").unwrap();
    let everywhere = IpAddr::from(Ipv4Addr::UNSPECIFIED);
    let here = IpAddr::from(Ipv4Addr::LOCALHOST);
    let own = ["serve", "--data-dir"].map(str::to_owned).to_vec();
    for (arguments, bind, expected) in [
        (&arguments, bind, everywhere),
        (&own, bind, everywhere),
        (&arguments, "127.0.0.1", here),
    ] {
        let home = TempDir::new().unwrap();
        let mut command = program(home.path());
        command.args(arguments).env("CAVE_BIND", bind);
        if arguments.last().is_some_and(|last| last == "--data-dir") {
            command.arg(home.path().join("data"));
        }
        let server = Server::start(command);
        assert_eq!(server.address.ip(), expected, "{arguments:?} {bind}");
    }
}
