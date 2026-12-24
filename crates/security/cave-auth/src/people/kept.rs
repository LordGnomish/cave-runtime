// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is kept of the people, and the file it is in.
//!
//! The people and their sessions are in one file, so that a change of a person
//! and the end of their sessions are one step. How it is written and read is in
//! [`crate::kept_file`].

use super::PeopleError;
use crate::kept_file::{KeptError, KeptFile};
use crate::passwords::PasswordRecords;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// The file with the people and their sessions.
pub const PEOPLE: &str = "people.json";
/// The file with the password that the first start has made.
pub const FIRST_SIGN_IN: &str = "first-admin.password";

/// How many sessions of one kind a person can have at once. The oldest makes
/// room for one more.
pub const MOST_SESSIONS: usize = 50;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Kept {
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
    /// [`FIRST_SIGN_IN`].
    #[serde(default)]
    pub has_first_password: bool,
    /// Whoever signs in with this account is the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// In seconds since 1970, like the times below.
    pub added: i64,
    /// Goes up with every change that ends the sessions.
    pub changes: u64,
}

/// An account at a provider elsewhere: only both together name somebody
/// (OpenID Connect Core 1.0, section 5.7). A mail address or a name does not,
/// it can become somebody else's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub issuer: String,
    pub subject: String,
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

    pub fn with_account(&self, account: &Account) -> Option<&Person> {
        let is = |person: &&Person| person.account.as_ref() == Some(account);
        self.people.iter().find(is)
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

/// The file with the people. There is always somebody in it, so one with nobody
/// is one that is not there.
pub struct Keeper {
    kept: KeptFile<Kept>,
}

impl Keeper {
    /// The people in `folder`, which is made if it is not there. One of another
    /// user is refused.
    pub fn in_folder(folder: &Path) -> Result<Self, PeopleError> {
        let kept = KeptFile::in_folder(folder, PEOPLE.trim_end_matches(".json"))?;
        // For order only, so nobody has to wait for it.
        if let Err(error) = kept.remove_drafts(FIRST_SIGN_IN.trim_end_matches(".password")) {
            tracing::warn!(%error, "drafts were not removed");
        }
        Ok(Self { kept })
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.kept.folder().join(name)
    }

    /// What is kept now. An error is no answer: nobody is signed in then.
    pub fn now(&self) -> Result<Arc<Kept>, PeopleError> {
        let kept = self.kept.now()?;
        match kept.people.is_empty() {
            true => Err(self.is_gone()),
            false => Ok(kept),
        }
    }

    fn is_gone(&self) -> PeopleError {
        let reason = "it is not there; the next start makes a new administrator".into();
        let file = self.file(PEOPLE);
        PeopleError::Kept(KeptError::Refused { file, reason })
    }

    /// Whether there is a file with people.
    pub fn is_there(&self) -> Result<bool, PeopleError> {
        Ok(!self.kept.now()?.people.is_empty())
    }

    /// Changes what is kept, if `work` does not say no. When this comes back
    /// the change is on the disk.
    pub fn change<T>(
        &self,
        work: impl FnOnce(&mut Kept) -> Result<T, PeopleError>,
    ) -> Result<T, PeopleError> {
        let mut done = None;
        let changed = self.kept.change(|kept| {
            if kept.people.is_empty() {
                done = Some(Err(self.is_gone()));
                return ((), false);
            }
            let worked = work(kept);
            kept.tidy();
            let changed = worked.is_ok();
            done = Some(worked);
            ((), changed)
        });
        made(changed, done)
    }

    /// Makes the file for the first time, with what `first` gives, and says
    /// whether it did: another server can have been faster.
    pub fn begin(
        &self,
        first: impl FnOnce() -> Result<Kept, PeopleError>,
    ) -> Result<bool, PeopleError> {
        let mut done = None;
        let changed = self.kept.change(|kept| {
            if !kept.people.is_empty() {
                done = Some(Ok(false));
                return ((), false);
            }
            let first = first();
            let changed = first.is_ok();
            done = Some(first.map(|first| {
                *kept = first;
                true
            }));
            ((), changed)
        });
        made(changed, done)
    }
}

/// What has become of a change. One that is maybe not on the disk yet is made
/// all the same: everybody reads it from now on, and the log has the rest.
fn made<T>(
    changed: Result<(), KeptError>,
    done: Option<Result<T, PeopleError>>,
) -> Result<T, PeopleError> {
    match (changed, done) {
        (Ok(()) | Err(KeptError::NotSynced { .. }), Some(done)) => done,
        (Err(error), _) => Err(error.into()),
        (Ok(()), None) => Err(PeopleError::NotDone("nothing has changed it".into())),
    }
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
        let file = self.file(FIRST_SIGN_IN);
        match fs::remove_file(&file) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                tracing::warn!(file = %file.display(), %error, "it stays, and has no use any more");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_that_is_not_on_the_disk_yet_is_made() {
        let error = |synced: bool| {
            let (file, reason) = (PathBuf::new(), io::Error::other("full"));
            match synced {
                true => KeptError::NotKept { file, reason },
                false => KeptError::NotSynced { file, reason },
            }
        };
        assert!(matches!(made(Err(error(false)), Some(Ok(1))), Ok(1)));
        assert!(made(Err(error(true)), Some(Ok(1))).is_err());
        let no = || Some(Err::<u8, _>(PeopleError::NoSuchPerson));
        assert!(matches!(made(Ok(()), no()), Err(PeopleError::NoSuchPerson)));
    }
}
