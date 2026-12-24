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
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tracing::warn;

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
/// operator can do.
pub fn unreadable(snapshot: &Path, log: &Path) -> String {
    format!(
        "cannot read the snapshot {}. Put the one from a backup in its place, or move it away: \
         the next start then takes what the log has, {}",
        snapshot.display(),
        log.display()
    )
}

/// Writes `bytes` into a file beside `file` that nothing takes the place of, and
/// returns its name: that of `file` with `why` and a number. What is there
/// already is not written again.
pub async fn keep(file: &Path, why: &str, bytes: &[u8]) -> Result<PathBuf> {
    for number in 1.. {
        let mut name = file.as_os_str().to_owned();
        name.push(format!(".{why}-{number}"));
        let name = PathBuf::from(name);
        match tokio::fs::read(&name).await {
            Ok(there) if there == bytes => return Ok(name),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                replace(&name, || Ok(bytes.to_vec())).await?;
                return Ok(name);
            }
            Err(e) => return Err(e).with_context(|| format!("read {}", name.display())),
        }
    }
    unreachable!("there is always one more number")
}

// ── Logs ─────────────────────────────────────────────────────────────────────

/// What there is to read in a log.
#[derive(Debug, Default)]
pub struct Records<'a> {
    /// The whole records without their length, and where each of them begins.
    pub bodies: Vec<(usize, &'a [u8])>,
    /// Where the last one ends.
    pub whole: usize,
    /// Where the last bytes in front of that end that are in no whole record,
    /// or 0.
    pub unread: usize,
}

/// What begins at a place in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Begins {
    /// A whole record that is so long, its length included.
    Whole(usize),
    /// A part of one that would be so long. All up to there belongs to it.
    Part(usize),
    /// Nobody knows how long it is.
    Something,
}

/// The records in a log, each of them behind its length in four bytes. `what_is`
/// says what begins with these bytes.
///
/// A write that was cut off leaves a part of a record, and a program from before
/// this was looked after went on behind it. So where none begins, the next one
/// is looked for byte by byte.
pub fn records(log: &[u8], what_is: impl Fn(&[u8]) -> Begins) -> Records<'_> {
    let (mut found, mut at, mut unread) = (Records::default(), 0, 0);
    // Where the last one ends that has a length.
    let mut end = 0;
    while at < log.len() {
        match what_is(&log[at..]) {
            Begins::Whole(length) => {
                found.bodies.push((at, &log[at + 4..at + length]));
                at += length;
                (found.whole, found.unread, end) = (at, unread, at);
            }
            Begins::Part(length) if at == end => {
                at = log.len().min(at + length);
                (unread, end) = (at, at);
            }
            _ => {
                at += 1;
                unread = at;
            }
        }
    }
    found
}

/// Cuts a log behind its last whole record, so that the next one can be read by
/// every program. What stands there goes into a file beside the log first.
pub async fn cut(log: &Path, opened: &File, whole: u64) -> Result<()> {
    let failed = || format!("cut {}", log.display());
    let bytes = tokio::fs::read(log).await.with_context(failed)?;
    let Some(end) = bytes.get(whole as usize..).filter(|end| !end.is_empty()) else {
        return Ok(());
    };
    let kept = keep(log, "cut", end).await?;
    warn!(
        log = %log.display(),
        whole,
        cut = end.len(),
        kept = %kept.display(),
        "the log ends with something that is no whole record; it is cut off and kept"
    );
    opened.set_len(whole).await.with_context(failed)
}
