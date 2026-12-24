// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a layer may take while it is unpacked: memory, time and room.
//!
//! The server unpacks layers itself, so whatever one of them takes is
//! missing for everything else that runs there. Unpacking needs root;
//! without it each test says that it is left out.

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "common/layer.rs"]
mod layer;
#[path = "common/needs.rs"]
mod needs;

use cave_cri::diff::apply_layer;
use cave_cri::layers::LayerStore;
use cave_cri::models::ImageConfig;
use layer::{gzip, image_from, image_of, Layer};
use nix::mount::{mount, umount2, MntFlags, MsFlags};
use nix::sys::resource::{getrusage, UsageWho};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::Duration;
use tar::EntryType;

/// What a long name, a long link name, PAX records and the map of a sparse
/// file may have each. It is the number of Go's archive/tar, with which
/// containerd reads layers (`maxSpecialFileSize` in
/// src/archive/tar/format.go, go1.27.5).
const HEADER_BYTES: usize = 1024 * 1024;

/// A store for layers in a folder of its own.
struct Scene {
    dir: tempfile::TempDir,
    store: LayerStore,
    is_disk: bool,
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = LayerStore::new(dir.path().join("state"));
        Self {
            dir,
            store,
            is_disk: false,
        }
    }

    /// Everything is on a small disk (`options` are those of tmpfs).
    fn on_a_disk(options: &str) -> Self {
        let mut scene = Self::new();
        let (kind, flags) = (Some("tmpfs"), MsFlags::empty());
        mount(kind, scene.dir.path(), kind, flags, Some(options)).unwrap();
        scene.is_disk = true;
        scene
    }

    /// Unpack an image with these layers, base first. The result is the
    /// folder of the last one, or why there is none.
    fn unpack(&self, layers: Vec<Layer>) -> Result<PathBuf, String> {
        let image = image_of(self.dir.path(), layers, ImageConfig::default());
        match self.store.prepare(&image) {
            Ok(layers) => Ok(layers.last().unwrap().folder.clone()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The names of what is in the folder of the layers.
    fn left(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.dir.path().join("state/layers")) else {
            return vec![];
        };
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if self.is_disk {
            umount2(self.dir.path(), MntFlags::MNT_DETACH).unwrap();
        }
    }
}

/// One PAX record with `size` bytes, which nobody makes use of.
fn record(size: usize) -> Vec<u8> {
    let mut text = format!("{size} comment=").into_bytes();
    text.resize(size - 1, b'x');
    text.push(b'\n');
    text
}

#[test]
fn a_header_may_have_a_mebibyte() {
    if !needs::root("a_header_may_have_a_mebibyte") {
        return;
    }
    let full = record(HEADER_BYTES);
    let name = "n".repeat(150);
    let layer = Layer::new()
        .named("global", EntryType::XGlobalHeader, 0o644, &full, "")
        .named("records", EntryType::XHeader, 0o644, &full, "")
        .file("one", b"1")
        // The limit is for each of them, however many there are.
        .named("records", EntryType::XHeader, 0o644, &full, "")
        .file(&name, b"2");

    let scene = Scene::new();

    let folder = scene.unpack(vec![layer]).unwrap();

    assert_eq!(std::fs::read(folder.join("one")).unwrap(), b"1");
    assert_eq!(std::fs::read(folder.join(name)).unwrap(), b"2");
}

/// The error says what is too large. Nothing of the layer is left.
#[test]
fn a_header_with_more_than_a_mebibyte_is_refused() {
    if !needs::root("a_header_with_more_than_a_mebibyte_is_refused") {
        return;
    }
    let more = HEADER_BYTES + 1;
    for (kind, body, what) in [
        (EntryType::GNULongName, vec![b'n'; more], "the long name"),
        (
            EntryType::GNULongLink,
            vec![b'n'; more],
            "the long link name",
        ),
        (EntryType::XHeader, record(more), "the PAX records"),
        (EntryType::XGlobalHeader, record(more), "the PAX records"),
    ] {
        let scene = Scene::new();
        let layer = Layer::new()
            .file("before", b"1")
            .named("header", kind, 0o644, &body, "")
            .file("after", b"2");
        let why = scene.unpack(vec![layer]).unwrap_err();
        assert!(why.contains(what), "{kind:?}: {why:.500}");
        assert!(why.contains("more than 1048576 bytes"), "{why:.500}");
        assert_eq!(scene.left(), [""; 0], "{kind:?}");
    }
}

/// `diff::apply_layer` reads archives with the same limit.
#[test]
fn a_layer_that_is_applied_has_the_limit_too() {
    let apply = |records: Vec<u8>| {
        let layer = Layer::new()
            .named("records", EntryType::XHeader, 0o644, &records, "")
            .file("file", b"x");
        let dir = tempfile::tempdir().unwrap();
        apply_layer(&gzip(&layer.tar()), dir.path())
    };
    assert_eq!(apply(record(HEADER_BYTES)).unwrap().files_written, 1);
    let why = apply(record(HEADER_BYTES + 1)).unwrap_err().to_string();
    assert!(why.contains("the PAX records"), "{why}");
}

/// `layer` with a sparse file of `size` bytes. `regions` say where it has
/// content, and which. As GNU tar does it, four of them are in the header
/// and the others in blocks after it, 21 in each.
fn with_sparse_file(layer: Layer, name: &str, size: u64, regions: &[(u64, &[u8])]) -> Layer {
    fn fill(slots: &mut [tar::GnuSparseHeader], regions: &[(u64, &[u8])]) {
        for (slot, (offset, content)) in slots.iter_mut().zip(regions) {
            slot.set_offset(*offset);
            slot.set_length(content.len() as u64);
        }
    }
    let content: Vec<u8> = regions.iter().flat_map(|(_, c)| c.to_vec()).collect();
    let (first, rest) = regions.split_at(regions.len().min(4));
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(EntryType::GNUSparse);
    header.set_path(name).unwrap();
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(1_700_000_000);
    header.set_size(content.len() as u64);
    let gnu = header.as_gnu_mut().unwrap();
    fill(&mut gnu.sparse, first);
    gnu.set_real_size(size);
    gnu.set_is_extended(!rest.is_empty());
    header.set_cksum();
    let blocks = rest.chunks(21);
    let last = blocks.len().saturating_sub(1);
    let mut after = Vec::new();
    for (i, regions) in blocks.enumerate() {
        let mut block = tar::GnuExtSparseHeader::new();
        fill(&mut block.sparse, regions);
        block.set_is_extended(i < last);
        after.extend_from_slice(block.as_bytes());
    }
    after.extend(content);
    layer.header(&header, &after)
}

#[test]
fn a_sparse_file_can_have_thousands_of_regions() {
    if !needs::root("a_sparse_file_can_have_thousands_of_regions") {
        return;
    }
    let content: Vec<[u8; 512]> = (0..3000).map(|i| [i as u8 | 1; 512]).collect();
    let regions: Vec<(u64, &[u8])> = (0u64..)
        .zip(&content)
        .map(|(i, content)| (i * 16_384, &content[..]))
        .collect();
    let size = 2999 * 16_384 + 512;
    let scene = Scene::new();

    let layer = with_sparse_file(Layer::new(), "sparse", size, &regions).file("next", b"x");
    let folder = scene.unpack(vec![layer]).unwrap();

    let read = std::fs::read(folder.join("sparse")).unwrap();
    assert_eq!(read.len() as u64, size);
    for (i, piece) in read.chunks(16_384).enumerate() {
        assert_eq!(piece[..512], content[i], "{i}");
        assert!(piece[512..].iter().all(|byte| *byte == 0), "{i}");
    }
    let taken = std::fs::metadata(folder.join("sparse")).unwrap().blocks() * 512;
    assert!(taken < size / 2, "it takes {taken} bytes on the disk");
    assert_eq!(std::fs::read(folder.join("next")).unwrap(), b"x");
}

/// `tar` keeps the regions of a sparse file in memory, and they go on over
/// any number of blocks. These blocks have the limit of a header.
#[test]
fn the_map_of_a_sparse_file_may_have_a_mebibyte() {
    if !needs::root("the_map_of_a_sparse_file_may_have_a_mebibyte") {
        return;
    }
    let most = 4 + 21 * HEADER_BYTES as u64 / 512;
    let regions: Vec<(u64, &[u8])> = (1..=most + 1).map(|i| (i, &b""[..])).collect();
    let scene = Scene::new();

    let layer = with_sparse_file(Layer::new(), "f", most, &regions[..most as usize]);
    let folder = scene.unpack(vec![layer]).unwrap();
    let size = std::fs::metadata(folder.join("f")).unwrap().len();
    assert_eq!(size, most);

    let layer = with_sparse_file(Layer::new(), "f", most + 1, &regions);
    let why = scene.unpack(vec![layer]).unwrap_err();
    assert!(why.contains("the map of a sparse file"), "{why:.500}");
    assert!(why.contains("more than 1048576 bytes"), "{why:.500}");
}

/// `content` in one frame of zstd that is not compressed. How much of it a
/// decoder has to keep in memory is what `window` says (RFC 8878, section
/// 3.1.1.1.2): 1 KiB doubled as often as the upper five bits say, and as
/// many eighths of that more as the lower three do.
fn zstd_frame(content: &[u8], window: u8) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, window];
    let blocks = content.chunks(64 * 1024);
    let last = blocks.len() - 1;
    for (i, block) in blocks.enumerate() {
        let header = (block.len() as u32) << 3 | u32::from(i == last);
        frame.extend_from_slice(&header.to_le_bytes()[..3]);
        frame.extend_from_slice(block);
    }
    frame
}

