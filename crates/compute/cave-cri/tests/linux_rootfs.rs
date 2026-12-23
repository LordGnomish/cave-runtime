// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Linux code paths of `cave_cri::rootfs`, exercised without privileges.
//!
//! mount(2) needs `CAP_SYS_ADMIN`, so an overlay mount cannot be part of a
//! test that has to pass on an unprivileged runner; `tests/layers.rs` has
//! those. What can be tested without is everything around it: an image that
//! gives overlayfs nothing to stack must not reach mount(2) at all, and
//! cleanup must cope with a rootfs that was never mounted.
//!
//! overlayfs needs at least one lower directory: mount(2) fails with
//! `EINVAL` for an empty `lowerdir=` (the kernel logs "overlayfs: missing
//! 'lowerdir'").

#![cfg(target_os = "linux")]

use cave_cri::error::CriError;
use cave_cri::layers::LayerStore;
use cave_cri::models::{ImageConfig, OciImage, OciLayer};
use cave_cri::rootfs::{assemble_rootfs, cleanup_rootfs};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Run `test` with a fresh state folder and a store for layers in it.
fn with_state_root(test: impl FnOnce(&Path, &LayerStore)) {
    let root = tempfile::tempdir().unwrap();
    test(root.path(), &LayerStore::new(root.path().to_path_buf()));
}

fn image(layers: Vec<OciLayer>) -> OciImage {
    OciImage {
        reference: "linux-rootfs-test:latest".into(),
        digest: "sha256:test".into(),
        manifest_digest: None,
        config: ImageConfig {
            diff_ids: vec![format!("sha256:{}", "a".repeat(64)); layers.len()],
            ..Default::default()
        },
        layers,
        size_bytes: 0,
        pulled_at: chrono::Utc::now(),
    }
}

/// A mount point sits on a different device than its parent directory.
fn is_mount_point(dir: &Path) -> bool {
    let own = std::fs::metadata(dir).unwrap().dev();
    let parent = std::fs::metadata(dir.parent().unwrap()).unwrap().dev();
    own != parent
}

#[test]
fn an_image_without_layers_gets_a_plain_directory_as_rootfs() {
    with_state_root(|root, layers| {
        let container_dir = root.join("containers").join("ctr-empty");

        let rootfs = assemble_rootfs(&image(vec![]), layers, &container_dir).unwrap();

        assert_eq!(rootfs, container_dir.join("merged"));
        assert!(rootfs.is_dir());
        assert!(container_dir.join("upper").is_dir());
        assert!(container_dir.join("work").is_dir());
        assert!(
            !is_mount_point(&rootfs),
            "there is nothing to stack, so nothing may be mounted"
        );
        assert_eq!(std::fs::read_dir(&rootfs).unwrap().count(), 0);
    });
}

/// A layer without a local blob is an error. Without it the container would
/// see another file system than the one of its image.
#[test]
fn a_layer_without_local_content_is_an_error() {
    with_state_root(|root, layers| {
        let not_downloaded = OciLayer {
            digest: "sha256:abc".into(),
            size: 100,
            media_type: "application/vnd.oci.image.layer.v1.tar+gzip".into(),
            local_path: None,
        };
        let container_dir = root.join("containers").join("ctr-no-blob");

        let result = assemble_rootfs(&image(vec![not_downloaded]), layers, &container_dir);

        match result {
            Err(CriError::Rootfs(why)) => assert!(why.contains("sha256:abc"), "{why}"),
            other => panic!("expected an error, got {other:?}"),
        }
    });
}

/// For a rootfs that was never mounted umount(2) fails (`EINVAL` as root,
/// `EPERM` otherwise); that must not get in the way of the delete.
#[test]
fn cleanup_removes_a_rootfs_that_was_never_mounted() {
    with_state_root(|root, layers| {
        let container_dir = root.join("containers").join("ctr-cleanup");
        let rootfs = assemble_rootfs(&image(vec![]), layers, &container_dir).unwrap();
        std::fs::write(rootfs.join("written-by-the-container"), b"data").unwrap();
        assert!(container_dir.is_dir());

        cleanup_rootfs(&container_dir).unwrap();

        assert!(!container_dir.exists());
        assert!(
            root.join("containers").is_dir(),
            "only this container's directory is removed"
        );
    });
}
