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
use layer::{gzip, image_of, Layer};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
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
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = LayerStore::new(dir.path().join("state"));
        Self { dir, store }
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

    /// The names of what there is in the folder of the layers.
    fn left(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.dir.path().join("state/layers")) else {
            return vec![];
        };
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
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
