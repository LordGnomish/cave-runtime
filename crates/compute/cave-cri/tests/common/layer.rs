// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Layers and images for the tests, put together in memory.

use cave_cri::models::{ImageConfig, OciImage, OciLayer};
use sha2::{Digest as _, Sha256};
use std::io::Write;
use std::path::Path;

/// `sha256:<hex>` of `data`.
pub fn sha256(data: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(data)))
}

/// One layer as a tar archive that is not compressed.
pub struct Layer {
    archive: tar::Builder<Vec<u8>>,
    /// The time of the entries that are added.
    time: u64,
}

impl Layer {
    pub fn new() -> Self {
        Self {
            archive: tar::Builder::new(Vec::new()),
            time: 1_700_000_000,
        }
    }

    /// The entries that are added from now on have this time.
    pub fn at(self, time: u64) -> Self {
        Self { time, ..self }
    }

    /// Add an entry as it is given here: owner, mode, extended attributes.
    #[allow(clippy::too_many_arguments)]
    pub fn entry(
        mut self,
        name: &str,
        kind: tar::EntryType,
        mode: u32,
        owner: (u64, u64),
        content: &[u8],
        link: Option<&str>,
        xattrs: &[(&str, &[u8])],
    ) -> Self {
        if !xattrs.is_empty() {
            let keys: Vec<String> = xattrs
                .iter()
                .map(|(key, _)| format!("SCHILY.xattr.{key}"))
                .collect();
            let pairs = keys
                .iter()
                .zip(xattrs)
                .map(|(key, (_, v))| (key.as_str(), *v));
            self.archive.append_pax_extensions(pairs).unwrap();
        }
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_uid(owner.0);
        header.set_gid(owner.1);
        header.set_mtime(self.time);
        header.set_size(content.len() as u64);
        if matches!(kind, tar::EntryType::Char | tar::EntryType::Block) {
            // `link` is `major:minor` for a device.
            let (major, minor) = link.unwrap().split_once(':').unwrap();
            header.set_device_major(major.parse().unwrap()).unwrap();
            header.set_device_minor(minor.parse().unwrap()).unwrap();
        } else if let Some(link) = link {
            header.set_link_name(link).unwrap();
        }
        self.archive
            .append_data(&mut header, name, content)
            .unwrap();
        self
    }

    pub fn file(self, name: &str, content: &[u8]) -> Self {
        self.entry(
            name,
            tar::EntryType::Regular,
            0o644,
            (0, 0),
            content,
            None,
            &[],
        )
    }

    pub fn program(self, name: &str, content: &[u8]) -> Self {
        self.entry(
            name,
            tar::EntryType::Regular,
            0o755,
            (0, 0),
            content,
            None,
            &[],
        )
    }

    pub fn dir(self, name: &str, mode: u32) -> Self {
        self.entry(
            name,
            tar::EntryType::Directory,
            mode,
            (0, 0),
            b"",
            None,
            &[],
        )
    }

    pub fn symlink(self, name: &str, target: &str) -> Self {
        self.entry(
            name,
            tar::EntryType::Symlink,
            0o777,
            (0, 0),
            b"",
            Some(target),
            &[],
        )
    }

    /// An entry whose name and link name are in the archive as they are
    /// given: `tar` leaves out a `/` at the start. It can also be one that
    /// `tar` makes by itself, such as a long name.
    pub fn named(
        self,
        name: &str,
        kind: tar::EntryType,
        mode: u32,
        data: &[u8],
        link: &str,
    ) -> Self {
        let mut header = tar::Header::new_ustar();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(self.time);
        header.set_size(data.len() as u64);
        header.set_cksum();
        self.header(&header, data)
    }

    pub fn file_named(self, name: &str, content: &[u8]) -> Self {
        self.named(name, tar::EntryType::Regular, 0o644, content, "")
    }

    pub fn dir_named(self, name: &str, mode: u32) -> Self {
        self.named(name, tar::EntryType::Directory, mode, b"", "")
    }

    pub fn link_named(self, name: &str, target: &str) -> Self {
        self.named(name, tar::EntryType::Link, 0o644, b"", target)
    }

    /// A header as it is, and what follows it.
    pub fn header(mut self, header: &tar::Header, data: &[u8]) -> Self {
        self.archive.append(header, data).unwrap();
        self
    }

    /// The archive.
    pub fn tar(self) -> Vec<u8> {
        self.archive.into_inner().unwrap()
    }
}

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// An image whose layers are the archives in `layers`, base first: pairs of
/// the archive and the form in which it is stored. The blobs are written
/// to `dir`.
pub fn image_from(dir: &Path, layers: &[(Vec<u8>, Vec<u8>)], config: ImageConfig) -> OciImage {
    let blobs = dir.join("blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    let mut image = OciImage {
        reference: "test.example/image:v1".into(),
        digest: sha256(format!("{config:?}{}", layers.len()).as_bytes()),
        manifest_digest: None,
        layers: vec![],
        config,
        size_bytes: 0,
        pulled_at: chrono::Utc::now(),
    };
    image.config.diff_ids = layers.iter().map(|(tar, _)| sha256(tar)).collect();
    for (_, stored) in layers {
        let digest = sha256(stored);
        let path = blobs.join(digest.replace(':', "_"));
        std::fs::write(&path, stored).unwrap();
        image.layers.push(OciLayer {
            digest,
            size: stored.len() as u64,
            media_type: "application/vnd.oci.image.layer.v1.tar+gzip".into(),
            local_path: Some(path),
        });
        image.size_bytes += stored.len() as u64;
    }
    image
}

/// [`image_from`] with layers that are stored with gzip.
pub fn image_of(dir: &Path, layers: Vec<Layer>, config: ImageConfig) -> OciImage {
    let layers: Vec<(Vec<u8>, Vec<u8>)> = layers
        .into_iter()
        .map(|layer| {
            let tar = layer.tar();
            let stored = gzip(&tar);
            (tar, stored)
        })
        .collect();
    image_from(dir, &layers, config)
}