/// A frame can ask for more than 2 GiB. `zstd` allows 128 MiB if nobody says
/// anything else (`ZSTD_WINDOWLOG_LIMIT_DEFAULT` is 27 in zstd.h, 1.5.7).
#[test]
fn a_frame_of_zstd_may_ask_for_128_mebibytes() {
    if !needs::root("a_frame_of_zstd_may_ask_for_128_mebibytes") {
        return;
    }
    let tar = Layer::new().file("file", &vec![b'x'; 300_000]).tar();
    for (window, size, is_read) in [
        (0x88, "128 MiB", true),
        (0x89, "144 MiB", false),
        (0xa8, "2 GiB", false),
    ] {
        let scene = Scene::new();
        let layers = [(tar.clone(), zstd_frame(&tar, window))];
        let image = image_from(scene.dir.path(), &layers, ImageConfig::default());
        match scene.store.prepare(&image) {
            Ok(_) => assert!(is_read, "{size}"),
            Err(why) => {
                assert!(!is_read, "{size}: {why}");
                assert!(why.to_string().contains("too much memory"), "{why}");
            }
        }
    }
}

/// The time that processors have worked for this thread. Unlike the time on
/// the wall it says little about what else the computer does.
fn worked() -> Duration {
    let usage = getrusage(UsageWho::RUSAGE_THREAD).unwrap();
    [usage.user_time(), usage.system_time()]
        .map(|time| Duration::from_micros((time.tv_sec() * 1_000_000 + time.tv_usec()) as u64))
        .iter()
        .sum()
}

