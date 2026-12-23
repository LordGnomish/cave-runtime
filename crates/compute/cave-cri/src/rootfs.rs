// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Root filesystem assembly from OCI image layers using overlayfs.

use crate::containment;
use crate::error::{error_chain, CriError, CriResult};
use crate::models::OciImage;
use crate::paths;
use std::path::{Path, PathBuf};

/// Assemble a rootfs from OCI image layers.
///
/// Uses overlayfs to stack layers (lower=layer1:layer2:..., upper=writable, work=workdir).
/// If no layer was extracted there is nothing to stack and nothing is
/// mounted: the returned `merged` directory is then a plain, empty directory.
pub fn assemble_rootfs(image: &OciImage, container_id: &str) -> CriResult<PathBuf> {
    let container_dir = paths::container_dir(container_id);
    let rootfs = container_dir.join("rootfs");
    let upper = container_dir.join("upper");
    let work = container_dir.join("work");
    let merged = container_dir.join("merged");

    // Create directories
    for dir in [&rootfs, &upper, &work, &merged] {
        std::fs::create_dir_all(dir)
            .map_err(|e| CriError::Rootfs(format!("failed to create {}: {}", dir.display(), e)))?;
    }

    // Extract layers into rootfs
    for (i, layer) in image.layers.iter().enumerate() {
        if let Some(ref local_path) = layer.local_path {
            let layer_dir = container_dir.join(format!("layer_{}", i));
            std::fs::create_dir_all(&layer_dir)
                .map_err(|e| CriError::Rootfs(format!("failed to create layer dir: {}", e)))?;
            extract_layer(local_path, &layer_dir)?;
        }
    }

    // On Linux: mount overlayfs
    #[cfg(target_os = "linux")]
    {
        let lower_dirs = overlay_lower_dirs(image, &container_dir);
        if lower_dirs.is_empty() {
            // overlayfs needs at least one lower directory (mount(2) fails
            // with EINVAL otherwise). With no extracted layer there is
            // nothing to stack: the empty `merged` directory is the rootfs.
            tracing::debug!(
                "no extracted layers for {} — rootfs is a plain directory",
                container_id
            );
        } else {
            let opts = overlay_options(&lower_dirs, &upper, &work);
            nix::mount::mount(
                Some("overlay"),
                &merged,
                Some("overlay"),
                nix::mount::MsFlags::empty(),
                Some(opts.as_str()),
            )
            .map_err(|e| CriError::Rootfs(format!("overlayfs mount failed: {}", e)))?;
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        tracing::warn!("overlayfs not available on this OS — using flat copy for rootfs");
        // On non-Linux, just use the last extracted layer as rootfs
    }

    Ok(merged)
}

/// The lower directories for the overlay mount: the directory of every layer
/// that was extracted (a layer without a local blob is skipped by
/// `assemble_rootfs` and has no directory), topmost layer first. overlayfs
/// stacks `lowerdir=a:b:c` with `a` on top, image layers are listed base
/// first.
#[cfg(target_os = "linux")]
fn overlay_lower_dirs(image: &OciImage, container_dir: &Path) -> Vec<PathBuf> {
    image
        .layers
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, layer)| layer.local_path.is_some())
        .map(|(i, _)| container_dir.join(format!("layer_{}", i)))
        .collect()
}

/// The option string for mounting an overlay of `lower_dirs` (topmost
/// first) with a writable `upper` layer and its `work` directory.
#[cfg(target_os = "linux")]
fn overlay_options(lower_dirs: &[PathBuf], upper: &Path, work: &Path) -> String {
    let lower: Vec<String> = lower_dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect();
    format!(
        "lowerdir={},upperdir={},workdir={}",
        lower.join(":"),
        upper.display(),
        work.display()
    )
}

