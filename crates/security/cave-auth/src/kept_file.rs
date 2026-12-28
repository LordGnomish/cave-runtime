// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Something the server keeps in one file of its data folder.
//!
//! A change makes a whole new file and gives it the name of the last one, so
//! after a power cut there is the one or the other. Whoever changes something
//! has the lock on a second file from before it reads until after it has
//! written, since two servers can have the same folder. One of them can stand
//! still with the lock, so nobody waits for it longer than [`LONGEST_WAIT`],
//! and reading does not need it. A file that is not as it was written, or that
//! others can read, is refused and stays as it is.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::checks::OnceAMinute;
use crate::private_file;

/// How long a change waits for the lock.
pub(crate) const LONGEST_WAIT: Duration = Duration::from_secs(10);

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
    /// The change is made, and counts.
    #[error("{} is changed, and may be the one of before after a power cut: {reason}", .file.display())]
    NotSynced { file: PathBuf, reason: io::Error },
}

/// Which file it is that has the name at the moment, and who may read it. A new
/// one has another number or another time. The times alone can be the same for
/// two changes that come soon after each other.
#[derive(PartialEq)]
struct Mark([i64; 9]);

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
            i64::from(about.mode()),
            i64::from(about.uid()),
        ])
    }
}

/// Why a file is not read.
enum NotRead {
    /// It has to become another file first.
    Refused(String),
    /// The disk did not answer, the process has no more files to open, or
    /// something outside of the file is in the way. The next question can have
    /// an answer.
    Failed(io::Error),
}

/// What a file has, or why it is refused.
type Found<T> = Result<Arc<T>, String>;