/// What it costs to unpack `layer` on top of the layers `below`, base first,
/// and how it ended. The disk is in memory, so nobody waits for another one.
fn cost(below: Vec<Layer>, layer: Layer) -> (Duration, Result<PathBuf, String>) {
    let scene = Scene::on_a_disk("size=1g");
    let mut image = image_of(scene.dir.path(), below, ImageConfig::default());
    scene.store.prepare(&image).unwrap();
    let last = image_of(scene.dir.path(), vec![layer], ImageConfig::default());
    image.layers.extend(last.layers);
    image.config.diff_ids.extend(last.config.diff_ids);
    let before = worked();
    let done = scene.store.prepare(&image);
    let took = worked() - before;
    let done = done.map(|layers| layers.last().unwrap().folder.clone());
    (took, done.map_err(|e| e.to_string()))
}

/// `n` entries of lower layers are deleted, in a tenth as many folders.
fn deleted(layer: Layer, n: usize) -> Layer {
    (0..n).fold(layer, |layer, i| {
        layer.file(&format!("old{}/.wh.{i}", i / 10), b"")
    })
}

/// `n` files that come twice.
fn twice(layer: Layer, n: usize) -> Layer {
    (0..2 * n).fold(layer, |layer, i| {
        layer.file(&format!("file{}", i % n), b"x")
    })
}

/// `n` hard links to a file that only the layer below has.
fn links(layer: Layer, n: usize) -> Layer {
    (0..n).fold(layer, |layer, i| {
        layer.link_named(&format!("link{i}"), "base")
    })
}

