// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The file with the signing key: how it comes into being, and which one is
//! not taken.
#![cfg(unix)]

use cave_auth::signing_key::{SigningKey, in_folder};
use std::fs;
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use tempfile::TempDir;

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
fn with_key() -> (TempDir, PathBuf, SigningKey) {
    let folder = TempDir::new().unwrap();
    let (key, _) = in_folder(folder.path()).unwrap();
    let file = folder.path().join("jwt.key");
    (folder, file, key)
}

/// Why the key in `folder` is not taken. The reason names the file, says what
/// always helps and shows nothing of what is in the file, which stays as it is.
fn refusal(folder: &Path) -> String {
    let file = folder.join("jwt.key");
    let before = fs::read(&file).ok();
    let reason = in_folder(folder).unwrap_err().to_string();
    assert!(reason.contains(file.to_str().unwrap()), "{reason}");
    assert!(reason.contains("CAVE_JWT_SECRET"), "{reason}");
    assert_eq!(fs::read(&file).ok(), before, "{reason}");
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
fn the_first_call_makes_the_key_and_the_next_one_finds_it() {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("not/there/yet");
    let (key, new) = in_folder(&folder).unwrap();
    assert!(new);
    // 32 bytes, two digits each.
    assert_eq!(key.as_str().len(), 64);
    assert!(key.as_str().bytes().all(|digit| digit.is_ascii_hexdigit()));
    let file = folder.join("jwt.key");
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text, format!("{}\n", key.as_str()));
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(names(&folder), ["jwt.key"]);

    let (again, new) = in_folder(&folder).unwrap();
    assert!(!new);
    assert_eq!(again.as_str(), key.as_str());
}

#[test]
fn no_two_folders_have_the_same_key() {
    let (_one, _, first) = with_key();
    let (_two, _, second) = with_key();
    assert_ne!(first.as_str(), second.as_str());
}

/// A folder that is there may be the home of more than the key.
#[test]
fn a_folder_that_is_there_keeps_its_permissions() {
    let folder = TempDir::new().unwrap();
    set_mode(folder.path(), 0o755);
    in_folder(folder.path()).unwrap();
    assert_eq!(mode(folder.path()), 0o755);
}

#[test]
fn calls_at_the_same_moment_end_with_one_key() {
    const CALLS: usize = 8;
    for _ in 0..50 {
        let home = TempDir::new().unwrap();
        let folder = home.path().join("data");
        let together = Barrier::new(CALLS);
        let results: Vec<_> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..CALLS)
                .map(|_| {
                    scope.spawn(|| {
                        together.wait();
                        in_folder(&folder).unwrap()
                    })
                })
                .collect();
            calls.into_iter().map(|call| call.join().unwrap()).collect()
        });
        let text = fs::read_to_string(folder.join("jwt.key")).unwrap();
        for (key, _) in &results {
            assert_eq!(key.as_str(), text.trim_end());
        }
        assert_eq!(results.iter().filter(|(_, new)| *new).count(), 1);
        assert_eq!(names(&folder), ["jwt.key"]);
    }
}

#[test]
fn a_key_that_others_can_get_at_is_refused() {
    let (folder, file, _) = with_key();
    for open in [0o640, 0o604, 0o620, 0o602, 0o644, 0o666, 0o610] {
        set_mode(&file, open);
        let reason = refusal(folder.path());
        assert!(reason.contains(&format!("{open:04o}")), "{reason}");
    }
    // Its owner may also have taken the right to write away.
    set_mode(&file, 0o400);
    assert!(in_folder(folder.path()).is_ok());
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
    let (folder, file, _) = with_key();
    if chown(&file, Some(12345), None).is_err() {
        return left_out("a_key_of_another_user_is_refused", "it needs root");
    }
    let reason = refusal(folder.path());
    assert!(reason.contains("12345"), "{reason}");
}

/// Whoever has the folder decides what is in it, whatever the permissions of a
/// file say. Only root can give one away here.
#[test]
fn a_folder_of_another_user_is_refused() {
    let (with_key, file, _) = with_key();
    let empty = TempDir::new().unwrap();
    for folder in [with_key.path(), empty.path()] {
        if chown(folder, Some(12345), None).is_err() {
            return left_out("a_folder_of_another_user_is_refused", "it needs root");
        }
        let before = names(folder);
        let reason = in_folder(folder).unwrap_err().to_string();
        let name = folder.to_str().unwrap();
        for part in [name, "12345", "--data-dir", "CAVE_JWT_SECRET"] {
            assert!(reason.contains(part), "{reason}");
        }
        assert_eq!(names(folder), before);
    }
    chown(with_key.path(), Some(0), None).unwrap();
    assert!(file.exists() && in_folder(with_key.path()).is_ok());
}

