// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is kept of the people, and the file it is in.
//!
//! The people and their sessions are in one file, so that a change of a person
//! and the end of their sessions are one step. A change makes a whole new file
//! and gives it the name of the last one; after a power cut there is the one
//! or the other. Whoever changes something has the lock on a second file from
//! before it reads until after it has written, since two servers can have the
//! same folder.

use super::PeopleError;
use crate::passwords::PasswordRecords;
use crate::private_file;
use chrono::Utc;
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use uuid::Uuid;

/// The file with the people and their sessions.
pub const PEOPLE: &str = "people.json";
/// The file with the password that the first start has made.
pub const FIRST_PASSWORD: &str = "first-admin.password";
const LOCK: &str = "people.lock";

/// The version of what is in the file.
const VERSION: u32 = 1;
/// How many sessions of one kind a person can have at once. The oldest makes
/// room for one more.
pub const MOST_SESSIONS: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Kept {
    version: u32,
    pub people: Vec<Person>,
    pub sessions: Vec<Session>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub email: String,
    pub roles: Vec<String>,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    /// The record of the password, see [`crate::passwords`].
    pub password: String,
    /// When the server has made the password, and wrote it into the file
    /// [`FIRST_PASSWORD`].
    #[serde(default)]
    pub has_first_password: bool,
    /// In seconds since 1970, like the times below.
    pub added: i64,
    /// Goes up with every change that ends the sessions.
    pub changes: u64,
}

/// What a session is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Portal,
    Registry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub person: Uuid,
    pub kind: Kind,
    pub began: i64,
    pub ends: i64,
    /// The address it was begun from.
    pub from: String,
}

impl Kept {
    pub fn new() -> Self {
        Self {
            version: VERSION,
            people: vec![],
            sessions: vec![],
        }
    }

    /// The person with this name, however it is written.
    pub fn named(&self, name: &str) -> Option<&Person> {
        let is = |person: &&Person| person.name.eq_ignore_ascii_case(name);
        self.people.iter().find(is)
    }

    pub fn named_mut(&mut self, name: &str) -> Result<&mut Person, PeopleError> {
        let is = |person: &&mut Person| person.name.eq_ignore_ascii_case(name);
        let person = self.people.iter_mut().find(is);
        person.ok_or(PeopleError::NoSuchPerson)
    }

    pub fn with_id(&self, id: Uuid) -> Option<&Person> {
        self.people.iter().find(|person| person.id == id)
    }

    /// The session, if its time is not over.
    pub fn session(&self, id: Uuid) -> Option<&Session> {
        let now = Utc::now().timestamp();
        let is = |session: &&Session| session.id == id && session.ends > now;
        self.sessions.iter().find(is)
    }

    pub fn end_all_of(&mut self, person: Uuid) {
        self.sessions.retain(|session| session.person != person);
    }

    /// Ends the sessions of a person after a change, and what the registry has
    /// given without one.
    pub fn changed(&mut self, id: Uuid) {
        if let Some(person) = self.people.iter_mut().find(|person| person.id == id) {
            person.changes += 1;
        }
        self.end_all_of(id);
    }

    /// Takes out what is over, and of too many sessions the oldest.
    fn tidy(&mut self) {
        let now = Utc::now().timestamp();
        self.sessions.retain(|session| session.ends > now);
        // New ones are at the end.
        let mut seen = std::collections::HashMap::new();
        let mut keep: Vec<bool> = (self.sessions.iter().rev())
            .map(|session| {
                let count = seen
                    .entry((session.person, session.kind as u8))
                    .or_insert(0);
                *count += 1;
                *count <= MOST_SESSIONS
            })
            .collect();
        self.sessions.retain(|_| keep.pop().unwrap_or(false));
    }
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
pub struct Keeper {
    folder: PathBuf,
    seen: RwLock<Option<(Mark, Arc<Kept>)>>,
}

impl Keeper {
    /// Makes the folder if it is not there. One of another user is refused:
    /// that user decides what is in it.
    pub fn in_folder(folder: &Path) -> Result<Self, PeopleError> {
        let not_made = |reason| PeopleError::NotKept {
            file: folder.join(PEOPLE),
            reason,
        };
        private_file::make_folder(folder).map_err(not_made)?;
        if let Some(owner) = private_file::stranger_who_has(folder).map_err(not_made)? {
            let why = format!("the folder belongs to another user (uid {owner})");
            return Err(not_made(io::Error::other(why)));
        }
        Ok(Self {
            folder: folder.to_owned(),
            seen: RwLock::new(None),
        })
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// What is kept now. It asks the disk whether it is still what was read
    /// last, and reads only if not. An error is no answer: nobody is signed in
    /// then.
    pub fn now(&self) -> Result<Arc<Kept>, PeopleError> {
        let file = self.file(PEOPLE);
        let refused = |reason| PeopleError::Refused {
            file: file.clone(),
            reason,
        };
        let about = fs::metadata(&file).map_err(|e| refused(e.to_string()))?;
        let seen = self.seen.read().unwrap_or_else(PoisonError::into_inner);
        if let Some((mark, kept)) = seen.as_ref() {
            if *mark == Mark::of(&about) {
                return Ok(kept.clone());
            }
        }
        drop(seen);
        let (mark, kept) = read(&file).map_err(refused)?;
        let kept = Arc::new(kept);
        let mut seen = self.seen.write().unwrap_or_else(PoisonError::into_inner);
        *seen = Some((mark, kept.clone()));
        Ok(kept)
    }

    /// Whether there is a file with people.
    pub fn is_there(&self) -> Result<bool, PeopleError> {
        let file = self.file(PEOPLE);
        match fs::symlink_metadata(&file) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(reason) => Err(PeopleError::NotKept { file, reason }),
        }
    }