/// What a layer deletes is noted until all of it is unpacked. An entry that
/// replaces another one, or is a link into a layer below, looks into these
/// notes, and that does not take longer the more there are.
#[test]
fn an_entry_costs_the_same_whatever_is_noted() {
    if !needs::root("an_entry_costs_the_same_whatever_is_noted") {
        return;
    }
    let n = 5_000;
    let base = || Layer::new().file("base", b"x");
    let cost = |layer: Layer| {
        let (took, done) = cost(vec![base()], layer);
        done.unwrap();
        took
    };
    for (what, entries) in [
        ("twice", twice as fn(Layer, usize) -> Layer),
        ("links", links),
    ] {
        let alone = cost(deleted(Layer::new(), n)) + cost(entries(Layer::new(), n));
        let together = cost(entries(deleted(Layer::new(), n), n));
        assert!(
            together < alone * 3,
            "{what}: {alone:?} one after the other, {together:?} together"
        );
    }
}

/// A file whose name is longer than the 100 bytes of a header.
fn long(layer: Layer, name: &str) -> Layer {
    layer
        .named("name", EntryType::GNULongName, 0o644, name.as_bytes(), "")
        .file("short", b"x")
}

/// A file as deep down as `folders` say, in a layer that lists no folder.
fn deep(layer: Layer, folders: usize) -> Layer {
    long(layer, &format!("{}file", "a/".repeat(folders)))
}

/// A folder that a layer does not list looks like the one in the layers
/// below. For a whole path of them those are gone through once.
#[test]
fn folders_in_folders_are_looked_for_once() {
    if !needs::root("folders_in_folders_are_looked_for_once") {
        return;
    }
    let other = Layer::new().file("other", b"");
    let (new, done) = cost(vec![other], deep(Layer::new(), 700));
    done.unwrap();
    let (again, done) = cost(
        vec![deep(Layer::new(), 700)],
        deep(Layer::new(), 700).file("b", b""),
    );
    done.unwrap();
    assert!(
        again < new * 10,
        "{new:?} without, {again:?} with the folders below"
    );
}

/// What an entry needs from the layers below, the look of its folder or the
/// file it is another name of, is looked for in one of them after the other.
/// The way down in a layer costs as much as the path is long, and not more
/// for a folder the deeper it is.
#[test]
fn to_look_into_many_layers_costs_little_in_deep_folders() {
    if !needs::root("to_look_into_many_layers_costs_little_in_deep_folders") {
        return;
    }
    let path = "a/".repeat(700);
    let cost = |below: Vec<Layer>, layer: Layer| {
        let (took, done) = cost(below, layer);
        done.unwrap();
        took
    };
    // Twelve layers on top of `first`.
    let layers = |first: Layer, rest: fn(Layer) -> Layer| {
        let rest = (0..12).map(|i| rest(Layer::new().file(&format!("layer{i}"), b"")));
        std::iter::once(first).chain(rest).collect::<Vec<_>>()
    };
    let folders = |layer: Layer| deep(layer, 700);

    // Nothing of it is in the layers below.
    let made = cost(layers(Layer::new(), |layer| layer), folders(Layer::new()));

    // They have all folders but the last one.
    let file = long(Layer::new(), &format!("{path}new/file"));
    let new = cost(layers(folders(Layer::new()), folders), file);

    // They have the folders, and the lowest one has the file.
    let kept = format!("{path}kept");
    let to_kept = Layer::new()
        .named("link", EntryType::GNULongLink, 0o644, kept.as_bytes(), "")
        .link_named("name", "short");
    let link = cost(layers(long(Layer::new(), &kept), folders), to_kept);

    assert!(
        new < made * 4 && link < made * 4,
        "{made:?} to make the folders, {new:?} with a new one in them, {link:?} for a link"
    );
}

