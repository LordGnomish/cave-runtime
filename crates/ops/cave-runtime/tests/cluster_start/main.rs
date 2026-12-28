// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The program itself on the folder of a cluster: what it does at the start,
//! and what it says about it. Its ports are those the system picks.
#![cfg(unix)]

mod restarts;
#[allow(dead_code)]
#[path = "../first_start/server.rs"]
mod server;
mod status;

use server::{Server, permissive, program};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// `cluster init` in `folder` for a node with the apiserver at `address`, under
/// a umask that takes no permission away.
fn init(home: &Path, folder: &Path, address: &str) {
    let mut command = program(home);
    command.args(["cluster", "init", "--cluster-name", "started"]);
    command.args(["--advertise-address", address, "--data-dir"]);
    let output = permissive(command.arg(folder)).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn init_says_that_fewer_than_three_nodes_are_for_trying_out() {
    let home = TempDir::new().unwrap();
    for (peers, warns) in [
        ("", true),
        ("2:192.0.2.2:6443", true),
        ("2:192.0.2.2:6443,3:192.0.2.3:6443", false),
    ] {
        let folder = home.path().join(format!("cluster-{}", peers.len()));
        let mut command = program(home.path());
        command.args(["cluster", "init", "--advertise-address", "192.0.2.1:6443"]);
        if !peers.is_empty() {
            command.args(["--bootstrap-strategy", "multi", "--peers", peers]);
        }
        let output = command.arg("--data-dir").arg(folder).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let said = String::from_utf8(output.stdout).unwrap();
        assert_eq!(said.contains("for trying out"), warns, "{peers}: {said}");
    }
}

/// Both ports are those the system picks.
const ANY: &str = "127.0.0.1:0";

/// The program on the data folder `folder`.
fn on(home: &Path, folder: &Path) -> Command {
    let mut command = program(home);
    command.arg("--data-dir").arg(folder);
    command
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

const SECRETS: [&str; 5] = [
    "pki/ca.key",
    "pki/admin.key",
    "pki/sa.key",
    "kubeconfig/admin.kubeconfig",
    "bootstrap-tokens.json",
];

#[test]
fn init_closes_what_it_makes_from_the_beginning() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("cluster");
    init(home.path(), &folder, ANY);
    assert_eq!(mode(&folder), 0o700);
    for file in SECRETS {
        assert_eq!(mode(&folder.join(file)), 0o600, "{file}");
    }
    // What everybody may know stays as the umask has it.
    assert_eq!(mode(&folder.join("pki/ca.crt")), 0o666);
}

/// One line, at the start that closes them, with what to do about it.
#[test]
fn what_was_open_to_others_is_closed_and_pointed_out() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("cluster");
    init(home.path(), &folder, ANY);
    let output = Server::start(on(home.path(), &folder)).stop();
    let lines = |output: &str| {
        let about = |line: &&str| line.contains("WARN") && line.contains("open to other users");
        let lines = output.lines().filter(about);
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    assert!(lines(&output).is_empty(), "{output}");

    fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
    for file in SECRETS {
        fs::set_permissions(folder.join(file), Permissions::from_mode(0o644)).unwrap();
    }
    let output = Server::start(on(home.path(), &folder)).stop();
    let found = lines(&output);
    assert_eq!(found.len(), 1, "{output}");
    for text in SECRETS.iter().chain(&["cluster init"]) {
        assert!(found[0].contains(text), "{text} in {}", found[0]);
    }
    assert_eq!(mode(&folder), 0o700);
    for file in SECRETS {
        assert_eq!(mode(&folder.join(file)), 0o600, "{file}");
    }
    let output = Server::start(on(home.path(), &folder)).stop();
    assert!(lines(&output).is_empty(), "{output}");
}

/// There is no start with less than was asked for: neither ports that let
/// everybody in, nor a server without them.
#[test]
fn a_cluster_that_cannot_open_its_ports_ends_the_program() {
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = other.local_addr().unwrap().to_string();
    type Change<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Change); 4] = [
        ("pki/ca.crt", &|folder| {
            fs::remove_file(folder.join("pki/ca.crt")).unwrap();
        }),
        ("pki/ca.crt", &|folder| {
            fs::write(folder.join("pki/ca.crt"), "").unwrap();
        }),
        ("pki/apiserver.crt", &|folder| {
            fs::remove_file(folder.join("pki/apiserver.crt")).unwrap();
        }),
        ("cannot listen on 127.0.0.1:", &|folder| {
            let file = folder.join("cluster.json");
            let manifest = fs::read_to_string(&file).unwrap();
            fs::write(&file, manifest.replace("127.0.0.1:0", &taken)).unwrap();
        }),
    ];
    for (named, change) in cases {
        let home = TempDir::new().unwrap();
        let folder = home.path().join("cluster");
        init(home.path(), &folder, ANY);
        change(&folder);
        let output = Server::refused(on(home.path(), &folder));
        assert!(output.contains(named), "{named} in {output}");
        assert!(!output.contains("CAVE Runtime listening"), "{output}");
    }
}

/// A cluster in the usual place is not the one of a server that has been given
/// another folder.
#[test]
fn the_folder_that_is_named_is_the_only_one() {
    let home = TempDir::new().unwrap();
    init(home.path(), &home.path().join(".cave"), ANY);
    let detected = "production-mode cluster detected";
    let output = Server::start(program(home.path())).stop();
    assert!(output.contains(detected), "{output}");
    let other = home.path().join("other");
    let output = Server::start(on(home.path(), &other)).stop();
    assert!(!output.contains(detected), "{output}");
    let mut command = program(home.path());
    command.env("CAVE_DATA_DIR", &other);
    let output = Server::start(command).stop();
    assert!(!output.contains(detected), "{output}");
}

/// Port 8080, where `cavectl` asks, has the objects of the cluster and not
/// others of its own.
#[test]
fn what_is_written_on_port_8080_is_written_to_the_cluster() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("cluster");
    init(home.path(), &folder, ANY);
    // One of the namespaces that the first start puts into the cluster.
    let path = "/api/v1/namespaces/cave-system";
    let server = Server::start(on(home.path(), &folder));
    let token = fs::read_to_string(server.token_file(&folder)).unwrap();
    let (status, answer) = server.get(path, Some(token.trim()));
    assert_eq!(status, 200, "{answer}");
    let bearer = format!("Authorization: Bearer {}\r\n", token.trim());
    let (status, answer) = server.ask("DELETE", path, &bearer, "");
    assert_eq!(status, 200, "{answer}");
    server.end_by("TERM", 15);
    // The next server knows it from the files of the cluster.
    let server = Server::start(on(home.path(), &folder));
    let token = fs::read_to_string(server.token_file(&folder)).unwrap();
    let (status, answer) = server.get(path, Some(token.trim()));
    assert_eq!(status, 404, "{answer}");
}
