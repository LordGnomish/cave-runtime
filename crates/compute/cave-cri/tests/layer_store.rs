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
use std::cell::RefCell;
use std::collections::btree_map::{BTreeMap, Entry};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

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

/// How long something may take that waits for nobody.
const SOON: Duration = Duration::from_secs(30);
/// How long a test looks on while something waits.
const A_WHILE: Duration = Duration::from_millis(300);

/// An image whose layer comes through a pipe: it takes as long to unpack as
/// the test wants.
struct Slow {
    image: OciImage,
    pipe: PathBuf,
    blob: Vec<u8>,
}

impl Slow {
    fn new(dir: &Path, layer: Layer) -> Self {
        let mut image = image_of(dir, vec![layer], ImageConfig::default());
        let path = image.layers[0].local_path.as_mut().unwrap();
        let blob = std::fs::read(&path).unwrap();
        path.set_extension("pipe");
        let pipe = path.clone();
        nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
        Self { image, pipe, blob }
    }

    /// The other end of the pipe if somebody has begun to read the layer.
    fn begun(&self) -> Option<File> {
        let mut options = std::fs::OpenOptions::new();
        let options = options.write(true).custom_flags(nix::libc::O_NONBLOCK);
        options.open(&self.pipe).ok()
    }

    /// Give the layer to whoever has begun to read it.
    fn finish(&self, mut end: File) {
        end.write_all(&self.blob).unwrap();
    }
}

/// Ask until there is an answer.
fn wait_for<T>(ask: impl Fn() -> Option<T>) -> T {
    let begin = Instant::now();
    loop {
        if let Some(answer) = ask() {
            return answer;
        }
        assert!(begin.elapsed() < SOON, "it does not come");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn layers_of_other_images_are_unpacked_side_by_side() {
    if !needs::root("layers_of_other_images_are_unpacked_side_by_side") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = LayerStore::new(dir.path().join("state"));
    let slow = Slow::new(dir.path(), Layer::new().file("slow", b"1"));
    let other = image(dir.path(), 1, b"2");
    let (tell, told) = mpsc::channel();

    let while_slow = std::thread::scope(|scope| {
        scope.spawn(|| store.prepare(&slow.image).unwrap());
        let end = wait_for(|| slow.begun());
        scope.spawn(|| tell.send(store.prepare(&other).unwrap()).unwrap());
        let while_slow = told.recv_timeout(SOON);
        slow.finish(end);
        while_slow
    });

    let other = while_slow.expect("the other image does not wait");
    assert_eq!(std::fs::read(other[0].folder.join("a/f0")).unwrap(), b"2");
}

/// The second image waits for the layer of the first and then has it. Its
/// own blob is not looked at.
#[test]
fn a_layer_that_two_images_need_is_unpacked_once() {
    if !needs::root("a_layer_that_two_images_need_is_unpacked_once") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let store = LayerStore::new(state.clone());
    let first = Slow::new(dir.path(), Layer::new().file("file", b"1"));
    let mut second = first.image.clone();
    second.layers[0].local_path = Some(dir.path().join("nothing"));
    let (tell, told) = mpsc::channel();

    let (at_first, first) = std::thread::scope(|scope| {
        let done = scope.spawn(|| store.prepare(&first.image).unwrap());
        let end = wait_for(|| first.begun());
        scope.spawn(|| tell.send(store.prepare(&second)).unwrap());
        let at_first = told.recv_timeout(A_WHILE);
        first.finish(end);
        (at_first, done.join().unwrap())
    });

    assert!(at_first.is_err(), "it did not wait");
    assert_eq!(told.recv().unwrap().unwrap(), first);
    assert_eq!(names(&state).len(), 1);
}

/// If the first cannot unpack the layer, the one that waits for it tries it
/// with its own blob.
#[test]
fn whoever_waits_for_a_layer_that_fails_unpacks_it() {
    if !needs::root("whoever_waits_for_a_layer_that_fails_unpacks_it") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = LayerStore::new(dir.path().join("state"));
    let layer = || Layer::new().file("file", b"1");
    let mut first = Slow::new(dir.path(), layer());
    first.blob = b"no layer".to_vec();
    let second = image_of(dir.path(), vec![layer()], ImageConfig::default());

    let (first, second) = std::thread::scope(|scope| {
        let done = scope.spawn(|| store.prepare(&first.image));
        let end = wait_for(|| first.begun());
        let second = scope.spawn(|| store.prepare(&second));
        std::thread::sleep(A_WHILE);
        first.finish(end);
        (done.join().unwrap(), second.join().unwrap())
    });

    assert!(first.is_err());
    let folder = &second.unwrap()[0].folder;
    assert_eq!(std::fs::read(folder.join("file")).unwrap(), b"1");
}

/// A layer takes memory while it is decompressed. So there are three at
/// once, however many images there are. One that is there already waits for
/// none of them.
#[test]
fn three_layers_are_unpacked_at_once() {
    if !needs::root("three_layers_are_unpacked_at_once") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = LayerStore::new(dir.path().join("state"));
    let there = image(dir.path(), 1, b"there");
    store.prepare(&there).unwrap();
    let slow: Vec<Slow> = (0..5)
        .map(|i| Slow::new(dir.path(), Layer::new().file(&format!("f{i}"), b"x")))
        .collect();
    let (tell, told) = mpsc::channel();
    // The pipes that somebody reads, by the number of the image.
    let ends = RefCell::new(BTreeMap::new());
    let begun = |wanted: usize| {
        let mut ends = ends.borrow_mut();
        for (i, slow) in slow.iter().enumerate() {
            if let Entry::Vacant(place) = ends.entry(i) {
                slow.begun().map(|end| place.insert(Some(end)));
            }
        }
        (ends.len() >= wanted).then_some(ends.len())
    };
    let finish_one = || {
        let mut ends = ends.borrow_mut();
        let open = ends.iter_mut().find(|(_, end)| end.is_some());
        let (i, end) = open.expect("somebody reads one");
        slow[*i].finish(end.take().unwrap());
    };

    let (at_once, is_there) = std::thread::scope(|scope| {
        for slow in &slow {
            scope.spawn(|| store.prepare(&slow.image).unwrap());
        }
        wait_for(|| begun(1));
        std::thread::sleep(A_WHILE);
        let at_once = begun(1);
        scope.spawn(|| tell.send(store.prepare(&there).is_ok()).unwrap());
        let is_there = told.recv_timeout(SOON);
        // For each that is done another one begins.
        for all in 1..=slow.len() {
            wait_for(|| begun(all));
            finish_one();
        }
        (at_once, is_there)
    });

    assert_eq!(at_once, Some(3));
    assert_eq!(is_there, Ok(true));
}
