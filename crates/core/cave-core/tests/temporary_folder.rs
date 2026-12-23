// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A folder for temporary files is there as long as whoever has made it.
#![cfg(unix)]

use cave_core::temporary_folder::{TemporaryFolder, remove_abandoned};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use tempfile::TempDir;

/// What `parent` has in it, in order.
fn names(parent: &Path) -> Vec<String> {
    let entries = fs::read_dir(parent).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The name of a folder that a server has left behind.
const ABANDONED: &str = "server-0123456789abcdef0123456789abcdef";

#[test]
fn a_folder_is_for_its_owner_and_goes_with_all_that_is_in_it() {
    let parent = TempDir::new().unwrap();
    let dropped = TemporaryFolder::new(parent.path(), "server").unwrap();
    let removed = TemporaryFolder::new(parent.path(), "server").unwrap();
    for folder in [&dropped, &removed] {
        let mode = fs::metadata(folder.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o700);
        fs::create_dir(folder.path().join("a")).unwrap();
        fs::write(folder.path().join("a/b"), "text").unwrap();
    }
    drop(dropped);
    assert_eq!(names(parent.path()).len(), 1);
    removed.remove().unwrap();
    assert!(names(parent.path()).is_empty());
}

#[test]
fn what_nobody_has_any_more_is_removed() {
    let parent = TempDir::new().unwrap();
    let in_use = TemporaryFolder::new(parent.path(), "server").unwrap();
    fs::write(in_use.path().join("file"), "text").unwrap();
    fs::create_dir(parent.path().join(ABANDONED)).unwrap();
    fs::write(parent.path().join(ABANDONED).join("file"), "text").unwrap();
    remove_abandoned(parent.path(), "server").unwrap();
    assert!(in_use.path().join("file").exists());
    assert_eq!(names(parent.path()).len(), 1);
}

#[test]
fn what_has_another_name_or_is_no_folder_stays() {
    let parent = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    fs::write(elsewhere.path().join("file"), "text").unwrap();
    let others = ["server", "server-notes", &ABANDONED.replace("server", "x")];
    for name in others {
        fs::create_dir(parent.path().join(name)).unwrap();
    }
    symlink(elsewhere.path(), parent.path().join(ABANDONED)).unwrap();
    let file = ABANDONED.replace('0', "f");
    fs::write(parent.path().join(file), "text").unwrap();
    remove_abandoned(parent.path(), "server").unwrap();
    assert_eq!(names(parent.path()).len(), 5);
    assert!(elsewhere.path().join("file").exists());
}
