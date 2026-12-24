// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Layers of an image as overlayfs stacks them.
//!
//! These tests unpack layers and mount them, so they need root; without it
//! each says that it is left out. The rules are those of the OCI image
//! specification (layer.md, "Whiteouts" and "Applying Changesets") and of
//! the kernel (`Documentation/filesystems/overlayfs.rst`, "whiteouts and
//! opaque directories").

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "common/layer.rs"]
mod layer;
#[path = "common/needs.rs"]
mod needs;

use cave_cri::layers::LayerStore;
use cave_cri::models::{ImageConfig, OciImage};
use cave_cri::rootfs::{assemble_rootfs, cleanup_rootfs};
use layer::{gzip, image_from, image_of, Layer};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The folders of one test, and the containers that are mounted in it.
struct Scene {
    dir: tempfile::TempDir,
    store: LayerStore,
    mounted: Vec<PathBuf>,
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = LayerStore::new(dir.path().join("state"));
        Self {
            dir,
            store,
            mounted: vec![],
        }
    }

    fn image(&self, layers: Vec<Layer>) -> OciImage {
        image_of(self.dir.path(), layers, ImageConfig::default())
    }

    /// The root file system of a new container.
    fn mount(&mut self, image: &OciImage) -> PathBuf {
        let container = self.dir.path().join(format!("c{}", self.mounted.len()));
        self.mounted.push(container.clone());
        assemble_rootfs(image, &self.store, &container).unwrap()
    }

    fn error(&self, image: &OciImage) -> String {
        let container = self.dir.path().join("refused");
        let why = assemble_rootfs(image, &self.store, &container)
            .unwrap_err()
            .to_string();
        cleanup_rootfs(&container).unwrap();
        why
    }

    /// The folders of unpacked layers.
    fn unpacked(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> =
            std::fs::read_dir(self.dir.path().join("state/layers/sha256"))
                .map(|entries| entries.map(|e| e.unwrap().path()).collect())
                .unwrap_or_default();
        found.sort();
        found
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        for container in &self.mounted {
            cleanup_rootfs(container).unwrap();
        }
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let left = mounts.contains(self.dir.path().to_str().unwrap());
        assert!(!left || std::thread::panicking(), "a mount is left behind");
    }
}

