// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A layer with more folders in each other than a process may have files
//! open. This is a program of its own because that limit is for all of its
//! threads. It needs root; without it the test says that it is left out.

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "common/layer.rs"]
mod layer;
#[path = "common/needs.rs"]
mod needs;

use cave_cri::layers::LayerStore;
use cave_cri::models::ImageConfig;
use layer::{image_of, Layer};
use nix::sys::resource::{getrlimit, setrlimit, Resource};
use std::path::Path;
use tar::EntryType;

/// A layer with a file below 500 folders.
fn deep() -> Layer {
    let name = format!("{}file", "a/".repeat(500));
    Layer::new()
        .named("name", EntryType::GNULongName, 0o644, name.as_bytes(), "")
        .file("short", b"x")
}

/// The names of what is in the folder `dir`.
fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn nothing_is_left_of_a_deep_layer() {
    if !needs::root("nothing_is_left_of_a_deep_layer") {
        return;
    }
    let (_, most) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
    setrlimit(Resource::RLIMIT_NOFILE, 200, most).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let store = LayerStore::new(state.clone());
    let image = |layer| image_of(dir.path(), vec![layer], ImageConfig::default());

    // One that is refused in the end.
    let refused = store.prepare(&image(deep().file_named("../file", b"")));
    assert!(refused.is_err());
    assert_eq!(names(&state.join("layers")), [""; 0]);

    // One that nobody needs any more.
    let unpacked = store.prepare(&image(deep())).unwrap();
    assert_eq!(names(&state.join("layers")), ["sha256"]);
    assert_eq!(names(&unpacked[0].folder), ["a"]);
    store.remove_except(&[], &[]).unwrap();
    assert_eq!(names(&state.join("layers")), ["sha256"]);
    assert_eq!(names(&state.join("layers/sha256")), [""; 0]);

    // One of which a program that has ended has left a part.
    let part = state.join("layers/.new-0/fs").join("a/".repeat(500));
    std::fs::create_dir_all(part).unwrap();
    store.remove_unfinished().unwrap();
    assert_eq!(names(&state.join("layers")), ["sha256"]);
    std::fs::remove_dir_all(&state).unwrap();
}