/// The file, and what was in it when this has last looked.
pub(crate) struct KeptFile<T> {
    folder: PathBuf,
    file: PathBuf,
    lock: PathBuf,
    seen: RwLock<Option<(Mark, Found<T>)>>,
    /// When a failure of the disk was last in the log.
    said: OnceAMinute,
    #[cfg(test)]
    lines: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    writes: std::sync::atomic::AtomicUsize,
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
            said: OnceAMinute::default(),
            #[cfg(test)]
            lines: Default::default(),
            #[cfg(test)]
            reads: Default::default(),
            #[cfg(test)]
            writes: Default::default(),
        };
        private_file::make_folder(folder).map_err(|e| this.not_kept(e))?;
        if let Some(owner) = private_file::stranger_who_has(folder).map_err(|e| this.not_kept(e))? {
            let why = format!("the folder belongs to another user (uid {owner})");
            return Err(this.not_kept(io::Error::other(why)));
        }
        this.now()?;
        // For order only, so the server starts without it.
        if let Err(error) = this.remove_drafts(name) {
            tracing::warn!(%error, "drafts were not removed");
        }
        Ok(this)
    }

    /// Removes what a process has left that ended in the middle of a write:
    /// the drafts `<name>.*` of [`private_file::replace`]. Whoever writes has
    /// the lock, so with it every draft is one of those. If somebody else has
    /// it, the next start does this.
    pub(crate) fn remove_drafts(&self, name: &str) -> Result<(), KeptError> {
        let drafts = || -> io::Result<Vec<PathBuf>> {
            let mut found = vec![];
            for entry in fs::read_dir(&self.folder)? {
                let entry = entry?;
                let file = entry.file_name();
                let end = file.to_str().and_then(|file| file.strip_prefix(name));
                let end = end.and_then(|end| end.strip_prefix('.'));
                if end.is_some_and(is_draft) && entry.file_type()?.is_file() {
                    found.push(entry.path());
                }
            }
            Ok(found)
        };
        // Without one there is no reason to ask for the lock.
        let removed = drafts().and_then(|found| {
            if found.is_empty() {
                return Ok(());
            }
            let Some(_alone) = self.try_alone()? else {
                return Ok(());
            };
            for draft in drafts()? {
                fs::remove_file(draft)?;
            }
            Ok(())
        });
        removed.map_err(|e| self.not_kept(e))
    }

    /// The folder with the file.
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    #[cfg(test)]
    pub(crate) fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn writes(&self) -> usize {
        self.writes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How often it was in the log that the file cannot be read.
    #[cfg(test)]
    pub(crate) fn lines(&self) -> usize {
        self.lines.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn not_kept(&self, reason: io::Error) -> KeptError {
        KeptError::NotKept {
            file: self.file.clone(),
            reason,
        }
    }

    /// What is kept now; nothing if there is no file. This asks the disk
    /// whether it is still what was read last, and reads only if not. A file
    /// that is refused is in the log once.
    pub(crate) fn now(&self) -> Result<Arc<T>, KeptError> {
        let about = match fs::metadata(&self.file) {
            Ok(about) => about,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Arc::default()),
            Err(e) => return Err(self.failed(&e)),
        };
        // If it becomes another file from here on, the next question sees that.
        let mark = Mark::of(&about);
        let seen = self.seen.read().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, found)) = seen.as_ref().filter(|(seen, _)| *seen == mark) {
            return found.clone().map_err(|reason| self.refused(reason));
        }
        drop(seen);
        #[cfg(test)]
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match read::<T>(&self.file) {
            Ok((mark, kept)) => {
                let kept = Arc::new(kept);
                self.saw(mark, Ok(kept.clone()));
                Ok(kept)
            }
            Err(NotRead::Refused(reason)) => {
                let error = self.refused(reason.clone());
                if self.saw(mark, Err(reason)) {
                    self.say(&error);
                }
                Err(error)
            }
            Err(NotRead::Failed(e)) => Err(self.failed(&e)),
        }
    }

    fn refused(&self, reason: String) -> KeptError {
        let file = self.file.clone();
        KeptError::Refused { file, reason }
    }

    /// The error when the disk does not answer. It is in the log once a minute.
    fn failed(&self, reason: &io::Error) -> KeptError {
        let error = self.refused(reason.to_string());
        if self.said.is_time() {
            self.say(&error);
        }
        error
    }

    fn say(&self, error: &KeptError) {
        tracing::error!(%error, "nothing is taken from a file");
        #[cfg(test)]
        self.lines
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Notes what is in the file with this mark, and says whether that is new.
    fn saw(&self, mark: Mark, found: Found<T>) -> bool {
        let mut seen = self.seen.write().unwrap_or_else(PoisonError::into_inner);
        let is_new = seen.as_ref().is_none_or(|(seen, _)| *seen != mark);
        *seen = Some((mark, found));
        is_new
    }

    /// Lets `work` change what is kept. It says whether it did. When this
    /// comes back, the change is on the disk. An error is in the log as well.
    pub(crate) fn change<R>(&self, work: impl FnOnce(&mut T) -> (R, bool)) -> Result<R, KeptError> {
        let changed = self
            .alone(LONGEST_WAIT)
            .map_err(|e| self.not_kept(e))
            .and_then(|_alone| self.change_alone(work));
        if let Err(error) = &changed {
            write_to_log(error);
        }
        changed
    }

    /// [`Self::change`] for something that is not worth waiting for: `None` if
    /// somebody else has the lock.
    pub(crate) fn try_change<R>(
        &self,
        work: impl FnOnce(&mut T) -> (R, bool),
    ) -> Result<Option<R>, KeptError> {
        match self.try_alone().map_err(|e| self.not_kept(e))? {
            Some(_alone) => self.change_alone(work).map(Some),
            None => Ok(None),
        }
    }

    /// The caller has the lock.
    fn change_alone<R>(&self, work: impl FnOnce(&mut T) -> (R, bool)) -> Result<R, KeptError> {
        let mut kept = T::clone(&*self.now()?);
        let (done, changed) = work(&mut kept);
        if changed {
            self.write(kept)?;
        }
        Ok(done)
    }

    fn write(&self, kept: T) -> Result<(), KeptError> {
        let text = serde_json::to_string(&Written {
            version: VERSION,
            kept: &kept,
        });
        let written = text
            .map_err(io::Error::other)
            .and_then(|text| private_file::replace(&self.file, &text));
        written.map_err(|e| self.not_kept(e))?;
        #[cfg(test)]
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Nobody else has written since, because of the lock.
        if let Ok(about) = fs::metadata(&self.file) {
            self.saw(Mark::of(&about), Ok(Arc::new(kept)));
        }
        // The name of the new file is in the folder, which has to be on the
        // disk as well: what was ended would go on after a power cut.
        let synced = File::open(&self.folder).and_then(|folder| folder.sync_all());
        synced.map_err(|reason| KeptError::NotSynced {
            file: self.file.clone(),
            reason,
        })
    }

    /// Waits until nobody else changes something. The lock ends with the value,
    /// and with the process.
    fn alone(&self, longest: Duration) -> io::Result<Flock<File>> {
        // Another thread asks: on some network drives nobody answers, and then
        // the question itself takes as long as it likes. The thread ends with
        // the time, or when there is an answer, and gives back what it gets
        // when nobody waits any more.
        let lock = self.lock.clone();
        let until = Instant::now() + longest;
        let (got, wait) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            loop {
                match try_lock(&lock).transpose() {
                    Some(answer) => {
                        let _ = got.send(answer);
                        return;
                    }
                    None if Instant::now() >= until => return,
                    None => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        })?;
        wait.recv_timeout(longest).unwrap_or_else(|_| {
            let why = format!(
                "another server has had the lock {} for {} seconds",
                self.lock.display(),
                longest.as_secs()
            );
            Err(io::Error::new(ErrorKind::TimedOut, why))
        })
    }

    /// The lock, if nobody has it. Whoever does not hear that within a second
    /// takes it for one that somebody has.
    fn try_alone(&self) -> io::Result<Option<Flock<File>>> {
        let lock = self.lock.clone();
        let (got, wait) = mpsc::channel();
        // As in `alone`: the thread gives back what it gets too late.
        std::thread::Builder::new().spawn(move || {
            let _ = got.send(try_lock(&lock));
        })?;
        wait.recv_timeout(Duration::from_secs(1))
            .unwrap_or(Ok(None))
    }
}