    /// Changes what is kept, if `work` does not say no. When this comes back
    /// the change is on the disk.
    pub fn change<T>(
        &self,
        work: impl FnOnce(&mut Kept) -> Result<T, PeopleError>,
    ) -> Result<T, PeopleError> {
        let _alone = self.alone()?;
        let mut kept = Kept::clone(&*self.now()?);
        let done = work(&mut kept)?;
        self.write(&mut kept)?;
        Ok(done)
    }

    /// Makes the file for the first time, with what `first` gives, and says
    /// whether it did: another server can have been faster.
    pub fn begin(
        &self,
        first: impl FnOnce() -> Result<Kept, PeopleError>,
    ) -> Result<bool, PeopleError> {
        let _alone = self.alone()?;
        if self.is_there()? {
            return Ok(false);
        }
        self.write(&mut first()?)?;
        Ok(true)
    }

    fn write(&self, kept: &mut Kept) -> Result<(), PeopleError> {
        kept.tidy();
        let file = self.file(PEOPLE);
        let text = serde_json::to_string(kept).map_err(io::Error::other);
        text.and_then(|text| private_file::replace(&file, &text))
            // The name of the new file is in the folder, which has to be on the
            // disk as well: what was ended would go on after a power cut.
            .and_then(|()| File::open(&self.folder)?.sync_all())
            .map_err(|reason| PeopleError::NotKept { file, reason })
    }

    /// Waits until nobody else changes something. The lock ends with the value,
    /// and with the process.
    fn alone(&self) -> Result<Flock<File>, PeopleError> {
        let file = self.file(LOCK);
        let opened = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&file);
        let locked = opened.and_then(|opened| {
            Flock::lock(opened, FlockArg::LockExclusive).map_err(|(_, e)| io::Error::from(e))
        });
        locked.map_err(|reason| PeopleError::NotKept { file, reason })
    }
}

fn read(file: &Path) -> Result<(Mark, Kept), String> {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    let unreadable = |e: io::Error| e.to_string();
    let mut opened = File::open(file).map_err(unreadable)?;
    let about = opened.metadata().map_err(unreadable)?;
    private_file::is_private(&about).map_err(|e| e.to_string())?;
    let mut text = String::new();
    opened.read_to_string(&mut text).map_err(unreadable)?;
    // Not what is wrong with it: that can have a part of it.
    let damaged = |_| "is damaged".to_owned();
    let Version { version } = serde_json::from_str(&text).map_err(damaged)?;
    if version != VERSION {
        return Err(format!(
            "is of a newer cave-runtime (version {version}, this one reads {VERSION})"
        ));
    }
    let kept = serde_json::from_str(&text).map_err(damaged)?;
    Ok((Mark::of(&about), kept))
}

/// The records of the passwords are in the file as well.
impl PasswordRecords for Keeper {
    fn get(&self, _: &str, user: Uuid) -> io::Result<Option<String>> {
        let kept = self.now().map_err(io::Error::other)?;
        Ok(kept.with_id(user).map(|person| person.password.clone()))
    }

    fn put(&self, _: &str, user: Uuid, record: &str) -> io::Result<()> {
        self.set_record(user, record, None)
            .map_err(io::Error::other)
    }

    fn replace(&self, _: &str, user: Uuid, old: &str, new: &str) -> io::Result<bool> {
        let replaced = self.change(|kept| {
            let is = |person: &&mut Person| person.id == user && person.password == old;
            let person = kept.people.iter_mut().find(is);
            Ok(person.map(|person| person.password = new.into()).is_some())
        });
        replaced.map_err(io::Error::other)
    }

    fn remove(&self, _: &str, user: Uuid) -> io::Result<()> {
        // No password fits a record that is none.
        self.set_record(user, "", None).map_err(io::Error::other)
    }
}

impl Keeper {
    /// Another password ends the sessions there are. With `after` it is only for
    /// a person who has had that many changes.
    pub fn set_record(
        &self,
        id: Uuid,
        record: &str,
        after: Option<u64>,
    ) -> Result<(), PeopleError> {
        let first = self.change(|kept| {
            let person = kept.people.iter_mut().find(|person| person.id == id);
            let person = person.ok_or(PeopleError::NoSuchPerson)?;
            if after.is_some_and(|changes| changes != person.changes) {
                return Err(PeopleError::Wrong);
            }
            person.password = record.into();
            let first = std::mem::take(&mut person.has_first_password);
            kept.changed(id);
            Ok(first)
        })?;
        if first {
            self.remove_first_password();
        }
        Ok(())
    }

    /// The password in it is one no more.
    pub fn remove_first_password(&self) {
        let file = self.file(FIRST_PASSWORD);
        match fs::remove_file(&file) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                tracing::warn!(file = %file.display(), %error, "it stays, and has no use any more");
            }
            _ => {}
        }
    }
}