/// Extract a tar.gz layer into a directory, handling OCI whiteout files.
///
/// Whiteout semantics (OCI spec §7.3.2):
///  - `.wh.<name>`        — delete file/dir `<name>` from lower layers
///  - `.wh..wh..opq`     — opaque whiteout: ignore all lower-layer contents for this dir
///
/// # Containment
///
/// A layer is untrusted input: nothing in it may create, change or delete a
/// path outside `target_dir`. A member that would do so makes the extraction
/// fail with an error that names the member. It is not skipped: skipping
/// would produce a root filesystem that silently differs from the image, and
/// a layer that tries to leave its directory is malformed or hostile either
/// way, so the image is refused as a whole.
///
/// Refused are:
///  - a member name that is absolute or has a `..` component. Names are not
///    normalised, so `a/../b` is refused as well;
///  - a member whose directory is, after resolving symlinks, not inside
///    `target_dir` (a symlink that an earlier member pointed elsewhere), or
///    cannot be resolved at all;
///  - a hard link whose link name does not resolve to a path inside
///    `target_dir`;
///  - a whiteout whose name after `.wh.` is empty, `.` or `..`: it would
///    remove its own directory or the parent of it.
///
/// A symlink member is stored as it is, wherever it points; it is only
/// never followed out of `target_dir`. A whiteout removes the entry it
/// names, never what a symlink of that name points to.
///
/// Files, directories and links are written by [`tar::Entry::unpack_in`],
/// which does the symlink and hard link checks; the checks for member names
/// and for whiteouts, which `tar` knows nothing about, are those of
/// `crate::containment`, which `diff::walking_differ` uses as well. As in
/// the `tar` crate, a process that changes `target_dir` while a layer is
/// being extracted is not defended against.
pub(crate) fn extract_layer(archive_path: &Path, target_dir: &Path) -> CriResult<()> {
    let file = std::fs::File::open(archive_path)
        .map_err(|e| CriError::Rootfs(format!("cannot open layer: {}", e)))?;

    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);

    // Every containment check below compares resolved paths with this one.
    let layer_root = std::fs::create_dir_all(target_dir)
        .and_then(|()| target_dir.canonicalize())
        .map_err(|e| {
            CriError::Rootfs(format!(
                "cannot resolve layer directory {}: {}",
                target_dir.display(),
                e
            ))
        })?;
    let layer_root = layer_root.as_path();

    for entry in archive
        .entries()
        .map_err(|e| CriError::Rootfs(format!("layer read failed: {}", e)))?
    {
        let mut entry = entry.map_err(|e| CriError::Rootfs(format!("layer entry error: {}", e)))?;

        let entry_path = entry
            .path()
            .map_err(|e| CriError::Rootfs(format!("entry path error: {}", e)))?
            .to_path_buf();

        containment::check_member_name(&entry_path).map_err(|why| rejected(&entry_path, why))?;

        let file_name = entry_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        if file_name == ".wh..wh..opq" {
            // Opaque whiteout: mark directory so overlay ignores lower layers
            // In a real overlayfs setup the kernel handles this via trusted.overlay.opaque xattr.
            // For our non-overlayfs fallback we mark it with a sentinel file.
            if let Some(dir) = containment::whiteout_dir(layer_root, &entry_path, true)
                .map_err(|why| rejected(&entry_path, why))?
            {
                // `create_new` does not follow a symlink that has the
                // marker's name. As before, a marker that cannot be written
                // is not an error.
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dir.join(".wh..wh..opq"))
                    .ok();
            }
            continue;
        }

        if let Some(whiteout_name) = file_name.strip_prefix(".wh.") {
            // Whiteout: delete the named file/dir from this layer dir
            containment::check_whiteout_name(whiteout_name)
                .map_err(|why| rejected(&entry_path, why))?;
            if let Some(dir) = containment::whiteout_dir(layer_root, &entry_path, false)
                .map_err(|why| rejected(&entry_path, why))?
            {
                // Removes the entry itself, not what a symlink of that name
                // points to.
                containment::remove_entry(&dir.join(whiteout_name));
            }
            continue;
        }

        // Anything else is unpacked below `layer_root`. `unpack_in` creates
        // missing parent directories and refuses to follow a symlink out of
        // `layer_root`, for the member as well as for a hard link's target.
        match entry.unpack_in(layer_root) {
            Ok(true) => {}
            // `unpack_in` reports a member it skipped for its name this way.
            Ok(false) => {
                return Err(rejected(
                    &entry_path,
                    "it would be unpacked outside the layer directory",
                ));
            }
            Err(e) => {
                return Err(CriError::Rootfs(format!(
                    "layer extraction failed for {:?}: {}",
                    entry_path,
                    error_chain(&e)
                )));
            }
        }
    }

    Ok(())
}

/// The error for a layer member that is refused.
fn rejected(member: &Path, why: impl std::fmt::Display) -> CriError {
    CriError::Rootfs(format!("layer member {:?} rejected: {}", member, why))
}

