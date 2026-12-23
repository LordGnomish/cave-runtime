// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is secret in the folder of a cluster, and that nobody but its owner
//! reads it.
//!
//! The files are written with [`cave_auth::private_file`], so they are closed
//! from the moment they exist. The stores of etcd and of the apiserver have
//! secrets in them, too; for them, and for whatever comes later, the folder
//! itself is closed.

use anyhow::{Context, Result};
use cave_auth::private_file;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The file with the tokens for new nodes.
pub const TOKENS: &str = "bootstrap-tokens.json";

/// Makes `folder` if it is missing, and takes it and what is secret in it away
/// from other users. Returns what was open, as it is called in the folder; the
/// folder itself is `.`.
pub fn close(folder: &Path) -> Result<Vec<String>> {
    let failed = |path: &Path| format!("cannot take {} away from other users", path.display());
    private_file::make_folder(folder).with_context(|| format!("create {}", folder.display()))?;
    let mut open = Vec::new();
    // First the folder: what is in it is out of reach from then on.
    for path in std::iter::once(folder.to_owned()).chain(secrets(folder)?) {
        if private_file::close(&path).with_context(|| failed(&path))? {
            let name = path.strip_prefix(folder).unwrap_or(&path);
            let is_folder = name.as_os_str().is_empty();
            open.push(if is_folder {
                ".".into()
            } else {
                name.display().to_string()
            });
        }
    }
    Ok(open)
}

/// The files in `folder` with a private key or a token in them.
fn secrets(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for (name, ends_with) in [("pki", ".key"), ("kubelet", ".key"), ("kubeconfig", "")] {
        let below = folder.join(name);
        let entries = match fs::read_dir(&below) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            entries => entries.with_context(|| format!("read {}", below.display()))?,
        };
        for entry in entries {
            let entry = entry.with_context(|| format!("read {}", below.display()))?;
            if entry.file_name().to_string_lossy().ends_with(ends_with) {
                found.push(entry.path());
            }
        }
    }
    let tokens = folder.join(TOKENS);
    if tokens.exists() {
        found.push(tokens);
    }
    found.sort();
    Ok(found)
}
