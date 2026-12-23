// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Files with a secret, for other crates that write some.
#![cfg(unix)]

use cave_auth::private_file::{close, create, make_folder, replace};
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use tempfile::TempDir;

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn open_to(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_file_and_its_folder_are_for_their_owner() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("a/b");
    make_folder(&folder).unwrap();
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&tmp.path().join("a")), 0o700);

    let file = folder.join("some.key");
    create(&file, "one").unwrap();
    assert_eq!(
        create(&file, "two").unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "one");
    assert_eq!(mode(&file), 0o600);

    // What takes the place of an open file is not open.
    open_to(&file, 0o644);
    replace(&file, "two").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "two");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(
        fs::read_dir(&folder).unwrap().count(),
        1,
        "no draft is left"
    );
}

#[test]
fn what_is_open_to_others_is_closed_and_stays_as_it_is_for_its_owner() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("some.key");
    fs::write(&file, "text").unwrap();
    for (before, was_open, after) in [
        (0o644, true, 0o600),
        (0o640, true, 0o600),
        (0o604, true, 0o600),
        (0o601, true, 0o600),
        (0o620, true, 0o600),
        (0o444, true, 0o400),
        (0o600, false, 0o600),
        (0o400, false, 0o400),
    ] {
        open_to(&file, before);
        assert_eq!(close(&file).unwrap(), was_open, "{before:o}");
        assert_eq!(mode(&file), after, "{before:o}");
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "text");

    let folder = tmp.path().join("folder");
    fs::create_dir(&folder).unwrap();
    open_to(&folder, 0o2775);
    assert!(close(&folder).unwrap());
    assert_eq!(mode(&folder) & 0o777, 0o700);
    assert!(!close(&folder).unwrap());

    // A link stands for what it leads to.
    let link = tmp.path().join("link.key");
    symlink(&file, &link).unwrap();
    open_to(&file, 0o644);
    assert!(close(&link).unwrap());
    assert_eq!(mode(&file), 0o600);
}

#[test]
fn what_is_not_there_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let missing = close(&tmp.path().join("some.key"));
    assert_eq!(missing.unwrap_err().kind(), ErrorKind::NotFound);
}

/// Nobody can change these permissions, whoever they are: the files are not on
/// a disk.
#[cfg(target_os = "linux")]
#[test]
fn what_cannot_be_closed_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let link = tmp.path().join("some.key");
    symlink("/proc/self/status", &link).unwrap();
    assert_eq!(mode(&link), 0o444);
    let refused = close(&link).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
}