fn try_lock(lock: &Path) -> io::Result<Option<Flock<File>>> {
    let opened = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock)?;
    match Flock::lock(opened, FlockArg::LockExclusiveNonblock) {
        Ok(lock) => Ok(Some(lock)),
        Err((_, Errno::EWOULDBLOCK)) => Ok(None),
        Err((_, e)) => Err(e.into()),
    }
}

/// Says whether a change that has an error counts.
fn write_to_log(error: &KeptError) {
    if let KeptError::NotSynced { .. } = error {
        tracing::error!(%error, "a change was kept, and is maybe not on the disk");
    } else {
        tracing::error!(%error, "a change was not kept");
    }
}

/// The end of the name of a draft, as [`private_file::replace`] makes it.
fn is_draft(end: &str) -> bool {
    end.len() == 32 && end.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn read<T: DeserializeOwned>(file: &Path) -> Result<(Mark, T), NotRead> {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    #[derive(Deserialize)]
    struct Read<T> {
        kept: T,
    }
    let unreadable = |e: io::Error| match e.kind() {
        // What is in the file is no text.
        ErrorKind::InvalidData => NotRead::Refused(e.to_string()),
        _ => NotRead::Failed(e),
    };
    let mut opened = File::open(file).map_err(unreadable)?;
    let about = opened.metadata().map_err(unreadable)?;
    if !about.is_file() {
        return Err(NotRead::Refused("it is not a file".into()));
    }
    private_file::is_private(&about).map_err(|e| NotRead::Refused(format!("it {e}")))?;
    let mut text = String::new();
    opened.read_to_string(&mut text).map_err(unreadable)?;
    // Not what is wrong with it: that can have a part of it.
    let damaged = |_| NotRead::Refused("it is damaged".into());
    let Version { version } = serde_json::from_str(&text).map_err(damaged)?;
    if version != VERSION {
        return Err(NotRead::Refused(format!(
            "it is of another cave-runtime (version {version}, this one reads {VERSION})"
        )));
    }
    let Read { kept } = serde_json::from_str(&text).map_err(damaged)?;
    Ok((Mark::of(&about), kept))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_lines::Lines;

    /// To open the lock can take for ever, on a share whose server is away. Here
    /// it is a pipe that nobody reads.
    #[test]
    fn a_start_with_a_draft_does_not_wait_for_ever() {
        let folder = tempfile::TempDir::new().unwrap();
        let mode = nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR;
        nix::unistd::mkfifo(&folder.path().join("some.lock"), mode).unwrap();
        let draft = folder.path().join(format!("some.{}", "0".repeat(32)));
        fs::write(&draft, "").unwrap();
        let (done, waits) = mpsc::channel();
        let path = folder.path().to_owned();
        std::thread::spawn(move || {
            let _ = done.send(KeptFile::<Vec<u8>>::in_folder(&path, "some").is_ok());
        });
        assert_eq!(waits.recv_timeout(Duration::from_secs(20)), Ok(true));
        // The next start takes it away.
        assert!(draft.exists());
    }

    #[test]
    fn the_wait_for_the_lock_has_an_end() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = KeptFile::<Vec<u8>>::in_folder(folder.path(), "some").unwrap();
        let alone = file.alone(LONGEST_WAIT).unwrap();
        let refused = file.alone(Duration::from_millis(50)).unwrap_err();
        assert!(refused.to_string().contains("some.lock"), "{refused}");
        drop(alone);
        // Whoever has given up does not get it later and keep it.
        for _ in 0..3 {
            drop(file.alone(LONGEST_WAIT).unwrap());
        }
    }

    /// Somebody repairs what was outside of the file, and the file is the same.
    /// Here one thread has the rights of another user, if root asks for it.
    /// Whoever is not root takes the rights of the file away.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_could_not_be_opened_is_asked_for_again() {
        use nix::unistd::{Uid, setfsuid};
        use std::os::unix::fs::PermissionsExt;

        let folder = tempfile::TempDir::new_in("/tmp").expect("a folder");
        let file = KeptFile::<Vec<u8>>::in_folder(folder.path(), "some").expect("a file");
        file.change(|kept| (kept.push(7), true)).expect("changed");
        // That user has to get there.
        let mode = |path: &Path, mode| fs::set_permissions(path, PermissionsExt::from_mode(mode));
        mode(folder.path(), 0o711).expect("open to others");
        let file = KeptFile::<Vec<u8>> {
            seen: RwLock::default(),
            ..file
        };
        let reads = file.reads();
        let before = setfsuid(Uid::from_raw(12345));
        let now = setfsuid(Uid::from_raw(12345));
        let is_other = now != before;
        if !is_other {
            mode(&file.file, 0o000).expect("closed");
        }
        let refused: Vec<_> = (0..20).map(|_| file.now().is_err()).collect();
        setfsuid(before);
        if !is_other {
            mode(&file.file, 0o600).expect("open");
        }
        assert_eq!(refused, [true; 20]);
        assert_eq!((file.reads() - reads, file.lines()), (20, 1));
        assert_eq!(*file.now().expect("what is kept"), [7]);
    }

    #[test]
    fn a_change_that_is_not_kept_is_in_the_log() {
        let (lines, _guard) = Lines::here();
        let folder = tempfile::TempDir::new().expect("a folder");
        let file = KeptFile::<Vec<u8>>::in_folder(folder.path(), "some").expect("a file");
        let lock = folder.path().join("some.lock");
        let _ = fs::remove_file(&lock);
        fs::create_dir(&lock).expect("a folder in its place");
        file.change(|kept| (kept.push(7), true))
            .expect_err("no lock");
        assert_eq!(lines.with("a change was not kept"), 1);
    }

    #[test]
    fn a_disk_that_does_not_answer_is_asked_again() {
        let home = tempfile::TempDir::new().expect("a folder");
        let [folder, away] = ["data", "away"].map(|name| home.path().join(name));
        let file = KeptFile::<Vec<u8>>::in_folder(&folder, "some").expect("a file");
        file.change(|kept| (kept.push(7), true)).expect("changed");
        fs::rename(&folder, &away).expect("away");
        fs::write(&folder, "").expect("a file in its place");
        for _ in 0..20 {
            file.now().expect_err("no answer");
        }
        assert_eq!(file.lines(), 1);
        fs::remove_file(&folder).expect("removed");
        fs::rename(&away, &folder).expect("back");
        assert_eq!(*file.now().expect("what is kept"), [7]);
    }

    #[test]
    fn the_log_says_whether_a_change_counts() {
        let (lines, _guard) = Lines::here();
        let file = PathBuf::from("some.json");
        let reason = || io::Error::other("the reason");
        write_to_log(&KeptError::NotKept {
            file: file.clone(),
            reason: reason(),
        });
        assert_eq!(lines.with("a change was not kept"), 1);
        write_to_log(&KeptError::NotSynced {
            file,
            reason: reason(),
        });
        assert_eq!(lines.with("a change was not kept"), 1);
        assert_eq!(lines.with("a change was kept"), 1);
        assert_eq!(lines.with("the reason"), 2);
    }
}