/// A name can be longer than any path may be. That it is too long is said as
/// soon as it is.
#[test]
fn a_name_that_is_no_path_costs_what_its_length_does() {
    if !needs::root("a_name_that_is_no_path_costs_what_its_length_does") {
        return;
    }
    let unpack = |folders: usize| {
        let other = Layer::new().file("other", b"");
        let (took, done) = cost(vec![other], deep(Layer::new(), folders));
        let why = done.unwrap_err();
        assert!(why.contains("File name too long"), "{why:.500}");
        took
    };
    let apply = |folders: usize| {
        let archive = gzip(&deep(Layer::new(), folders).tar());
        let dir = tempfile::tempdir().unwrap();
        let before = worked();
        let why = apply_layer(&archive, dir.path()).unwrap_err().to_string();
        assert!(why.contains("File name too long"), "{why:.500}");
        worked() - before
    };
    let folders = HEADER_BYTES / 2 - 4;
    let (short, long, applied) = (unpack(4_000), unpack(folders), apply(folders));
    assert!(long < short * 5, "{short:?} for 8 KiB, {long:?} for 1 MiB");
    assert!(applied < short * 5, "{applied:?} for `diff::apply_layer`");
}

/// What a hard link copies from a layer below is limited like the layer
/// itself, to 64 GiB. It counts as the size of the file says, also if the
/// file has nothing but holes: a copy would fill them.
#[test]
fn hard_links_copy_as_much_as_a_layer_may_have() {
    if !needs::root("hard_links_copy_as_much_as_a_layer_may_have") {
        return;
    }
    let most = 64 * 1024 * 1024 * 1024;
    let scene = Scene::on_a_disk("size=16m");
    let base = || {
        let layer = Layer::new().file("small", b"x");
        with_sparse_file(layer, "holes", most, &[(most, b"")])
    };

    let more = Layer::new()
        .link_named("one", "small")
        .link_named("two", "holes");
    let why = scene.unpack(vec![base(), more]).unwrap_err();
    assert!(
        why.contains("\"two\"") && why.contains(&most.to_string()),
        "{why}"
    );

    // This much is allowed, only that the disk has no room for it.
    let all = Layer::new().link_named("two", "holes");
    let why = scene.unpack(vec![base(), all]).unwrap_err();
    assert!(why.contains("No space left on device"), "{why}");
}

/// A disk can be full of files while it has room for bytes. Nobody can look
/// that up later: when a layer cannot be unpacked, all of it is removed.
#[test]
fn a_disk_that_takes_no_more_files_is_called_that() {
    if !needs::root("a_disk_that_takes_no_more_files_is_called_that") {
        return;
    }
    let scene = Scene::on_a_disk("nr_inodes=300");
    for name in ["f", "folder/f", ".wh.f", "folder/.wh.f"] {
        let layer = (0..400).fold(Layer::new(), |layer, i| {
            layer.file(&format!("{name}{i}"), b"")
        });
        let why = scene.unpack(vec![layer]).unwrap_err();
        assert!(why.contains("No space left on device"), "{name}: {why}");
        assert!(why.contains("all 300 inodes"), "{name}: {why}");
        assert_eq!(scene.left(), [""; 0], "{name}");
    }

    let scene = Scene::on_a_disk("size=1m");
    let layer = Layer::new().file("large", &vec![0; 2 * 1024 * 1024]);
    let why = scene.unpack(vec![layer]).unwrap_err();
    assert!(why.contains("No space left on device"), "{why}");
    assert!(!why.contains("inodes"), "{why}");
}

/// An error stands in the log and in the state of a pod, each time that
/// somebody tries the image again. A name that is longer than any path is
/// there with its beginning and its length.
#[test]
fn an_error_has_no_name_of_a_mebibyte_in_it() {
    if !needs::root("an_error_has_no_name_of_a_mebibyte_in_it") {
        return;
    }
    let long = "n".repeat(HEADER_BYTES - 10);
    let whiteout = format!(".wh.{long}");
    let (name, link) = (EntryType::GNULongName, EntryType::GNULongLink);
    for (kind, header, entry, why) in [
        (name, &long, EntryType::Regular, "invalid filename"),
        (name, &long, EntryType::Directory, "invalid filename"),
        (name, &whiteout, EntryType::Regular, "File name too long"),
        (link, &long, EntryType::Symlink, "invalid filename"),
        (link, &long, EntryType::Link, "there is no such entry"),
    ] {
        let layer = Layer::new()
            .named("header", kind, 0o644, header.as_bytes(), "")
            .named("entry", entry, 0o755, b"", "");
        let error = Scene::new().unpack(vec![layer]).unwrap_err();
        assert!(error.len() < 1_000, "{} bytes: {error:.500}", error.len());
        assert!(error.contains(why), "{entry:?}: {error}");
        assert!(kind == link || error.contains("nnn"), "{error}");
    }
}
