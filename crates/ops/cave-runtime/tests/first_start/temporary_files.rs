// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The files of the layers that clients push are there as long as the server.

use crate::server::{Server, program};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// The digest of "hello world".
const DIGEST: &str = "sha256:b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

fn program_with(home: &Path, temporary: &Path) -> Command {
    let mut command = program(home);
    command.env("TMPDIR", temporary);
    command
}

/// The folders of servers in `temporary`, each with the number of its layers.
/// There is nothing else.
fn folders(temporary: &Path) -> Vec<usize> {
    let names = |folder: &Path| -> Vec<String> {
        let all = fs::read_dir(folder).unwrap();
        all.map(|one| one.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    let mut counts = Vec::new();
    for server in names(temporary) {
        assert!(server.starts_with("cave-runtime-"), "{server}");
        let files = names(&temporary.join(server));
        let layers = files.iter().filter(|file| file.starts_with("cave-layer-"));
        counts.push(layers.count());
    }
    counts.sort();
    counts
}

/// Pushes a layer, the way a client does it.
fn push(server: &Server, home: &Path) {
    let token = fs::read_to_string(server.token_file(&home.join(".cave"))).unwrap();
    let token = format!("Authorization: Bearer {}\r\n", token.trim_end());
    let begun = server.ask("POST", "/v2/a/b/blobs/uploads/", &token, "");
    assert_eq!(begun.0, 202, "{}", begun.1);
    let mut lines = begun.1.lines();
    let place = lines.find_map(|line| line.strip_prefix("location: "));
    let end = format!("{}?digest={DIGEST}", place.expect("a place"));
    let ended = server.ask("PUT", &end, &token, "hello world");
    assert_eq!(ended.0, 201, "{}", ended.1);
}

#[test]
fn nothing_of_a_server_that_has_ended_stays() {
    let (home, temporary) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    for (signal, number) in [("TERM", 15), ("INT", 2)] {
        let server = Server::start(program_with(home.path(), temporary.path()));
        push(&server, home.path());
        assert_eq!(folders(temporary.path()), [1]);
        server.end_by(signal, number);
        assert_eq!(folders(temporary.path()), [0; 0], "{signal}");
    }
}

#[test]
fn a_start_removes_what_a_killed_server_has_left() {
    let (home, temporary) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let other_home = TempDir::new().unwrap();
    let killed = Server::start(program_with(home.path(), temporary.path()));
    let running = Server::start(program_with(other_home.path(), temporary.path()));
    push(&killed, home.path());
    push(&running, other_home.path());
    killed.stop();
    assert_eq!(folders(temporary.path()), [1, 1]);

    // What the running one has stays.
    let _next = Server::start(program_with(home.path(), temporary.path()));
    assert_eq!(folders(temporary.path()), [0, 1]);
}
