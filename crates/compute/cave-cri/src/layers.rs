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
//! complete and has the digest the image gives for it. So a folder under a
//! chain id is always a whole layer.
//!
//! `<root>/l` has a short name for every layer. mount(2) takes one page of
//! options, and the whole paths of some forty layers would fill it.

use crate::content::digest::{Digest, DigestAlgorithm};
use crate::error::{CriError, CriResult};
use crate::models::{OciImage, OciLayer};
use crate::paths::private_dir;
use crate::rootfs::unpack_layer;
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
        let mut chain_id: Option<Digest> = None;
        for (layer, diff_id) in image.layers.iter().zip(diff_ids) {
            let diff_id = Digest::parse(diff_id)
                .map_err(|e| CriError::Rootfs(format!("invalid diff_id {diff_id:?}: {e}")))?;
            let id = match &chain_id {
                None => diff_id.clone(),
                Some(below) => {
                    let both = format!("{below} {diff_id}");
                    Digest::compute(DigestAlgorithm::Sha256, both.as_bytes())
                }
            };
            ready.push(self.layer(&id, &diff_id, layer, &ready)?);
            chain_id = Some(id);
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
        let lower: Vec<PathBuf> = below.iter().rev().map(|l| l.folder.clone()).collect();
        let done = (|| {
            private_dir(&new)?;
            let hides_lower = unpack_layer(blob, &new.join("fs"), &lower, diff_id)
                .map_err(|e| CriError::Rootfs(format!("layer {}: {e}", layer.digest)))?;
            if hides_lower {
                std::fs::write(new.join(HIDES_LOWER), b"")?;
            }
            private_dir(place.parent().unwrap_or(&self.layers))?;
            std::fs::rename(&new, place)?;
            Ok(())
        })();
        if done.is_err() {
            std::fs::remove_dir_all(&new).ok();
        }
        done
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
