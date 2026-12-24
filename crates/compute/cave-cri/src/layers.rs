// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The unpacked layers of all images.
//!
//! A layer is unpacked once and then shared by every container whose image
//! has it: overlayfs reads it and never writes to it. The folder of a layer
//! is `<root>/layers/sha256/<chain id>/fs`. The chain id (image-spec,
//! config.md, "Layer ChainID") stands for a layer together with those below
//! it, because what is unpacked depends on both: a folder that a layer
//! changes something in without listing it has the owner and mode of the
//! layers below.
//!
//! A layer is unpacked next to its place and moved there when it is
//! complete, has the digest the image gives for it, and is on the disk. So a
//! folder under a chain id is always a whole layer, also after a power cut.
//!
//! `<root>/l` has a short name for every layer. mount(2) takes one page of
//! options, and the whole paths of some forty layers would fill it.

use crate::content::digest::{Digest, DigestAlgorithm};
use crate::error::{CriError, CriResult};
use crate::files::Folder;
use crate::models::{OciImage, OciLayer};
use crate::paths::private_dir;
use crate::rootfs::{overlay_lower_dirs, unpack_layer};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Next to the folder `fs` of a layer that hides everything below it.
const HIDES_LOWER: &str = "hides-lower";
/// How a layer is called while it is being unpacked.
const UNFINISHED: &str = ".new-";

/// One unpacked layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpackedLayer {
    /// The short name of its folder.
    pub folder: PathBuf,
    /// Nothing of the layers below is to be seen, not even at the top.
    pub hides_lower: bool,
}

/// The name of a layer together with the ones below it (image-spec,
/// config.md, "Layer ChainID").
fn chain_id(below: Option<&Digest>, diff_id: &Digest) -> Digest {
    match below {
        None => diff_id.clone(),
        Some(below) => {
            let both = format!("{below} {diff_id}");
            Digest::compute(DigestAlgorithm::Sha256, both.as_bytes())
        }
    }
}

/// The unpacked layers below one folder.
#[derive(Debug)]
pub struct LayerStore {
    layers: PathBuf,
    names: PathBuf,
    /// Held while something is unpacked, so that two containers of a new
    /// image do not both do it.
    unpacking: Mutex<()>,
}

impl LayerStore {
    /// The store in `root`. Nothing is created yet.
    pub fn new(root: PathBuf) -> Self {
        Self {
            layers: root.join("layers"),
            names: root.join("l"),
            unpacking: Mutex::new(()),
        }
    }

    /// The layers of `image`, base first. What is not there yet is unpacked
    /// from the blobs of the image, which needs root.
    pub fn prepare(&self, image: &OciImage) -> CriResult<Vec<UnpackedLayer>> {
        let diff_ids = &image.config.diff_ids;
        if diff_ids.len() != image.layers.len() {
            return Err(CriError::Rootfs(format!(
                "the image {} has {} layers and {} diff_ids",
                image.reference,
                image.layers.len(),
                diff_ids.len()
            )));
        }
        let mut ready: Vec<UnpackedLayer> = Vec::new();
        let mut below: Option<Digest> = None;
        for (layer, diff_id) in image.layers.iter().zip(diff_ids) {
            let diff_id = Digest::parse(diff_id)
                .map_err(|e| CriError::Rootfs(format!("invalid diff_id {diff_id:?}: {e}")))?;
            let id = chain_id(below.as_ref(), &diff_id);
            ready.push(self.layer(&id, &diff_id, layer, &ready)?);
            below = Some(id);
        }
        Ok(ready)
    }

    fn layer(
        &self,
        id: &Digest,
        diff_id: &Digest,
        layer: &OciLayer,
        below: &[UnpackedLayer],
    ) -> CriResult<UnpackedLayer> {
        let place = self.layers.join(id.algorithm().as_str()).join(id.hex());
        if !place.exists() {
            let _only_one = self
                .unpacking
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !place.exists() {
                self.unpack(&place, diff_id, layer, below)?;
            }
        }
        Ok(UnpackedLayer {
            folder: self.short_name(id)?,
            hides_lower: place.join(HIDES_LOWER).exists(),
        })
    }