/// Some file systems give a new file to another user than the one who makes it,
/// as NFS does with the files of root. The next start would refuse such a key,
/// so this one does, and there is no key in the file at any time.
///
/// Here the kernel does the same for one thread, if root asks for it.
#[cfg(target_os = "linux")]
#[test]
fn a_key_that_would_belong_to_another_user_is_not_made() {
    use nix::unistd::{Uid, setfsuid};
    // That user has to get there.
    let folder = TempDir::new_in("/tmp").unwrap();
    set_mode(folder.path(), 0o777);
    let before = setfsuid(Uid::from_raw(12345));
    let made = in_folder(folder.path());
    let changed = setfsuid(before) == Uid::from_raw(12345);
    if changed {
        let reason = made.unwrap_err().to_string();
        let file = folder.path().join("jwt.key");
        for part in [
            file.to_str().unwrap(),
            "12345",
            "--data-dir",
            "CAVE_JWT_SECRET",
        ] {
            assert!(reason.contains(part), "{reason}");
        }
        assert!(names(folder.path()).is_empty());
    }
}

#[test]
fn where_no_key_can_be_made_there_is_a_way_out() {
    let home = TempDir::new().unwrap();
    let no_folder = home.path().join("a file");
    fs::write(&no_folder, "").unwrap();
    for folder in [no_folder.join("data"), no_folder] {
        let reason = in_folder(&folder).unwrap_err().to_string();
        let name = folder.to_str().unwrap();
        for part in [name, "--data-dir", "CAVE_JWT_SECRET"] {
            assert!(reason.contains(part), "{reason}");
        }
    }
}

#[test]
fn a_damaged_key_is_refused() {
    let (folder, file, key) = with_key();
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
        let reason = refusal(folder.path());
        assert!(reason.contains("damaged"), "{text:?}: {reason}");
    }
    fs::write(&file, [0xff; 64]).unwrap();
    assert!(refusal(folder.path()).contains("damaged"));

    // An editor may have taken the last line end away.
    fs::write(&file, digits).unwrap();
    assert_eq!(in_folder(folder.path()).unwrap().0.as_str(), digits);
}

#[test]
fn what_is_no_file_is_refused() {
    let folder = TempDir::new().unwrap();
    fs::create_dir(folder.path().join("jwt.key")).unwrap();
    refusal(folder.path());

    // A name that leads nowhere is not an invitation to make a key.
    let folder = TempDir::new().unwrap();
    symlink("nowhere", folder.path().join("jwt.key")).unwrap();
    refusal(folder.path());
    assert_eq!(names(folder.path()), ["jwt.key"]);
}

/// Whatever is signed with it is worth nothing with the first one, and the
/// other way round.
#[test]
fn developer_mode_has_a_key_of_its_own() {
    let (_one, _, first) = with_key();
    let (_two, _, second) = with_key();
    let key = first.for_dev_mode();
    assert_ne!(key.as_str(), first.as_str());
    assert_eq!(key.as_str(), first.for_dev_mode().as_str());
    assert_ne!(key.as_str(), second.for_dev_mode().as_str());
    assert_eq!(key.as_str().len(), 64);
}

/// What holds a key can end up in a log, in full or in a panic.
#[test]
fn a_key_does_not_show_itself() {
    let (_folder, _, key) = with_key();
    assert!(!format!("{key:?}").contains(&key.as_str()[..8]), "{key:?}");
}

/// The files with source code below `folder`.
fn sources(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let paths = entries.map(|entry| entry.unwrap().path());
    paths
        .flat_map(|path| match path.is_dir() {
            true => sources(&path),
            false => vec![path],
        })
        .filter(|path| path.extension().is_some_and(|kind| kind == "rs"))
        .collect()
}

/// A place that did would go on with another key than the rest of the server,
/// and not every place shows it: the portal has a second look at a token that
/// has been checked already.
#[test]
fn nothing_else_reads_the_variable() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let readers: Vec<_> = fs::read_dir(&crates)
        .unwrap()
        .flat_map(|area| fs::read_dir(area.unwrap().path()).unwrap())
        .flat_map(|one| sources(&one.unwrap().path().join("src")))
        .filter(|file| {
            let text = fs::read_to_string(file).unwrap();
            ["var", "var_os"]
                .iter()
                .any(|read| text.contains(&format!(r#"env::{read}("CAVE_JWT_SECRET")"#)))
        })
        .collect();
    assert_eq!(readers.len(), 1, "{readers:?}");
    assert!(readers[0].ends_with("cave-auth/src/signing_key.rs"));
}
