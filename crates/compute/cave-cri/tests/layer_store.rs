// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! When a layer counts as unpacked, and who waits for it.
//!
//! The tests unpack layers, so they need root; without it each says that it
//! is left out.

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "common/layer.rs"]
mod layer;
#[path = "common/needs.rs"]
mod needs;

use cave_cri::layers::LayerStore;
use cave_cri::models::{ImageConfig, OciImage};
use layer::{image_of, Layer};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The folders of unpacked layers in the state `state`, by their whole names.
fn names(state: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(state.join("layers/sha256"));
    entries
        .map(|entries| entries.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

/// A file with an ext4 in it that is mounted like a disk.
struct Disk {
    file: PathBuf,
    top: PathBuf,
}

impl Disk {
    /// The disk in `file`, mounted in the new folder `top`. Without the
    /// programs or devices for it the test `test` is left out.
    fn mounted(test: &str, file: PathBuf, top: PathBuf) -> Option<Self> {
        std::fs::create_dir(&top).unwrap();
        let done = Command::new("mount")
            .args(["-t", "ext4", "-o", "loop"])
            .args([&file, &top])
            .output();
        match done {
            Ok(done) if done.status.success() => return Some(Self { file, top }),
            Ok(done) => needs::left_out(test, String::from_utf8_lossy(&done.stderr).trim()),
            Err(e) => needs::left_out(test, &format!("mount: {e}")),
        }
        None
    }

    /// A new disk of 64 MiB in the file `disk` of `dir`.
    fn new(test: &str, dir: &Path) -> Option<Self> {
        let file = dir.join("disk");
        File::create(&file).unwrap().set_len(64 << 20).unwrap();
        // Everything of the file system itself is written at once, so that
        // what is missing later is a file of ours.
        let made = Command::new("mkfs.ext4")
            .args(["-q", "-N", "1024", "-J", "size=4"])
            .args(["-E", "lazy_itable_init=0,lazy_journal_init=0"])
            .arg(&file)
            .output();
        match made {
            Ok(made) if made.status.success() => {}
            Ok(made) => panic!("{}", String::from_utf8_lossy(&made.stderr)),
            Err(e) => {
                needs::left_out(test, &format!("mkfs.ext4: {e}"));
                return None;
            }
        }
        Self::mounted(test, file, dir.join("top"))
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let done = Command::new("umount").arg(&self.top).status();
        assert!(done.unwrap().success() || std::thread::panicking());
    }
}

/// An image with one layer that has files with content.
fn image(dir: &Path, files: usize, content: &[u8]) -> OciImage {
    let layer = (0..files).fold(Layer::new().dir("a", 0o755), |layer, i| {
        layer.file(&format!("a/f{i}"), content)
    });
    image_of(dir, vec![layer], ImageConfig::default())
}

/// The power goes right after a layer was unpacked. What is on the disk then
/// is in its file: a copy of it is what the next start finds.
#[test]
fn an_unpacked_layer_is_on_the_disk() {
    let test = "an_unpacked_layer_is_on_the_disk";
    if !needs::root(test) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(disk) = Disk::new(test, dir.path()) else {
        return;
    };
    let image = image(dir.path(), 100, b"content");
    let store = LayerStore::new(disk.top.join("state"));

    store.prepare(&image).unwrap();

    let copy = dir.path().join("copy");
    std::fs::copy(&disk.file, &copy).unwrap();
    let Some(after) = Disk::mounted(test, copy, dir.path().join("after")) else {
        return;
    };
    let layers = names(&after.top.join("state"));
    assert_eq!(layers.len(), 1, "the layer has its name");
    for i in 0..100 {
        let file = layers[0].join(format!("fs/a/f{i}"));
        assert_eq!(std::fs::read(&file).unwrap(), b"content", "{i}");
    }
}

/// A file can be written and closed and is lost all the same: the disk does
/// not take it, and only whoever asks for the files to be on the disk hears
/// of that. A layer that has its name counts as whole, so it must not have
/// one before.
#[test]
fn a_layer_that_the_disk_does_not_take_has_no_name() {
    let test = "a_layer_that_the_disk_does_not_take_has_no_name";
    if !needs::root(test) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // The file of the disk is where there is less room than the disk has.
    use nix::mount::{mount, umount2, MntFlags, MsFlags};
    let room = dir.path().join("room");
    std::fs::create_dir(&room).unwrap();
    let (kind, flags) = (Some("tmpfs"), MsFlags::empty());
    mount(kind, &room, kind, flags, Some("size=16m")).unwrap();
    if let Some(disk) = Disk::new(test, &room) {
        let state = disk.top.join("state");
        let image = image(dir.path(), 32, &vec![b'x'; 1 << 20]);
        let store = LayerStore::new(state.clone());

        let why = store.prepare(&image).unwrap_err().to_string();

        assert!(why.contains("cannot be written to the disk"), "{why}");
        assert_eq!(names(&state), [""; 0].map(PathBuf::from));
    }
    umount2(&room, MntFlags::MNT_DETACH).unwrap();
}