/// Everything below `dir`, without following links.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                found.push(format!("{name}/"));
                walk(root, &path, found);
            } else {
                found.push(name.to_string());
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

#[test]
fn what_an_upper_layer_deleted_is_gone() {
    if !needs::root("what_an_upper_layer_deleted_is_gone") {
        return;
    }
    let mut scene = Scene::new();
    let base = Layer::new()
        .dir("etc", 0o755)
        .file("etc/old.conf", b"old")
        .file("etc/kept.conf", b"kept")
        .dir("var", 0o755)
        .dir("var/cache", 0o755)
        .file("var/cache/blob", b"x")
        .dir("srv", 0o755)
        .file("srv/one", b"1")
        .dir("srv/sub", 0o755)
        .file("srv/sub/two", b"2");
    let upper = Layer::new()
        .file("etc/.wh.old.conf", b"")
        .file("var/.wh.cache", b"")
        // Opaque: nothing of the lower `srv` is left. The marker comes after
        // the new content, which stays all the same.
        .dir("srv", 0o755)
        .file("srv/new", b"n")
        .file("srv/.wh..wh..opq", b"")
        // Never existed.
        .file("etc/.wh.unknown", b"");
    let image = scene.image(vec![base, upper]);

    let rootfs = scene.mount(&image);

    assert_eq!(
        tree(&rootfs),
        ["etc/", "etc/kept.conf", "srv/", "srv/new", "var/"]
    );
    // And can be made again.
    std::fs::write(rootfs.join("etc/old.conf"), b"again").unwrap();
    std::fs::create_dir(rootfs.join("var/cache")).unwrap();
    assert_eq!(tree(&rootfs.join("var")), ["cache/"]);
}

/// "Whiteout files MUST only apply to resources in lower/parent layers."
#[test]
fn a_whiteout_leaves_its_own_layer_alone() {
    if !needs::root("a_whiteout_leaves_its_own_layer_alone") {
        return;
    }
    let mut scene = Scene::new();
    let base = Layer::new()
        .file("file", b"old")
        .dir("dir", 0o755)
        .file("dir/old", b"old");
    let upper = Layer::new()
        .file("file", b"new")
        .file(".wh.file", b"")
        .file(".wh.dir", b"")
        .dir("dir", 0o755)
        .file("dir/new", b"new");
    let image = scene.image(vec![base, upper]);

    let rootfs = scene.mount(&image);

    assert_eq!(tree(&rootfs), ["dir/", "dir/new", "file"]);
    assert_eq!(std::fs::read(rootfs.join("file")).unwrap(), b"new");
}

/// An opaque marker at the top hides all layers below. overlayfs does not
/// know that for the top folder itself.
#[test]
fn an_opaque_top_hides_the_layers_below() {
    if !needs::root("an_opaque_top_hides_the_layers_below") {
        return;
    }
    let mut scene = Scene::new();
    let image = scene.image(vec![
        Layer::new().file("one", b"1"),
        Layer::new().file(".wh..wh..opq", b"").file("two", b"2"),
        Layer::new().file("three", b"3"),
    ]);

    let rootfs = scene.mount(&image);

    assert_eq!(tree(&rootfs), ["three", "two"]);
}

#[test]
fn owner_mode_and_capabilities_are_those_of_the_image() {
    if !needs::root("owner_mode_and_capabilities_are_those_of_the_image") {
        return;
    }
    // `cap_net_raw=ep` as the kernel stores it (capability.h, version 2).
    let capability: [u8; 20] = [
        1, 0, 0, 2, 0, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    use tar::EntryType::{Block, Char, Directory, Fifo, Link, Regular, Symlink};
    let mut scene = Scene::new();
    let image = scene.image(vec![Layer::new()
        .entry("./", Directory, 0o755, (0, 0), b"", None, &[])
        .entry("bin/", Directory, 0o755, (0, 0), b"", None, &[])
        .entry("bin/su", Regular, 0o4755, (0, 0), b"su", None, &[])
        .entry("bin/wall", Regular, 0o2755, (0, 5), b"w", None, &[])
        .entry(
            "bin/ping",
            Regular,
            0o755,
            (0, 0),
            b"ping",
            None,
            &[
                ("security.capability", &capability),
                ("user.note", b"kept"),
                // Of the computer the image was made on, not of the image.
                ("trusted.overlay.opaque", b"y"),
                ("security.selinux", b"system_u:object_r:bin_t:s0"),
            ],
        )
        .entry("bin/ping6", Link, 0o755, (0, 0), b"", Some("bin/ping"), &[])
        .entry("home/", Directory, 0o700, (1000, 1001), b"", None, &[])
        .entry("home/note", Regular, 0o600, (1000, 1001), b"n", None, &[])
        .entry(
            "home/link",
            Symlink,
            0o777,
            (1000, 1001),
            b"",
            Some("note"),
            &[],
        )
        .entry("tmp/", Directory, 0o1777, (0, 0), b"", None, &[])
        .entry("dev/null", Char, 0o666, (0, 0), b"", Some("1:3"), &[])
        .entry("dev/loop0", Block, 0o660, (0, 6), b"", Some("7:0"), &[])
        .entry("run/pipe", Fifo, 0o620, (7, 8), b"", None, &[])]);

    let rootfs = scene.mount(&image);

    let look = |name: &str| {
        let meta = std::fs::symlink_metadata(rootfs.join(name)).unwrap();
        (meta.mode() & 0o7777, meta.uid(), meta.gid())
    };
    assert_eq!(look("."), (0o755, 0, 0));
    assert_eq!(look("bin/su"), (0o4755, 0, 0));
    assert_eq!(look("bin/wall"), (0o2755, 0, 5));
    assert_eq!(look("home"), (0o700, 1000, 1001));
    assert_eq!(look("home/note"), (0o600, 1000, 1001));
    assert_eq!(look("home/link").1, 1000);
    assert_eq!(look("tmp"), (0o1777, 0, 0));
    assert_eq!(look("run/pipe"), (0o620, 7, 8));
    let ping = rootfs.join("bin/ping");
    let attribute = |name: &str| xattr::get(&ping, name).unwrap();
    assert_eq!(attribute("security.capability").unwrap(), capability);
    assert_eq!(attribute("user.note").unwrap(), b"kept");
    let layer = scene.unpacked()[0].join("fs/bin/ping");
    assert_eq!(xattr::get(&layer, "trusted.overlay.opaque").unwrap(), None);
    assert_eq!(xattr::get(&layer, "security.selinux").unwrap(), None);
    let links = |name: &str| std::fs::metadata(rootfs.join(name)).unwrap().nlink();
    assert_eq!((links("bin/ping"), links("bin/ping6")), (2, 2));
    let null = std::fs::symlink_metadata(rootfs.join("dev/null")).unwrap();
    assert!(null.file_type().is_char_device());
    assert_eq!(null.rdev(), nix::sys::stat::makedev(1, 3));
    let block = std::fs::symlink_metadata(rootfs.join("dev/loop0")).unwrap();
    assert!(block.file_type().is_block_device());
    let pipe = std::fs::symlink_metadata(rootfs.join("run/pipe")).unwrap();
    assert!(pipe.file_type().is_fifo());
    for name in ["home", "home/note", "bin", "dev/null"] {
        let meta = std::fs::symlink_metadata(rootfs.join(name)).unwrap();
        assert_eq!(meta.mtime(), 1_700_000_000, "{name}");
    }
}

/// A layer that changes `srv/data/file` does not have to list `srv` and
/// `srv/data`. They stay what the layers below made them.
#[test]
fn folders_a_layer_does_not_list_keep_their_owner_and_mode() {
    if !needs::root("folders_a_layer_does_not_list_keep_their_owner_and_mode") {
        return;
    }
    use tar::EntryType::Directory;
    let mut scene = Scene::new();
    let image = scene.image(vec![
        Layer::new()
            .entry("srv/", Directory, 0o711, (10, 11), b"", None, &[])
            .entry("srv/data/", Directory, 0o770, (12, 13), b"", None, &[])
            .entry("srv/gone/", Directory, 0o770, (12, 13), b"", None, &[]),
        Layer::new().file("other", b"").file("srv/.wh.gone", b""),
        Layer::new()
            .file("srv/data/file", b"new")
            .file("srv/gone/file", b"new")
            .file("srv/data/.wh.nothing", b""),
    ]);

    let rootfs = scene.mount(&image);

    let look = |name: &str| {
        let meta = std::fs::metadata(rootfs.join(name)).unwrap();
        (meta.mode() & 0o7777, meta.uid(), meta.gid())
    };
    assert_eq!(look("srv"), (0o711, 10, 11));
    assert_eq!(look("srv/data"), (0o770, 12, 13));
    assert_eq!(
        look("srv/gone"),
        (0o755, 0, 0),
        "a folder that was removed in between has nothing to pass on"
    );
}

/// What a container writes is its own; the layers are there once.
#[test]
fn layers_are_unpacked_once_for_all_containers() {
    if !needs::root("layers_are_unpacked_once_for_all_containers") {
        return;
    }
    let mut scene = Scene::new();
    let base = || Layer::new().dir("etc", 0o755).file("etc/name", b"base");
    let one = scene.image(vec![base(), Layer::new().file("one", b"1")]);
    let two = scene.image(vec![base(), Layer::new().file("two", b"2")]);
    let first = scene.mount(&one);
    assert_eq!(scene.unpacked().len(), 2);
    let inode = |rootfs: &Path| std::fs::metadata(rootfs.join("etc/name")).unwrap().ino();
    let before = inode(&first);
    // Without its blobs an image can still be used: nothing is unpacked.
    for layer in &one.layers {
        std::fs::remove_file(layer.local_path.as_ref().unwrap()).unwrap();
    }

    let second = scene.mount(&one);
    std::fs::write(second.join("etc/name"), b"mine").unwrap();
    std::fs::write(second.join("new"), b"mine").unwrap();

    assert_eq!(std::fs::read(first.join("etc/name")).unwrap(), b"base");
    assert!(!first.join("new").exists());
    assert_eq!(inode(&first), before);
    assert_eq!(scene.unpacked().len(), 2);

    // Another image with the same base only adds its own layer. The blob of
    // the base is written again by `image`, and not read.
    let base_blob = two.layers[0].local_path.as_ref().unwrap();
    std::fs::write(base_blob, b"not a layer any more").unwrap();
    let third = scene.mount(&two);
    assert_eq!(tree(&third), ["etc/", "etc/name", "two"]);
    assert_eq!(scene.unpacked().len(), 3);
}

/// Several containers of a new image at the same time.
#[test]
fn a_layer_that_is_wanted_twice_at_once_is_there_once() {
    if !needs::root("a_layer_that_is_wanted_twice_at_once_is_there_once") {
        return;
    }
    let mut scene = Scene::new();
    let mut layer = Layer::new();
    for i in 0..200 {
        layer = layer.file(&format!("f{i}"), &[i as u8; 4096]);
    }
    let image = scene.image(vec![layer]);
    let containers: Vec<PathBuf> = (0..4)
        .map(|i| scene.dir.path().join(format!("p{i}")))
        .collect();
    scene.mounted = containers.clone();

    std::thread::scope(|scope| {
        for container in &containers {
            let (image, store) = (&image, &scene.store);
            scope.spawn(move || {
                let rootfs = assemble_rootfs(image, store, container).unwrap();
                assert_eq!(std::fs::read_dir(rootfs).unwrap().count(), 200);
            });
        }
    });

    assert_eq!(scene.unpacked().len(), 1);
}

/// `diff_ids` in the configuration say what the unpacked layers have to be.
#[test]
fn a_layer_with_another_content_than_the_image_says_is_refused() {
    if !needs::root("a_layer_with_another_content_than_the_image_says_is_refused") {
        return;
    }
    let scene = Scene::new();
    let mut image = scene.image(vec![Layer::new().file("a", b"1")]);
    image.config.diff_ids = vec![layer::sha256(b"something else")];

    let why = scene.error(&image);

    assert!(why.contains("diff_id"), "{why}");
    assert!(scene.unpacked().is_empty(), "nothing is left behind");

    let mut image = scene.image(vec![Layer::new().file("a", b"1")]);
    image.config.diff_ids.clear();
    let why = scene.error(&image);
    assert!(why.contains("diff_id"), "{why}");

    let mut image = scene.image(vec![Layer::new().file("a", b"1")]);
    image.layers[0].local_path = None;
    let why = scene.error(&image);
    assert!(why.contains("not been pulled"), "{why}");
}

/// Layers come plain, with gzip (also in several pieces, as pigz and
/// eStargz write them) and with zstd.
#[test]
fn layers_are_read_in_every_form_they_come_in() {
    if !needs::root("layers_are_read_in_every_form_they_come_in") {
        return;
    }
    let tar_of = |name: &str| Layer::new().file(name, &vec![b'x'; 300_000]).tar();
    let in_pieces = |tar: &[u8]| {
        let (a, b) = tar.split_at(tar.len() / 2);
        [gzip(a), gzip(b)].concat()
    };
    let mut scene = Scene::new();
    let (plain, gz, pieces, zst) = (tar_of("a"), tar_of("b"), tar_of("c"), tar_of("d"));
    let layers = [
        (plain.clone(), plain),
        (gz.clone(), gzip(&gz)),
        (pieces.clone(), in_pieces(&pieces)),
        (zst.clone(), zstd::encode_all(zst.as_slice(), 0).unwrap()),
    ];
    let image = image_from(scene.dir.path(), &layers, ImageConfig::default());

    let rootfs = scene.mount(&image);

    assert_eq!(tree(&rootfs), ["a", "b", "c", "d"]);
    for name in ["a", "b", "c", "d"] {
        assert_eq!(std::fs::metadata(rootfs.join(name)).unwrap().len(), 300_000);
    }
}

/// A layer that breaks off is an error, wherever it does.
#[test]
fn a_layer_that_breaks_off_is_refused() {
    if !needs::root("a_layer_that_breaks_off_is_refused") {
        return;
    }
    let tar = Layer::new().file("a", &vec![b'x'; 300_000]).tar();
    let whole = gzip(&tar);
    for stored in [
        tar[..100_000].to_vec(),
        whole[..whole.len() / 2].to_vec(),
        whole[..whole.len() - 4].to_vec(),
    ] {
        let scene = Scene::new();
        let image = image_from(
            scene.dir.path(),
            &[(tar.clone(), stored)],
            ImageConfig::default(),
        );
        scene.error(&image);
        assert!(scene.unpacked().is_empty());
    }
}

/// An image can have more layers than fit into one mount with their whole
/// names.
#[test]
fn an_image_with_many_layers_can_be_mounted() {
    if !needs::root("an_image_with_many_layers_can_be_mounted") {
        return;
    }
    let mut scene = Scene::new();
    let layers = (0..60)
        .map(|i| Layer::new().file(&format!("f{i}"), b"x"))
        .collect();
    let image = scene.image(layers);

    let rootfs = scene.mount(&image);

    assert_eq!(std::fs::read_dir(rootfs).unwrap().count(), 60);
}

/// The folder of the layers is for root only: an image can hold programs
/// that change the user.
#[test]
fn the_layers_are_out_of_reach_for_other_users() {
    if !needs::root("the_layers_are_out_of_reach_for_other_users") {
        return;
    }
    let mut scene = Scene::new();
    let image = scene.image(vec![Layer::new().file("a", b"1")]);
    scene.mount(&image);
    for dir in ["state/layers", "c0"] {
        let mode = std::fs::metadata(scene.dir.path().join(dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "{dir}");
    }
}

/// A folder besides the layers, with a folder in it, and what it is like.
struct Outside(tempfile::TempDir);

impl Outside {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        Self(dir)
    }

    fn path(&self) -> &str {
        self.0.path().to_str().unwrap()
    }

    /// Names, times, modes and marks of the two folders.
    fn look(&self) -> Vec<String> {
        [self.0.path().to_path_buf(), self.0.path().join("sub")]
            .iter()
            .map(|folder| {
                let meta = std::fs::metadata(folder).unwrap();
                let mark = xattr::get(folder, "trusted.overlay.opaque").unwrap();
                let (names, time, mode) = (tree(folder), meta.mtime(), meta.mode());
                format!("{names:?} {time} {mode:o} {mark:?}")
            })
            .collect()
    }
}

/// What a layer deletes is noted and marked when all of it is unpacked. By
/// then something else can have the name of a folder that was noted. What
/// was noted for the folder is gone with it.
#[test]
fn a_mark_stays_below_the_folder_of_its_layer() {
    if !needs::root("a_mark_stays_below_the_folder_of_its_layer") {
        return;
    }
    let mut scene = Scene::new();
    let outside = Outside::new();
    let before = outside.look();
    let noted = || {
        Layer::new()
            .dir("a", 0o755)
            .file("a/.wh.one", b"")
            .file("a/.wh..wh..opq", b"")
            .dir("a/sub", 0o755)
            .file("a/sub/.wh.two", b"")
            .file("a/sub/.wh..wh..opq", b"")
    };

    // The folder itself becomes a link.
    let image = scene.image(vec![noted().symlink("a", outside.path())]);
    let rootfs = scene.mount(&image);
    assert_eq!(tree(&rootfs), ["a"]);
    assert_eq!(outside.look(), before);

    // A folder further up does.
    let deeper = Layer::new()
        .dir("top", 0o755)
        .dir("top/sub", 0o755)
        .file("top/sub/.wh.one", b"")
        .file("top/sub/.wh..wh..opq", b"")
        .symlink("top", outside.path());
    let image = scene.image(vec![deeper]);
    let rootfs = scene.mount(&image);
    assert_eq!(tree(&rootfs), ["top"]);
    assert_eq!(outside.look(), before);

    // And it becomes a file.
    let image = scene.image(vec![noted().file("a", b"x")]);
    let rootfs = scene.mount(&image);
    assert_eq!(tree(&rootfs), ["a"]);
}

/// A folder that is there again is a new one. What is deleted in it is what
/// the layer says after that.
#[test]
fn a_folder_that_is_made_again_begins_without_marks() {
    if !needs::root("a_folder_that_is_made_again_begins_without_marks") {
        return;
    }
    let mut scene = Scene::new();
    let outside = Outside::new();
    let before = outside.look();
    let base = Layer::new()
        .dir("a", 0o755)
        .file("a/one", b"1")
        .file("a/two", b"2")
        .dir("b", 0o755)
        .file("b/old", b"old");
    let upper = Layer::new()
        .dir("a", 0o755)
        .file("a/.wh.one", b"")
        .symlink("a", outside.path())
        .dir("a", 0o755)
        .file("a/.wh.two", b"")
        .file("a/three", b"3")
        // This one says that `b` is deleted, whatever has the name later.
        .file("b", b"x")
        .file(".wh.b", b"")
        .dir("b", 0o755)
        .file("b/new", b"new");
    let image = scene.image(vec![base, upper]);

    let rootfs = scene.mount(&image);

    assert_eq!(tree(&rootfs), ["a/", "a/one", "a/three", "b/", "b/new"]);
    assert_eq!(outside.look(), before);
}

/// A layer may list a folder more than once. Owner and mode are then those
/// of the last time, and the time of change is that of the first.
#[test]
fn a_folder_that_is_listed_again_keeps_its_first_time() {
    if !needs::root("a_folder_that_is_listed_again_keeps_its_first_time") {
        return;
    }
    let mut scene = Scene::new();
    let image = scene.image(vec![Layer::new()
        .at(1_000)
        .dir("./", 0o700)
        .dir("a", 0o700)
        .dir("a/b", 0o755)
        .file("a/b/file", b"x")
        .at(2_000)
        .dir("a", 0o711)
        .at(3_000)
        .dir("a", 0o750)
        .dir("./", 0o755)
        // This one is there anew, and what was before does not count.
        .at(4_000)
        .dir("c", 0o755)
        .file("c", b"x")
        .at(5_000)
        .dir("c", 0o755)]);

    let rootfs = scene.mount(&image);

    let look = |name: &str| {
        let meta = std::fs::metadata(rootfs.join(name)).unwrap();
        (meta.mtime(), meta.mode() & 0o7777)
    };
    assert_eq!(look("a"), (1_000, 0o750));
    assert_eq!(look("a/b"), (1_000, 0o755));
    assert_eq!(look("c"), (5_000, 0o755));
    // The top folder of the mount is that of the container.
    let top = std::fs::metadata(scene.unpacked()[0].join("fs")).unwrap();
    assert_eq!((top.mtime(), top.mode() & 0o7777), (1_000, 0o755));
}

/// What is noted about a folder goes with it, and nothing else does. As text
/// `a-b` and `a.d` come between `a` and `a/b`.
#[test]
fn only_what_is_noted_below_a_folder_goes_with_it() {
    if !needs::root("only_what_is_noted_below_a_folder_goes_with_it") {
        return;
    }
    let mut scene = Scene::new();
    let mut base = Layer::new();
    let mut upper = Layer::new().at(1_000);
    for folder in ["a", "a/b", "a/c", "a-b", "a-b/c", "a.d", "a0"] {
        base = base
            .dir(folder, 0o755)
            .file(&format!("{folder}/one"), b"1")
            .file(&format!("{folder}/two"), b"2");
        upper = upper.dir(folder, 0o755);
    }
    for note in [
        "a/.wh.one",
        "a/b/.wh.one",
        "a/c/.wh..wh..opq",
        "a-b/.wh.one",
        "a-b/c/.wh..wh..opq",
        "a.d/.wh.one",
        ".wh.a0",
    ] {
        upper = upper.file(note, b"");
    }
    // Now all that was noted about `a` is about something else.
    let upper = upper.file("a", b"x").at(2_000).dir("a", 0o755);
    let image = scene.image(vec![base, upper]);

    let rootfs = scene.mount(&image);

    let expected = [
        "a-b/", "a-b/c/", "a-b/two", "a.d/", "a.d/two", "a/", "a/b/", "a/b/one", "a/b/two", "a/c/",
        "a/c/one", "a/c/two", "a/one", "a/two", "a0/",
    ];
    assert_eq!(tree(&rootfs), expected);
    let time = |name: &str| std::fs::metadata(rootfs.join(name)).unwrap().mtime();
    assert_eq!(
        ["a", "a-b", "a-b/c", "a.d"].map(time),
        [2_000, 1_000, 1_000, 1_000]
    );
}

/// Some tools write names with a `/` at the start. That is the top of the
/// root file system, as for every process in the container.
#[test]
fn a_name_that_begins_with_a_slash_is_below_the_top() {
    if !needs::root("a_name_that_begins_with_a_slash_is_below_the_top") {
        return;
    }
    let mut scene = Scene::new();
    let base = Layer::new().dir("etc", 0o755).file("etc/old", b"old");
    let upper = Layer::new()
        .dir_named("/", 0o755)
        .dir_named("/app/", 0o750)
        .file_named("/app/run", b"run")
        .link_named("/app/again", "/app/run")
        .link_named("app/third", "/app/run")
        .file_named("/etc/.wh.old", b"")
        .file_named("//srv/deep/file", b"x");
    let image = scene.image(vec![base, upper]);

    let rootfs = scene.mount(&image);

    assert_eq!(
        tree(&rootfs),
        [
            "app/",
            "app/again",
            "app/run",
            "app/third",
            "etc/",
            "srv/",
            "srv/deep/",
            "srv/deep/file"
        ]
    );
    let run = std::fs::metadata(rootfs.join("app/run")).unwrap();
    for name in ["app/again", "app/third"] {
        let other = std::fs::metadata(rootfs.join(name)).unwrap();
        assert_eq!((other.ino(), other.nlink()), (run.ino(), 3), "{name}");
    }
    let mode = std::fs::metadata(rootfs.join("app")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0o750);
}

/// A hard link is another name of the same entry, also if that is a link
/// which leads nowhere here.
#[test]
fn a_hard_link_is_another_name_of_the_same_entry() {
    if !needs::root("a_hard_link_is_another_name_of_the_same_entry") {
        return;
    }
    use tar::EntryType::{Fifo, Regular};
    let mut scene = Scene::new();
    let base = Layer::new()
        .dir("opt", 0o755)
        .entry(
            "opt/tool",
            Regular,
            0o4711,
            (7, 8),
            b"tool",
            None,
            &[("user.note", b"kept")],
        )
        .symlink("opt/link", "/usr/bin/tool")
        .dir("gone", 0o755)
        .file("gone/file", b"x");
    let upper = Layer::new()
        .symlink("one", "/usr/bin/tool")
        .link_named("two", "one")
        .symlink("lost", "no/such/file")
        .link_named("lost-too", "lost")
        .entry("fifo", Fifo, 0o600, (0, 0), b"", None, &[])
        .link_named("fifo-too", "fifo")
        // Only a layer below has these.
        .link_named("bin/tool", "opt/tool")
        .link_named("bin/link", "opt/link");
    let image = scene.image(vec![base, upper]);

    let rootfs = scene.mount(&image);

    for (first, second, to) in [
        ("one", "two", "/usr/bin/tool"),
        ("lost", "lost-too", "no/such/file"),
    ] {
        let (first, second) = (rootfs.join(first), rootfs.join(second));
        assert_eq!(std::fs::read_link(&second).unwrap(), Path::new(to));
        let ino = |path: &Path| std::fs::symlink_metadata(path).unwrap().ino();
        assert_eq!(ino(&first), ino(&second));
    }
    let fifo = std::fs::symlink_metadata(rootfs.join("fifo-too")).unwrap();
    assert!(fifo.file_type().is_fifo() && fifo.nlink() == 2);
    let tool = rootfs.join("bin/tool");
    let meta = std::fs::metadata(&tool).unwrap();
    assert_eq!(
        (meta.uid(), meta.gid(), meta.mode() & 0o7777),
        (7, 8, 0o4711)
    );
    assert_eq!((meta.len(), meta.mtime()), (4, 1_700_000_000));
    assert_eq!(xattr::get(&tool, "user.note").unwrap().unwrap(), b"kept");
    let link = std::fs::read_link(rootfs.join("bin/link")).unwrap();
    assert_eq!(link, Path::new("/usr/bin/tool"));

    // A layer that hides those below hides this, too.
    let image = scene.image(vec![
        Layer::new().file("file", b"x"),
        Layer::new().file(".wh..wh..opq", b""),
        Layer::new().link_named("second", "file"),
    ]);
    assert!(scene.error(&image).contains("second"));

    // What is in no layer has no other name.
    for (deleted, target) in [
        (".wh.gone", "gone/file"),
        ("gone/.wh..wh..opq", "gone/file"),
        ("x", "nowhere"),
        ("x", "opt"),
    ] {
        let base = Layer::new()
            .dir("opt", 0o755)
            .dir("gone", 0o755)
            .file("gone/file", b"x");
        let upper = Layer::new()
            .dir("opt", 0o755)
            .file(deleted, b"")
            .link_named("second", target);
        let why = scene.error(&scene.image(vec![base, upper]));
        assert!(why.contains("second"), "{target}: {why}");
    }
}

/// An entry of a layer below has no other name if this layer deletes it, or a
/// folder that it is in. What only has a similar name does not matter.
#[test]
fn a_hard_link_is_refused_for_what_its_layer_deletes() {
    if !needs::root("a_hard_link_is_refused_for_what_its_layer_deletes") {
        return;
    }
    for (deleted, is_gone) in [
        (".wh.op", false),
        (".wh.opt-sub", false),
        ("opt/.wh.su", false),
        ("opt/sub/.wh.fil", false),
        ("opt/sub/.wh.file2", false),
        ("opt/sub2/.wh..wh..opq", false),
        ("opt-sub/.wh..wh..opq", false),
        (".wh.opt", true),
        ("opt/.wh.sub", true),
        ("opt/sub/.wh.file", true),
        (".wh..wh..opq", true),
        ("opt/.wh..wh..opq", true),
        ("opt/sub/.wh..wh..opq", true),
    ] {
        let mut scene = Scene::new();
        let base = Layer::new()
            .dir("opt", 0o755)
            .dir("opt/sub", 0o755)
            .file("opt/sub/file", b"x");
        let upper = Layer::new()
            .file(deleted, b"")
            .link_named("second", "opt/sub/file");
        let image = scene.image(vec![base, upper]);
        if is_gone {
            let why = scene.error(&image);
            assert!(why.contains("there is no such entry"), "{deleted}: {why}");
        } else {
            let second = scene.mount(&image).join("second");
            assert_eq!(std::fs::read(second).unwrap(), b"x", "{deleted}");
        }
    }
}

/// Deleting the folder of a container would go into what is mounted there,
/// the folder of a volume for example.
#[test]
fn a_folder_with_a_mount_in_it_is_not_deleted() {
    if !needs::root("a_folder_with_a_mount_in_it_is_not_deleted") {
        return;
    }
    use nix::mount::{mount, umount2, MntFlags, MsFlags};
    let dir = tempfile::tempdir().unwrap();
    let volume = dir.path().join("container/with space/volume");
    std::fs::create_dir_all(&volume).unwrap();
    let (kind, flags) = (Some("tmpfs"), MsFlags::empty());
    mount(kind, &volume, kind, flags, None::<&str>).unwrap();
    std::fs::write(volume.join("data"), b"precious").unwrap();

    let refused = cleanup_rootfs(&dir.path().join("container"));
    let data = std::fs::read(volume.join("data"));
    umount2(&volume, MntFlags::MNT_DETACH).unwrap();

    let why = refused.unwrap_err().to_string();
    assert!(why.contains("with space/volume"), "{why}");
    assert_eq!(data.unwrap(), b"precious");
    cleanup_rootfs(&dir.path().join("container")).unwrap();
    assert!(!dir.path().join("container").exists());
}