    fn unpack(
        &self,
        place: &Path,
        diff_id: &Digest,
        layer: &OciLayer,
        below: &[UnpackedLayer],
    ) -> CriResult<()> {
        let blob = layer.local_path.as_ref().ok_or_else(|| {
            CriError::Rootfs(format!("the layer {} has not been pulled", layer.digest))
        })?;
        private_dir(&self.layers)?;
        let new = self
            .layers
            .join(format!("{UNFINISHED}{}", uuid::Uuid::new_v4().simple()));
        // Topmost first, as overlayfs would look for a folder.
        let lower = overlay_lower_dirs(below);
        let failed = |e: &dyn Display| CriError::Rootfs(format!("layer {}: {e}", layer.digest));
        let done = (|| {
            // From before the first file on: what cannot be written since it
            // was opened is an error of `flush_disk`.
            let disk = Folder::open(&self.layers)?;
            private_dir(&new)?;
            let hides_lower =
                unpack_layer(blob, &new.join("fs"), &lower, diff_id).map_err(|e| failed(&e))?;
            if hides_lower {
                std::fs::write(new.join(HIDES_LOWER), b"")?;
            }
            let names = place.parent().unwrap_or(&self.layers);
            private_dir(names)?;
            // Whatever has a name counts as a whole layer, and names can be
            // on the disk long before the files: it is enough that another
            // program flushes a file of its own. containerd makes this call
            // at the same point if it is configured to (`doSyncFs` in
            // core/diff/apply/apply_linux.go, v2.4.4).
            disk.flush_disk()
                .map_err(|e| failed(&format_args!("it cannot be written to the disk: {e}")))?;
            std::fs::rename(&new, place)?;
            Folder::open(names)?
                .flush_names()
                .map_err(|e| failed(&format_args!("its name cannot be written to the disk: {e}")))
        })();
        done.map_err(|e| {
            let e = self.with_missing_inodes(e);
            std::fs::remove_dir_all(&new).ok();
            e
        })
    }

    /// The error of a layer that is still where it was unpacked. A disk
    /// without inodes says that it is full, while it has room for bytes; and
    /// nobody can see later that they were all taken, because those of the
    /// layer are free again.
    fn with_missing_inodes(&self, e: CriError) -> CriError {
        let is_full = std::io::Error::from(nix::errno::Errno::ENOSPC).to_string();
        let taken = match rustix::fs::statvfs(&self.layers) {
            Ok(disk) if disk.f_favail == 0 => disk.f_files,
            _ => 0,
        };
        let why = match e {
            // Some file systems do not count them, and have 0 of 0.
            e if taken == 0 || !e.to_string().contains(&is_full) => return e,
            CriError::Rootfs(why) => why,
            e => e.to_string(),
        };
        CriError::Rootfs(format!(
            "{why}: all {taken} inodes of the disk are taken, and every file needs one"
        ))
    }

    /// The short name of the layer `id`: a link with as many digits of the
    /// id as it takes to be the only one.
    fn short_name(&self, id: &Digest) -> CriResult<PathBuf> {
        let target = Path::new("../layers")
            .join(id.algorithm().as_str())
            .join(id.hex())
            .join("fs");
        private_dir(&self.names)?;
        for digits in [12, 24, id.hex().len()] {
            let name = self.names.join(&id.hex()[..digits]);
            match std::os::unix::fs::symlink(&target, &name) {
                Ok(()) => return Ok(name),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if std::fs::read_link(&name).is_ok_and(|there| there == target) {
                        return Ok(name);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(CriError::Rootfs(format!(
            "{} is taken by something else than the layer {id}",
            self.names.join(id.hex()).display()
        )))
    }

    /// Remove every layer that no image in `images` needs and whose short
    /// name is not in `used`. Nobody may prepare an image meanwhile.
    pub fn remove_except(&self, images: &[OciImage], used: &[PathBuf]) -> CriResult<()> {
        let mut kept: Vec<PathBuf> = Vec::new();
        for image in images {
            let mut below: Option<Digest> = None;
            for diff_id in &image.config.diff_ids {
                let diff_id = Digest::parse(diff_id)
                    .map_err(|e| CriError::Rootfs(format!("invalid diff_id {diff_id:?}: {e}")))?;
                let id = chain_id(below.as_ref(), &diff_id);
                kept.push(self.layers.join(id.algorithm().as_str()).join(id.hex()));
                below = Some(id);
            }
        }
        let place_of = |name: &Path| {
            let target = std::fs::read_link(name).ok()?;
            // `../layers/<algorithm>/<id>/fs`
            let below = target.strip_prefix("../layers").ok()?.parent()?;
            Some(self.layers.join(below))
        };
        kept.extend(used.iter().filter_map(|name| place_of(name)));
        let entries = |dir: &Path| -> CriResult<Vec<PathBuf>> {
            match std::fs::read_dir(dir) {
                Ok(found) => Ok(found
                    .map(|e| Ok(e?.path()))
                    .collect::<std::io::Result<_>>()?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
                Err(e) => Err(e.into()),
            }
        };
        // The short names first: one without its layer would be taken.
        for name in entries(&self.names)? {
            if place_of(&name).is_none_or(|place| !kept.contains(&place)) {
                std::fs::remove_file(&name)?;
            }
        }
        for algorithm in ["sha256", "sha512"] {
            for place in entries(&self.layers.join(algorithm))? {
                if !kept.contains(&place) {
                    // Half a layer must not look like a whole one.
                    let new = format!("{UNFINISHED}{}", uuid::Uuid::new_v4().simple());
                    let new = self.layers.join(new);
                    std::fs::rename(&place, &new)?;
                    std::fs::remove_dir_all(&new)?;
                }
            }
        }
        Ok(())
    }

    /// Remove what an unpacking that was cut short left behind. Nothing may
    /// be unpacked at the same time.
    pub fn remove_unfinished(&self) -> CriResult<()> {
        let Ok(entries) = std::fs::read_dir(&self.layers) else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(UNFINISHED) {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }
}
