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
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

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

// ── Snapshots ────────────────────────────────────────────────────────────────

/// Puts a file with what `make` returns in the place of `file`, and returns its
/// size when it is on the disk.
///
/// One after the other: the snapshot of every minute and the one at the end use
/// the same draft, and what is written later has to be what was made later.
pub async fn replace(file: &Path, make: impl FnOnce() -> Result<Vec<u8>>) -> Result<usize> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let bytes = make()?;
    let mut draft = file.as_os_str().to_owned();
    draft.push(".tmp");
    let folder = file.parent().unwrap_or(Path::new("."));
    let written = async {
        tokio::fs::create_dir_all(folder).await?;
        let mut opened = tokio::fs::File::create(&draft).await?;
        opened.write_all(&bytes).await?;
        opened.flush().await?;
        opened.sync_all().await?;
        tokio::fs::rename(&draft, file).await
    };
    let written = written.await;
    written.with_context(|| format!("write {}", file.display()))?;
    // The new name is in the folder. Not every file system can sync one.
    if let Ok(folder) = tokio::fs::File::open(folder).await {
        let _ = folder.sync_all().await;
    }
    Ok(bytes.len())
}

/// Why there is no start with a snapshot that nobody can read, and what the
/// operator can do. `log` has every change since the cluster was made.
pub fn unreadable(snapshot: &Path, log: &Path) -> String {
    format!(
        "cannot read the snapshot {}. Put the one from a backup in its place, or move it away: \
         the next start then takes every change from the log, {}",
        snapshot.display(),
        log.display()
    )
}

/// The records in a log, each of them behind its length in four bytes, and where
/// the last one ends. A write that was cut off leaves a part of one at the end,
/// or zeros.
pub fn records(log: &[u8]) -> (Vec<&[u8]>, usize) {
    let (mut records, mut read, mut whole) = (Vec::new(), 0, 0);
    while let Some((length, behind)) = log[read..].split_first_chunk() {
        let Some(record) = behind.get(..u32::from_le_bytes(*length) as usize) else {
            break;
        };
        read += 4 + record.len();
        if !record.is_empty() {
            records.push(record);
            whole = read;
        }
    }
    (records, whole)
}