/// Cleanup rootfs and all container data.
pub fn cleanup_rootfs(container_id: &str) -> CriResult<()> {
    let container_dir = paths::container_dir(container_id);

    // Unmount overlayfs first
    #[cfg(target_os = "linux")]
    {
        let merged = container_dir.join("merged");
        if merged.exists() {
            let _ = nix::mount::umount(&merged);
        }
    }

    if container_dir.exists() {
        std::fs::remove_dir_all(&container_dir)
            .map_err(|e| CriError::Rootfs(format!("cleanup failed: {}", e)))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{LayerStore, UnpackedLayer};
    use crate::models::{ImageConfig, OciImage, OciLayer};
    use crate::paths;
    use chrono::Utc;
    use std::collections::BTreeMap;
    use std::os::unix::fs::MetadataExt;

    fn make_empty_image() -> OciImage {
        OciImage {
            reference: "test:latest".into(),
            digest: "sha256:empty".into(),
            manifest_digest: None,
            layers: vec![],
            config: ImageConfig::default(),
            size_bytes: 0,
            pulled_at: Utc::now(),
        }
    }

    #[test]
    fn test_container_root_path() {
        let _root = crate::paths::tests::lock_root_env();
        let path = paths::container_dir("test123").join("merged");
        assert!(path.to_string_lossy().contains("test123"));
    }

    #[test]
    fn test_container_root_path_structure() {
        // Default root is /var/lib/cave when no override is set.
        let _root = crate::paths::tests::lock_root_env();
        let prev = std::env::var("CAVE_ROOT_DIR").ok();
        std::env::remove_var("CAVE_ROOT_DIR");
        let path = paths::container_dir("abc");
        assert!(path.starts_with("/var/lib/cave/containers"));
        if let Some(v) = prev {
            std::env::set_var("CAVE_ROOT_DIR", v);
        }
    }

    /// The state of one test: a store for layers and a container's folder.
    fn scene() -> (tempfile::TempDir, LayerStore, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let store = LayerStore::new(dir.path().to_path_buf());
        let container = dir.path().join("containers").join("c1");
        (dir, store, container)
    }

    #[test]
    fn test_assemble_rootfs_empty_layers_creates_dirs() {
        let (_dir, store, container) = scene();
        let rootfs = assemble_rootfs(&make_empty_image(), &store, &container).unwrap();
        assert_eq!(rootfs, container.join("merged"));
        for name in ["merged", "upper", "work"] {
            assert!(container.join(name).is_dir(), "{name}");
        }
        cleanup_rootfs(&container).unwrap();
    }

    /// A layer that is not there cannot be left out: the container would
    /// run in something else than its image.
    #[test]
    fn test_assemble_rootfs_layer_without_local_path() {
        let (_dir, store, container) = scene();
        let mut image = make_empty_image();
        image.config.diff_ids = vec![format!("sha256:{}", "a".repeat(64))];
        image.layers.push(OciLayer {
            digest: "sha256:abc".into(),
            size: 100,
            media_type: "application/vnd.oci.image.layer.v1.tar+gzip".into(),
            local_path: None, // no local file
        });
        match assemble_rootfs(&image, &store, &container) {
            Err(CriError::Rootfs(why)) => assert!(why.contains("not been pulled"), "{why}"),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    /// The members of `archive` go to `target` the way they do for a
    /// container, only that the owner is whoever runs the test.
    fn extract_layer(archive: &Path, target: &Path) -> CriResult<Removals> {
        let mut contents = tar::Archive::new(open_layer(archive)?);
        unpack_members(&mut contents, target, &[], false)
    }

    #[test]
    fn test_extract_layer_nonexistent_archive() {
        let target = std::env::temp_dir().join("cave-test-extract");
        std::fs::create_dir_all(&target).ok();
        let result = extract_layer(Path::new("/nonexistent/layer.tar.gz"), &target);
        assert!(result.is_err());
        match result.unwrap_err() {
            crate::error::CriError::Rootfs(msg) => assert!(msg.contains("cannot open layer")),
            e => panic!("wrong error: {:?}", e),
        }
    }

    #[test]
    fn test_extract_layer_corrupted_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("bad.tar.gz");
        std::fs::write(&archive, b"this is not a valid gzip archive").unwrap();
        let target = dir.path().join("extracted");
        std::fs::create_dir_all(&target).unwrap();
        let result = extract_layer(&archive, &target);
        assert!(result.is_err());
        match result.unwrap_err() {
            crate::error::CriError::Rootfs(_) => {}
            e => panic!("expected Rootfs error, got: {:?}", e),
        }
    }

    #[test]
    fn test_cleanup_rootfs_nonexistent_container() {
        // Should succeed if directory doesn't exist
        let (_dir, _store, container) = scene();
        assert!(cleanup_rootfs(&container).is_ok());
    }

    fn make_tar_gz(dir: &tempfile::TempDir, entries: &[(&str, &[u8])]) -> PathBuf {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        let archive_path = dir.path().join("layer.tar.gz");
        let file = std::fs::File::create(&archive_path).unwrap();
        let gz = GzEncoder::new(file, Compression::default());
        let mut tar = tar::Builder::new(gz);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, *data).unwrap();
        }
        tar.finish().unwrap();
        archive_path
    }

    #[test]
    fn test_extract_layer_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = make_tar_gz(&dir, &[("hello.txt", b"hello world")]);
        let target = dir.path().join("extracted");
        std::fs::create_dir_all(&target).unwrap();
        extract_layer(&archive, &target).unwrap();
        assert!(target.join("hello.txt").exists());
        assert_eq!(
            std::fs::read_to_string(target.join("hello.txt")).unwrap(),
            "hello world"
        );
    }

    /// A whiteout is for the layers below (layer.md, "Whiteouts"). It is
    /// noted, leaves its own layer alone, and is no file in it.
    #[test]
    fn extract_layer_notes_a_whiteout_for_the_layers_below() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        let archive = make_tar_gz(
            &dir,
            &[
                ("kept.txt", b"new"),
                (".wh.kept.txt", b""),
                (".wh.old.txt", b""),
            ],
        );
        let removals = extract_layer(&archive, &target).unwrap();
        assert_eq!(
            names_below(&target, &removals.whiteouts),
            ["kept.txt", "old.txt"]
        );
        assert_eq!(std::fs::read(target.join("kept.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
    }

    /// `paths`, relative to `dir`.
    fn names_below(dir: &Path, paths: &[PathBuf]) -> Vec<String> {
        let dir = dir.canonicalize().unwrap();
        paths
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().to_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn test_extract_layer_whiteout_missing_file_ok() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        std::fs::create_dir_all(&target).unwrap();
        let archive = make_tar_gz(&dir, &[(".wh.nonexistent.txt", b"")]);
        // Should not error even if target doesn't exist
        assert!(extract_layer(&archive, &target).is_ok());
    }

    #[test]
    fn extract_layer_notes_an_opaque_folder() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        let archive = make_tar_gz(&dir, &[(".wh..wh..opq", b""), ("sub/.wh..wh..opq", b"")]);
        let removals = extract_layer(&archive, &target).unwrap();
        assert_eq!(names_below(&target, &removals.opaque), ["", "sub"]);
        assert!(removals.whiteouts.is_empty());
        assert!(
            !target.join(".wh..wh..opq").exists(),
            "the marker is no file"
        );
    }

    #[test]
    fn test_extract_layer_whiteout_in_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        let archive = make_tar_gz(&dir, &[("subdir/.wh.old.txt", b"")]);
        let removals = extract_layer(&archive, &target).unwrap();
        assert_eq!(
            names_below(&target, &removals.whiteouts),
            ["subdir/old.txt"]
        );
        // What marks the whiteout needs a folder to be in.
        assert!(target.join("subdir").is_dir());
    }

    // ── containment: a layer must stay inside its layer directory ────────────
    //
    // These tests run the real `extract_layer` on archives built in memory.
    // The layer directory is `<tmp>/layer`; next to it `<tmp>/outside` holds
    // sentinel files and stands for the rest of the host. A layer that tries
    // to reach outside must be refused with an error that names the member,
    // and nothing outside the layer directory may be created, changed or
    // deleted. None of this needs privileges.

    /// The scratch tree of one test.
    struct Scratch {
        _tmp: tempfile::TempDir,
        /// The crafted archive is kept in a directory of its own.
        archives: tempfile::TempDir,
        /// `<tmp>`, with symlinks resolved.
        root: PathBuf,
        /// `<tmp>/layer`: the directory handed to `extract_layer`.
        layer: PathBuf,
        /// `<tmp>/outside`: `sentinel.txt` and `keep/inner.txt`.
        outside: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let layer = root.join("layer");
            let outside = root.join("outside");
            std::fs::create_dir(&layer).unwrap();
            std::fs::create_dir_all(outside.join("keep")).unwrap();
            std::fs::write(outside.join("sentinel.txt"), b"host data").unwrap();
            std::fs::write(outside.join("keep").join("inner.txt"), b"host data").unwrap();
            Scratch {
                _tmp: tmp,
                archives: tempfile::tempdir().unwrap(),
                root,
                layer,
                outside,
            }
        }

        /// Absolute path of an entry of the `outside` directory, as text.
        fn outside_path(&self, name: &str) -> String {
            self.outside.join(name).to_str().unwrap().to_string()
        }

        /// Everything in the scratch tree except the layer directory: path →
        /// kind, mode, link count and content. Equal snapshots before and
        /// after an extraction mean that nothing outside the layer directory
        /// was created, changed or deleted.
        fn snapshot_outside(&self) -> BTreeMap<PathBuf, String> {
            fn walk(dir: &Path, skip: &Path, seen: &mut BTreeMap<PathBuf, String>) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path == skip {
                        continue;
                    }
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    let state = if meta.file_type().is_symlink() {
                        format!("symlink to {:?}", std::fs::read_link(&path).unwrap())
                    } else if meta.is_dir() {
                        walk(&path, skip, seen);
                        format!("dir, mode {:o}", meta.mode())
                    } else {
                        format!(
                            "file, mode {:o}, {} link(s), content {:?}",
                            meta.mode(),
                            meta.nlink(),
                            String::from_utf8_lossy(&std::fs::read(&path).unwrap())
                        )
                    };
                    seen.insert(path, state);
                }
            }
            let mut seen = BTreeMap::new();
            let root_mode = std::fs::symlink_metadata(&self.root).unwrap().mode();
            seen.insert(self.root.clone(), format!("dir, mode {:o}", root_mode));
            walk(&self.root, &self.layer, &mut seen);
            seen
        }
    }

    /// One archive member. Its header bytes are filled in directly, because
    /// `tar::Builder::append_data` and `tar::Header::set_path` refuse some of
    /// the names these tests have to feed to `extract_layer`.
    struct RawMember<'a> {
        name: &'a str,
        kind: tar::EntryType,
        link: &'a str,
        mode: u32,
        data: &'a [u8],
    }

    fn file<'a>(name: &'a str, data: &'a [u8]) -> RawMember<'a> {
        RawMember {
            name,
            kind: tar::EntryType::Regular,
            link: "",
            mode: 0o644,
            data,
        }
    }

    fn dir(name: &str) -> RawMember<'_> {
        RawMember {
            name,
            kind: tar::EntryType::Directory,
            link: "",
            mode: 0o755,
            data: b"",
        }
    }

    fn symlink<'a>(name: &'a str, target: &'a str) -> RawMember<'a> {
        RawMember {
            name,
            kind: tar::EntryType::Symlink,
            link: target,
            mode: 0o777,
            data: b"",
        }
    }

    fn hard_link<'a>(name: &'a str, target: &'a str) -> RawMember<'a> {
        RawMember {
            name,
            kind: tar::EntryType::Link,
            link: target,
            mode: 0o644,
            data: b"",
        }
    }

    /// Write `members` as a gzipped tar archive, in the order given.
    fn raw_layer(scratch: &Scratch, members: &[RawMember<'_>]) -> PathBuf {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        let archive_path = scratch.archives.path().join("layer.tar.gz");
        let gz = GzEncoder::new(
            std::fs::File::create(&archive_path).unwrap(),
            Compression::default(),
        );
        let mut tar = tar::Builder::new(gz);
        for member in members {
            let mut header = tar::Header::new_ustar();
            {
                let raw = header.as_old_mut();
                assert!(
                    member.name.len() <= raw.name.len() && member.link.len() <= raw.linkname.len(),
                    "{:?} -> {:?} does not fit a plain tar header",
                    member.name,
                    member.link
                );
                raw.name[..member.name.len()].copy_from_slice(member.name.as_bytes());
                raw.linkname[..member.link.len()].copy_from_slice(member.link.as_bytes());
            }
            header.set_entry_type(member.kind);
            header.set_mode(member.mode);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(1_700_000_000);
            header.set_size(member.data.len() as u64);
            header.set_cksum();
            tar.append(&header, member.data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        archive_path
    }

    /// Extract `members` as one layer and assert that the layer is refused
    /// with an error naming `offender`, and that nothing outside the layer
    /// directory was created, changed or deleted. Returns the error text.
    fn assert_layer_rejected(
        scratch: &Scratch,
        members: &[RawMember<'_>],
        offender: &str,
    ) -> String {
        let archive = raw_layer(scratch, members);
        let before = scratch.snapshot_outside();
        let result = extract_layer(&archive, &scratch.layer);
        let after = scratch.snapshot_outside();
        assert_eq!(
            before, after,
            "extracting {offender:?} touched paths outside the layer directory \
             (extract_layer returned {result:?})"
        );
        match result {
            Err(CriError::Rootfs(msg)) => {
                assert!(
                    msg.contains(offender),
                    "the error does not name the member {offender:?}: {msg}"
                );
                msg
            }
            other => panic!("a layer with {offender:?} must be rejected, got {other:?}"),
        }
    }

    /// `assert_layer_rejected` for a member that would land outside the
    /// layer directory: the error also has to say so.
    fn assert_escape_rejected(scratch: &Scratch, members: &[RawMember<'_>], offender: &str) {
        let msg = assert_layer_rejected(scratch, members, offender);
        assert!(
            msg.contains("outside"),
            "the error for {offender:?} does not say that it leads outside: {msg}"
        );
    }

    #[test]
    fn extract_layer_rejects_parent_dir_members() {
        for name in [
            "../escaped.txt",
            "../outside/sentinel.txt",
            "sub/../../escaped.txt",
            "./../outside/keep/inner.txt",
        ] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"from the layer")], name);
        }
    }

    /// A directory member has no content to write, but it has a mode.
    #[test]
    fn extract_layer_rejects_parent_dir_directory_member() {
        let scratch = Scratch::new();
        let mut member = dir("..");
        member.mode = 0o700;
        assert_escape_rejected(&scratch, &[member], "..");
    }

    /// `..` is rejected as such, also where the name would resolve to a
    /// path inside the layer directory: member names are not normalised.
    #[test]
    fn extract_layer_rejects_parent_dir_component_that_stays_inside() {
        let scratch = Scratch::new();
        let name = "etc/../hostname";
        assert_layer_rejected(&scratch, &[file(name, b"cave\n")], name);
        assert!(!scratch.layer.join("hostname").exists());
    }

    #[test]
    fn extract_layer_rejects_absolute_members() {
        for target in ["sentinel.txt", "created.txt", "keep/created.txt"] {
            let scratch = Scratch::new();
            let name = scratch.outside_path(target);
            assert_escape_rejected(&scratch, &[file(&name, b"from the layer")], &name);
        }
        let scratch = Scratch::new();
        let name = scratch.outside_path("keep");
        let mut member = dir(&name);
        member.mode = 0o700;
        assert_escape_rejected(&scratch, &[member], &name);
    }

    /// A symlink member may point anywhere: it is data. What must not happen
    /// is that a later member is created by following it out of the layer.
    #[test]
    fn extract_layer_rejects_write_through_symlink_pointing_outside() {
        for relative_target in [false, true] {
            for (through, is_dir) in [
                ("escape/planted.txt", false),
                ("escape/sentinel.txt", false),
                ("escape/sub/deeper/planted.txt", false),
                ("escape/newdir", true),
                ("escape/keep", true),
            ] {
                let scratch = Scratch::new();
                let absolute = scratch.outside_path("");
                let target = if relative_target {
                    "../outside"
                } else {
                    absolute.as_str()
                };
                let mut second = if is_dir {
                    dir(through)
                } else {
                    file(through, b"from the layer")
                };
                if is_dir {
                    second.mode = 0o700;
                }
                assert_escape_rejected(&scratch, &[symlink("escape", target), second], through);
            }
        }
    }

    #[test]
    fn extract_layer_rejects_hard_link_to_target_outside() {
        // Absolute link name.
        let scratch = Scratch::new();
        let target = scratch.outside_path("sentinel.txt");
        assert_escape_rejected(&scratch, &[hard_link("stolen", &target)], "stolen");
        assert!(std::fs::symlink_metadata(scratch.layer.join("stolen")).is_err());

        // Link name that climbs out of the layer directory.
        let scratch = Scratch::new();
        assert_escape_rejected(
            &scratch,
            &[hard_link("sub/stolen", "../outside/sentinel.txt")],
            "sub/stolen",
        );
        assert!(std::fs::symlink_metadata(scratch.layer.join("sub/stolen")).is_err());

        // Link name that is a symlink inside the layer, pointing outside.
        let scratch = Scratch::new();
        let target = scratch.outside_path("sentinel.txt");
        assert_escape_rejected(
            &scratch,
            &[symlink("peek", &target), hard_link("stolen", "peek")],
            "stolen",
        );
        assert!(std::fs::symlink_metadata(scratch.layer.join("stolen")).is_err());
    }

    #[test]
    fn extract_layer_rejects_whiteout_with_escaping_path() {
        for name in [
            "../outside/.wh.sentinel.txt",
            "../outside/.wh.keep",
            "../.wh.outside",
            "sub/../../outside/keep/.wh.inner.txt",
        ] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"")], name);
        }
        for name in [".wh.sentinel.txt", ".wh.keep"] {
            let scratch = Scratch::new();
            let name = scratch.outside_path(name);
            assert_escape_rejected(&scratch, &[file(&name, b"")], &name);
        }
    }

    /// The name after `.wh.` has to be one entry of the whiteout's own
    /// directory. `.wh...` would name the parent of the layer directory.
    #[test]
    fn extract_layer_rejects_whiteout_naming_the_parent_directory() {
        let scratch = Scratch::new();
        assert_escape_rejected(&scratch, &[file(".wh...", b"")], ".wh...");
    }

    /// `.wh.` and `.wh..` name the directory the whiteout itself is in.
    #[test]
    fn extract_layer_rejects_whiteout_naming_its_own_directory() {
        for name in [".wh.", ".wh..", "etc/.wh.", "etc/.wh.."] {
            let scratch = Scratch::new();
            std::fs::create_dir(scratch.layer.join("etc")).unwrap();
            std::fs::write(scratch.layer.join("etc/hostname"), b"cave\n").unwrap();
            let msg = assert_layer_rejected(&scratch, &[file(name, b"")], name);
            assert!(msg.contains("whiteout"), "unexpected error: {msg}");
            assert_eq!(
                std::fs::read(scratch.layer.join("etc/hostname")).unwrap(),
                b"cave\n",
                "{name:?} removed the contents of the layer directory"
            );
        }
    }

    #[test]
    fn extract_layer_rejects_opaque_marker_in_escaping_directory() {
        for name in [
            "../.wh..wh..opq",
            "../outside/.wh..wh..opq",
            "../outside/keep/.wh..wh..opq",
            "../created/deeper/.wh..wh..opq",
        ] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"")], name);
        }
        for name in [".wh..wh..opq", "created/.wh..wh..opq"] {
            let scratch = Scratch::new();
            let name = scratch.outside_path(name);
            assert_escape_rejected(&scratch, &[file(&name, b"")], &name);
        }
    }

    #[test]
    fn extract_layer_rejects_whiteout_reached_through_symlinked_directory() {
        for relative_target in [false, true] {
            for through in [
                "escape/.wh.sentinel.txt",
                "escape/.wh.keep",
                "escape/keep/.wh.inner.txt",
                "escape/.wh..wh..opq",
                "escape/keep/.wh..wh..opq",
                "escape/created/.wh..wh..opq",
            ] {
                let scratch = Scratch::new();
                let absolute = scratch.outside_path("");
                let target = if relative_target {
                    "../outside"
                } else {
                    absolute.as_str()
                };
                assert_escape_rejected(
                    &scratch,
                    &[symlink("escape", target), file(through, b"")],
                    through,
                );
            }
        }
    }

    /// The opaque marker is a new, empty file: an entry that already has
    /// its name is not written through.
    #[test]
    fn extract_layer_opaque_marker_does_not_write_through_an_existing_symlink() {
        let scratch = Scratch::new();
        std::os::unix::fs::symlink(
            scratch.outside.join("sentinel.txt"),
            scratch.layer.join(".wh..wh..opq"),
        )
        .unwrap();
        let archive = raw_layer(&scratch, &[file(".wh..wh..opq", b"")]);
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
    }

    /// A whiteout names an entry. If that entry is a symlink, the link is
    /// meant and not what it points to.
    #[test]
    fn extract_layer_whiteout_of_a_symlink_names_the_link_not_its_target() {
        let scratch = Scratch::new();
        let outside_dir = scratch.outside_path("keep");
        let outside_file = scratch.outside_path("sentinel.txt");
        let archive = raw_layer(
            &scratch,
            &[
                symlink("to-dir", &outside_dir),
                symlink("to-file", &outside_file),
                file(".wh.to-dir", b""),
                file(".wh.to-file", b""),
            ],
        );
        let before = scratch.snapshot_outside();

        let removals = extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        assert_eq!(
            names_below(&scratch.layer, &removals.whiteouts),
            ["to-dir", "to-file"]
        );
    }

    /// A regular member whose name is taken by a symlink replaces the link.
    #[test]
    fn extract_layer_file_member_replaces_a_symlink_instead_of_writing_through_it() {
        let scratch = Scratch::new();
        let outside_file = scratch.outside_path("sentinel.txt");
        let archive = raw_layer(
            &scratch,
            &[
                symlink("motd", &outside_file),
                file("motd", b"from the layer"),
            ],
        );
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        let motd = scratch.layer.join("motd");
        assert!(std::fs::symlink_metadata(&motd).unwrap().is_file());
        assert_eq!(std::fs::read(&motd).unwrap(), b"from the layer");
    }

    // ── legitimate layers keep extracting ─────────────────────────────────────

    #[test]
    fn extract_layer_keeps_legitimate_members_working() {
        let scratch = Scratch::new();
        let archive = raw_layer(
            &scratch,
            &[
                dir("./"),
                dir("etc/"),
                file("etc/hostname", b"cave\n"),
                // Parent directories that have no member of their own.
                file("usr/lib/libx.so", b"x"),
                file("./opt/tool", b"tool"),
                // Symlinks are stored as they are, wherever they point.
                symlink("etc/alias", "hostname"),
                symlink("etc/mtab", "/proc/mounts"),
                symlink("up", "../outside"),
                // A member reached through a symlink that stays inside.
                symlink("lib", "usr/lib"),
                file("lib/liby.so", b"y"),
            ],
        );
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        let layer = &scratch.layer;
        assert!(layer.join("etc").is_dir());
        assert_eq!(
            std::fs::read(layer.join("etc/hostname")).unwrap(),
            b"cave\n"
        );
        assert_eq!(std::fs::read(layer.join("usr/lib/libx.so")).unwrap(), b"x");
        assert_eq!(std::fs::read(layer.join("opt/tool")).unwrap(), b"tool");
        assert_eq!(
            std::fs::read_link(layer.join("etc/alias")).unwrap(),
            Path::new("hostname")
        );
        assert_eq!(std::fs::read(layer.join("etc/alias")).unwrap(), b"cave\n");
        assert_eq!(
            std::fs::read_link(layer.join("etc/mtab")).unwrap(),
            Path::new("/proc/mounts")
        );
        assert_eq!(
            std::fs::read_link(layer.join("up")).unwrap(),
            Path::new("../outside")
        );
        assert_eq!(
            std::fs::read_link(layer.join("lib")).unwrap(),
            Path::new("usr/lib")
        );
        assert_eq!(std::fs::read(layer.join("usr/lib/liby.so")).unwrap(), b"y");
    }

    /// The link name of a hard link member is a path in the layer, not a
    /// path relative to the working directory of the process.
    #[test]
    fn extract_layer_hard_link_inside_the_layer() {
        let scratch = Scratch::new();
        let archive = raw_layer(
            &scratch,
            &[
                file("bin/busybox", b"applet"),
                hard_link("bin/sh", "bin/busybox"),
                hard_link("sbin/init", "./bin/busybox"),
            ],
        );
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        let original = std::fs::metadata(scratch.layer.join("bin/busybox")).unwrap();
        for link in ["bin/sh", "sbin/init"] {
            let linked = std::fs::metadata(scratch.layer.join(link)).unwrap();
            assert_eq!(linked.ino(), original.ino(), "{link} is not a hard link");
        }
        assert_eq!(original.nlink(), 3);
    }

    #[test]
    fn extract_layer_notes_whiteouts_with_their_resolved_folder() {
        let scratch = Scratch::new();
        let layer = &scratch.layer;
        let archive = raw_layer(
            &scratch,
            &[
                file("etc/.wh.old.conf", b""),
                file("./var/.wh.cache", b""),
                // The folder of an opaque marker is created if needed.
                file("srv/data/.wh..wh..opq", b""),
                file("etc/.wh..wh..opq", b""),
                // A folder reached through a symlink that stays inside.
                dir("usr/lib"),
                symlink("lib", "usr/lib"),
                file("lib/.wh.old.so", b""),
            ],
        );
        let before = scratch.snapshot_outside();

        let removals = extract_layer(&archive, layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        assert_eq!(
            names_below(layer, &removals.whiteouts),
            ["etc/old.conf", "var/cache", "usr/lib/old.so"]
        );
        assert_eq!(names_below(layer, &removals.opaque), ["srv/data", "etc"]);
        for folder in ["etc", "var", "srv/data", "usr/lib"] {
            assert_eq!(std::fs::read_dir(layer.join(folder)).unwrap().count(), 0);
        }
    }

    /// Fifos and devices are not files with their name, as `tar` makes them.
    #[test]
    fn extract_layer_makes_a_fifo() {
        use std::os::unix::fs::FileTypeExt;
        let scratch = Scratch::new();
        let mut pipe = file("run/pipe", b"");
        pipe.kind = tar::EntryType::Fifo;
        pipe.mode = 0o620;
        extract_layer(&raw_layer(&scratch, &[pipe]), &scratch.layer).unwrap();
        let meta = std::fs::symlink_metadata(scratch.layer.join("run/pipe")).unwrap();
        assert!(meta.file_type().is_fifo());
        assert_eq!(meta.mode() & 0o7777, 0o620);
    }

    /// "In all other cases, the implementation MUST do the semantic
    /// equivalent of … removing the file path … recreating the file path"
    /// (layer.md, "Changeset over existing files").
    #[test]
    fn extract_layer_a_later_member_replaces_an_earlier_one_of_another_kind() {
        let scratch = Scratch::new();
        let archive = raw_layer(
            &scratch,
            &[
                file("was-file", b"x"),
                dir("was-file"),
                file("was-file/inside", b"y"),
                dir("was-dir"),
                file("was-dir/gone", b"z"),
                file("was-dir", b"file now"),
                file("source", b"s"),
                file("was-other", b"o"),
                hard_link("was-other", "source"),
            ],
        );
        extract_layer(&archive, &scratch.layer).unwrap();
        let read = |name: &str| std::fs::read(scratch.layer.join(name)).unwrap();
        assert_eq!(read("was-file/inside"), b"y");
        assert_eq!(read("was-dir"), b"file now");
        assert_eq!(read("was-other"), b"s");
    }

    // ── overlay mount arguments (Linux) ───────────────────────────────────────
    //
    // The mount itself needs CAP_SYS_ADMIN; what is passed to it is computed
    // by two pure functions that are tested here.

    /// overlayfs stacks `lowerdir=a:b:c` with `a` on top. Image layers are
    /// listed base first, so the last layer has to come first.
    #[test]
    fn overlay_lower_dirs_lists_the_layers_topmost_first() {
        let layers = ["base", "middle", "top"].map(|name| UnpackedLayer {
            folder: name.into(),
            hides_lower: false,
        });
        assert_eq!(
            overlay_lower_dirs(&layers),
            ["top", "middle", "base"].map(PathBuf::from)
        );
        assert!(overlay_lower_dirs(&[]).is_empty());
    }

    /// The top folder of an overlay shows all layers, whatever they say. So
    /// a layer that hides those below ends the list.
    #[test]
    fn overlay_lower_dirs_ends_at_a_layer_that_hides_those_below() {
        let layers = [("base", false), ("middle", true), ("top", false)].map(|(name, hides)| {
            UnpackedLayer {
                folder: name.into(),
                hides_lower: hides,
            }
        });
        assert_eq!(
            overlay_lower_dirs(&layers),
            ["top", "middle"].map(PathBuf::from)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn overlay_options_name_the_lower_upper_and_work_directories() {
        let lower = [PathBuf::from("/c/layer_1"), PathBuf::from("/c/layer_0")];

        let opts = overlay_options(&lower, Path::new("/c/upper"), Path::new("/c/work"));

        assert_eq!(
            opts,
            "lowerdir=/c/layer_1:/c/layer_0,upperdir=/c/upper,workdir=/c/work"
        );
    }

    #[test]
    fn test_cleanup_rootfs_removes_created_dir() {
        let (_dir, _store, container) = scene();
        std::fs::create_dir_all(container.join("merged")).unwrap();
        cleanup_rootfs(&container).unwrap();
        assert!(!container.exists());
        assert!(container.parent().unwrap().exists());
    }
}
