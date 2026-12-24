// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Where a key comes from: a value of the environment, or a file that the
//! first start makes. Which values and which files are not taken.
#![cfg(unix)]

use cave_core::secret_key::{self, Origin, SecretKey};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use tempfile::TempDir;

const VARIABLE: &str = "CAVE_TEST_OF_A_KEY";
const NAME: &str = "some.key";

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// A folder with a key, and the file it is in.
fn with_key() -> (TempDir, PathBuf, SecretKey) {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join(NAME);
    let (key, _) = secret_key::in_file(&file).unwrap();
    (folder, file, key)
}

/// Why the key in `file` is not taken. The reason names the file and shows
/// nothing of what is in it, and the file stays as it is.
fn refusal(file: &Path) -> String {
    let before = fs::read(file).ok();
    let reason = secret_key::in_file(file).unwrap_err().to_string();
    assert!(reason.contains(file.to_str().unwrap()), "{reason}");
    assert_eq!(fs::read(file).ok(), before, "{reason}");
    if let Some(text) = before.and_then(|text| String::from_utf8(text).ok()) {
        let start = text.trim().get(..8);
        assert!(
            start.is_none_or(|start| !reason.contains(start)),
            "{reason}"
        );
    }
    reason
}

#[test]
fn a_value_of_32_bytes_is_the_key() {
    let value = "k".repeat(32);
    let key = secret_key::from_value(VARIABLE, Some(OsString::from(&value))).unwrap();
    assert_eq!(key.unwrap().as_bytes(), value.as_bytes());
}

#[test]
fn no_value_is_no_key() {
    assert!(
        secret_key::from_value(VARIABLE, None).unwrap().is_none(),
        "a variable that is not set is not a mistake"
    );
}

/// The message names the variable, says how long the value is and how long it
/// has to be, and does not show it.
#[test]
fn a_short_value_is_refused() {
    for bytes in [0, 1, 6, 31] {
        let value = "z".repeat(bytes);
        let reason = secret_key::from_value(VARIABLE, Some(OsString::from(&value)))
            .unwrap_err()
            .to_string();
        assert!(reason.contains(VARIABLE), "{reason}");
        assert!(reason.contains(&format!("{bytes} bytes")), "{reason}");
        assert!(reason.contains("32"), "{reason}");
        assert!(!reason.contains('z'), "{reason}");
    }
}

/// A line end comes with a value that is read from a file, and whoever has the
/// same key without it would sign with another one.
#[test]
fn a_value_with_blanks_around_it_is_refused() {
    let key = "k".repeat(32);
    for value in [
        " ".repeat(32),
        format!("{key}\n"),
        format!("{key}\r\n"),
        format!(" {key}"),
        format!("\t{key}"),
    ] {
        let reason = secret_key::from_value(VARIABLE, Some(OsString::from(&value)))
            .unwrap_err()
            .to_string();
        assert!(reason.contains(VARIABLE), "{reason}");
        assert!(reason.contains("blank"), "{reason}");
    }
    let inside = format!("{key} {key}");
    let taken = secret_key::from_value(VARIABLE, Some(OsString::from(&inside))).unwrap();
    assert_eq!(taken.unwrap().as_str(), inside);
}

#[test]
fn a_value_that_is_not_text_is_refused() {
    let value = OsString::from_vec(vec![0xff; 40]);
    let reason = secret_key::from_value(VARIABLE, Some(value))
        .unwrap_err()
        .to_string();
    assert!(reason.contains(VARIABLE), "{reason}");
}

/// The variable of this test is set nowhere, so the file decides.
#[test]
fn without_the_variable_the_file_has_the_key() {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join(NAME);
    let (first, origin) = secret_key::load(VARIABLE, &file).unwrap();
    assert!(matches!(&origin, Origin::NewFile(new) if *new == file));
    assert!(origin.to_string().contains(file.to_str().unwrap()));
    let (second, origin) = secret_key::load(VARIABLE, &file).unwrap();
    assert!(matches!(&origin, Origin::File(old) if *old == file));
    assert_eq!(first.as_bytes(), second.as_bytes());
}

#[test]
fn the_first_call_makes_the_key_and_the_next_one_finds_it() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("not/there/yet");
    let file = folder.join(NAME);
    let (key, new) = secret_key::in_file(&file).unwrap();
    assert!(new);
    // 32 bytes, two digits each.
    assert_eq!(key.as_str().len(), 64);
    assert!(key.as_str().bytes().all(|digit| digit.is_ascii_hexdigit()));
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text, format!("{}\n", key.as_str()));
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(names(&folder), [NAME]);

    let (again, new) = secret_key::in_file(&file).unwrap();
    assert!(!new);
    assert_eq!(again.as_str(), key.as_str());
}

#[test]
fn no_two_keys_are_the_same() {
    let (_one, _, first) = with_key();
    let (_two, _, second) = with_key();
    assert_ne!(first.as_str(), second.as_str());
    let (third, fourth) = (SecretKey::random().unwrap(), SecretKey::random().unwrap());
    assert_eq!(third.as_str().len(), 64);
    assert_ne!(third.as_str(), fourth.as_str());
}

