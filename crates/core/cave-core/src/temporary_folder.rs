// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Folders for temporary files that go with the process that has made them. The
//! process has a lock (`flock`) on its folder. The lock ends with the process,
//! however that ends, so a folder without one is left behind, and the next
//! start removes it. Programs that clean up the folder for temporary files can
//! see the lock as well: systemd-tmpfiles leaves such a folder alone.

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg, OFlag};
use nix::unistd::Uid;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// A folder for this process alone. It is removed when this value is dropped.
#[derive(Debug)]
pub struct TemporaryFolder {
    path: PathBuf,
    /// On the folder itself.
    _lock: Flock<File>,
}

impl TemporaryFolder {
    /// Makes a folder in `parent` whose name begins with `name`.
    pub fn new(parent: &Path, name: &str) -> io::Result<Self> {
        loop {
            let path = parent.join(format!("{name}-{}", Uuid::new_v4().simple()));
            DirBuilder::new().mode(0o700).create(&path)?;
            // Before it has its lock, it looks as if somebody had left it
            // behind. Then another start can remove it, and this one makes a
            // new one.
            match lock(&path) {
                Ok(Some(lock)) if is_at(&lock, &path) => return Ok(Self { path, _lock: lock }),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    let _ = fs::remove_dir(&path);
                    return Err(e);
                }
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the folder with all that is in it. What cannot be removed stays
    /// for the next start.
    pub fn remove(self) -> io::Result<()> {
        remove_all(&self.path)
    }
}

impl Drop for TemporaryFolder {
    fn drop(&mut self) {
        let _ = remove_all(&self.path);
    }
}

/// Removes the folders in `parent` that a process of this user has made with
/// `name` and left behind. Returns the first error, after it has tried all.
pub fn remove_abandoned(parent: &Path, name: &str) -> io::Result<()> {
    let mut result = Ok(());
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let is_one = entry.file_name().to_str().is_some_and(|entry| {
            let id = entry.strip_prefix(name).and_then(|id| id.strip_prefix('-'));
            id.is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
        });
        if !is_one || !entry.file_type()?.is_dir() {
            continue;
        }
        if let Err(e) = remove_if_abandoned(&entry.path()) {
            // Another start can have been faster.
            if e.kind() != ErrorKind::NotFound {
                result = result.and(Err(e));
            }
        }
    }
    result
}

fn remove_if_abandoned(folder: &Path) -> io::Result<()> {
    if fs::symlink_metadata(folder)?.uid() != Uid::effective().as_raw() {
        return Ok(());
    }
    match lock(folder)? {
        // The lock ends after that.
        Some(_lock) => remove_all(folder),
        None => Ok(()),
    }
}

/// The lock on `folder`, or `None` if another process has it.
fn lock(folder: &Path) -> io::Result<Option<Flock<File>>> {
    let flags = OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW;
    let mut options = OpenOptions::new();
    let folder = options.read(true).custom_flags(flags.bits()).open(folder)?;
    match Flock::lock(folder, FlockArg::LockExclusiveNonblock) {
        Ok(lock) => Ok(Some(lock)),
        Err((_, Errno::EWOULDBLOCK)) => Ok(None),
        Err((_, e)) => Err(e.into()),
    }
}

/// Whether `folder` is still the one that is open.
fn is_at(open: &File, folder: &Path) -> bool {
    let both = open.metadata().and_then(|open| {
        let there = fs::symlink_metadata(folder)?;
        Ok((open.dev(), open.ino()) == (there.dev(), there.ino()))
    });
    both.unwrap_or(false)
}

/// Removes `folder`, also while somebody still makes files in it.
fn remove_all(folder: &Path) -> io::Result<()> {
    let mut result = Ok(());
    for _ in 0..10 {
        result = fs::remove_dir_all(folder);
        match &result {
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            _ => return result,
        }
    }
    result
}
