// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Something the server keeps in one file of its data folder.
//!
//! A change makes a whole new file and gives it the name of the last one, so
//! after a power cut there is the one or the other. Whoever changes something
//! has the lock on a second file from before it reads until after it has
//! written, since two servers can have the same folder. A file that is not as
//! it was written, or that others can read, is refused and stays as it is.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use nix::fcntl::{Flock, FlockArg};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::private_file;

/// The version of the form of such a file.
const VERSION: u32 = 1;

/// Why something cannot be read or kept. No message has a part of what is in
/// the file.
#[derive(Debug, thiserror::Error)]
pub enum KeptError {
    #[error("{} is refused: {reason}", .file.display())]
    Refused { file: PathBuf, reason: String },
    #[error("cannot keep {}: {reason}", .file.display())]
    NotKept { file: PathBuf, reason: io::Error },
}

/// Which file it is that has the name at the moment. A new one has another
/// number or another time.
#[derive(PartialEq)]
struct Mark([i64; 7]);

impl Mark {
    fn of(about: &Metadata) -> Self {
        Self([
            about.dev() as i64,
            about.ino() as i64,
            about.size() as i64,
            about.mtime(),
            about.mtime_nsec(),
            about.ctime(),
            about.ctime_nsec(),
        ])
    }
}

/// The file, and what was in it when this has last looked.
pub(crate) struct KeptFile<T> {
    folder: PathBuf,
    file: PathBuf,
    lock: PathBuf,
    seen: RwLock<Option<(Mark, Arc<T>)>>,
}

#[derive(Serialize)]
struct Written<'a, T> {
    version: u32,
    kept: &'a T,
}

impl<T: Clone + Default + Serialize + DeserializeOwned> KeptFile<T> {
    /// The file `<name>.json` in `folder`, which is made if it is not there. A
    /// folder of another user is refused: that user decides what is in it.
    pub(crate) fn in_folder(folder: &Path, name: &str) -> Result<Self, KeptError> {
        let this = Self {
            folder: folder.to_owned(),
            file: folder.join(format!("{name}.json")),
            lock: folder.join(format!("{name}.lock")),
            seen: RwLock::new(None),
        };
        private_file::make_folder(folder).map_err(|e| this.not_kept(e))?;
        if let Some(owner) = private_file::stranger_who_has(folder).map_err(|e| this.not_kept(e))? {
            let why = format!("the folder belongs to another user (uid {owner})");
            return Err(this.not_kept(io::Error::other(why)));
        }
        this.now()?;
        Ok(this)
    }

    fn not_kept(&self, reason: io::Error) -> KeptError {
        KeptError::NotKept {
            file: self.file.clone(),
            reason,
        }
    }

    /// What is kept now; nothing if there is no file. This asks the disk
    /// whether it is still what was read last, and reads only if not.
    pub(crate) fn now(&self) -> Result<Arc<T>, KeptError> {
        let refused = |reason: String| KeptError::Refused {
            file: self.file.clone(),
            reason,
        };
        let about = match fs::metadata(&self.file) {
            Ok(about) => about,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Arc::default()),
            Err(e) => return Err(refused(e.to_string())),
        };
        let seen = self.seen.read().unwrap_or_else(PoisonError::into_inner);
        if let Some((mark, kept)) = seen.as_ref() {
            if *mark == Mark::of(&about) {
                return Ok(kept.clone());
            }
        }
        drop(seen);
        let (mark, kept) = read::<T>(&self.file).map_err(refused)?;
        let kept = Arc::new(kept);
        let mut seen = self.seen.write().unwrap_or_else(PoisonError::into_inner);
        *seen = Some((mark, kept.clone()));
        Ok(kept)
    }

    /// Lets `work` change what is kept. It says whether it did. When this
    /// comes back, the change is on the disk.
    pub(crate) fn change<R>(&self, work: impl FnOnce(&mut T) -> (R, bool)) -> Result<R, KeptError> {
        let _alone = self.alone().map_err(|e| self.not_kept(e))?;
        let mut kept = T::clone(&*self.now()?);
        let (done, changed) = work(&mut kept);
        if changed {
            self.write(&kept).map_err(|e| self.not_kept(e))?;
        }
        Ok(done)
    }

    fn write(&self, kept: &T) -> io::Result<()> {
        let text = serde_json::to_string(&Written {
            version: VERSION,
            kept,
        })?;
        private_file::replace(&self.file, &text)?;
        // The name of the new file is in the folder, which has to be on the
        // disk as well: what was ended would go on after a power cut.
        File::open(&self.folder)?.sync_all()
    }

    /// Waits until nobody else changes something. The lock ends with the value,
    /// and with the process.
    fn alone(&self) -> io::Result<Flock<File>> {
        let opened = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.lock)?;
        Flock::lock(opened, FlockArg::LockExclusive).map_err(|(_, e)| e.into())
    }
}

fn read<T: DeserializeOwned>(file: &Path) -> Result<(Mark, T), String> {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    #[derive(Deserialize)]
    struct Read<T> {
        kept: T,
    }
    let unreadable = |e: io::Error| e.to_string();
    let mut opened = File::open(file).map_err(unreadable)?;
    let about = opened.metadata().map_err(unreadable)?;
    if !about.is_file() {
        return Err("it is not a file".into());
    }
    private_file::is_private(&about).map_err(|e| format!("it {e}"))?;
    let mut text = String::new();
    opened.read_to_string(&mut text).map_err(unreadable)?;
    // Not what is wrong with it: that can have a part of it.
    let damaged = |_| "it is damaged".to_owned();
    let Version { version } = serde_json::from_str(&text).map_err(damaged)?;
    if version != VERSION {
        return Err(format!(
            "it is of another cave-runtime (version {version}, this one reads {VERSION})"
        ));
    }
    let Read { kept } = serde_json::from_str(&text).map_err(damaged)?;
    Ok((Mark::of(&about), kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On some network drives nobody answers when a lock is asked for.
    #[test]
    fn the_wait_for_the_lock_has_an_end() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = KeptFile::<Vec<u8>>::in_folder(folder.path(), "some").unwrap();
        let alone = file.alone(LONGEST_WAIT).unwrap();
        let short = Duration::from_millis(50);
        let refused = file.alone(short).unwrap_err();
        assert!(refused.to_string().contains("some.lock"), "{refused}");
        drop(alone);
        // Whoever has given up does not get it later and keep it.
        for _ in 0..3 {
            drop(file.alone(LONGEST_WAIT).unwrap());
        }
    }
}