/// A folder that is there may be the home of more than the key.
#[test]
fn a_folder_that_is_there_keeps_its_permissions() {
    let folder = TempDir::new().unwrap();
    set_mode(folder.path(), 0o755);
    secret_key::in_file(&folder.path().join(NAME)).unwrap();
    assert_eq!(mode(folder.path()), 0o755);
}

#[test]
fn calls_at_the_same_moment_end_with_one_key() {
    const CALLS: usize = 8;
    for _ in 0..50 {
        let home = TempDir::new().unwrap();
        let folder = home.path().join("data");
        let file = folder.join(NAME);
        let together = Barrier::new(CALLS);
        let results: Vec<_> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..CALLS)
                .map(|_| {
                    scope.spawn(|| {
                        together.wait();
                        secret_key::in_file(&file).unwrap()
                    })
                })
                .collect();
            calls.into_iter().map(|call| call.join().unwrap()).collect()
        });
        let text = fs::read_to_string(&file).unwrap();
        for (key, _) in &results {
            assert_eq!(key.as_str(), text.trim_end());
        }
        assert_eq!(results.iter().filter(|(_, new)| *new).count(), 1);
        assert_eq!(names(&folder), [NAME]);
    }
}

#[test]
fn a_key_that_others_can_get_at_is_refused() {
    let (_folder, file, _) = with_key();
    for open in [0o640, 0o604, 0o620, 0o602, 0o644, 0o666, 0o610] {
        set_mode(&file, open);
        let reason = refusal(&file);
        assert!(reason.contains(&format!("{open:04o}")), "{reason}");
    }
    // Its owner may also have taken the right to write away.
    set_mode(&file, 0o400);
    assert!(secret_key::in_file(&file).is_ok());
}

/// Says that a test is left out here. To standard error itself: the harness
/// keeps to itself what a test that passes prints.
fn left_out(test: &str, why: &str) {
    let line = format!("LEFT OUT {test}: {why}\n");
    std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
}

/// Only root can give a file away, and only root can then read it: for
/// everybody else the permissions of the file already say no.
#[test]
fn a_key_of_another_user_is_refused() {
    let (_folder, file, _) = with_key();
    if chown(&file, Some(12345), None).is_err() {
        return left_out("a_key_of_another_user_is_refused", "it needs root");
    }
    let reason = refusal(&file);
    assert!(reason.contains("12345"), "{reason}");
}

/// Whoever has the folder decides what is in it, whatever the permissions of a
/// file say. Only root can give one away here.
#[test]
fn a_key_in_a_folder_of_another_user_is_refused() {
    let (with_key, _, _) = with_key();
    let empty = TempDir::new().unwrap();
    for folder in [with_key.path(), empty.path()] {
        if chown(folder, Some(12345), None).is_err() {
            let test = "a_key_in_a_folder_of_another_user_is_refused";
            return left_out(test, "it needs root");
        }
        let before = names(folder);
        let reason = secret_key::in_file(&folder.join(NAME))
            .unwrap_err()
            .to_string();
        assert!(reason.contains(folder.to_str().unwrap()), "{reason}");
        assert!(reason.contains("12345"), "{reason}");
        assert_eq!(names(folder), before);
    }
}

#[test]
fn a_damaged_key_is_refused() {
    let (_folder, file, key) = with_key();
    let digits = key.as_str();
    let damaged = [
        String::new(),
        "\n".into(),
        digits[..63].into(),
        format!("{}\n", &digits[..32]),
        format!("{digits}0\n"),
        format!("{digits}\n\n"),
        format!("{digits}\r\n"),
        format!(" {digits}\n"),
        format!("{}g\n", &digits[..63]),
        format!("{digits}\n{digits}\n"),
    ];
    for text in damaged {
        fs::write(&file, &text).unwrap();
        let reason = refusal(&file);
        assert!(reason.contains("damaged"), "{text:?}: {reason}");
    }
    fs::write(&file, [0xff; 64]).unwrap();
    assert!(refusal(&file).contains("damaged"));

    // An editor may have taken the last line end away.
    fs::write(&file, digits).unwrap();
    assert_eq!(secret_key::in_file(&file).unwrap().0.as_str(), digits);
}

#[test]
fn what_is_no_file_is_refused() {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join(NAME);
    fs::create_dir(&file).unwrap();
    refusal(&file);

    // A name that leads nowhere is not an invitation to make a key.
    let folder = TempDir::new().unwrap();
    let file = folder.path().join(NAME);
    symlink("nowhere", &file).unwrap();
    refusal(&file);
    assert_eq!(names(folder.path()), [NAME]);
}

/// What holds a key can end up in a log, in full or in a panic.
#[test]
fn a_key_does_not_show_itself() {
    let (_folder, _, key) = with_key();
    assert!(!format!("{key:?}").contains(&key.as_str()[..8]), "{key:?}");
}
