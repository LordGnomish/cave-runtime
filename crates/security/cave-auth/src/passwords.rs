// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Stored passwords.
//!
//! A password is kept as an Argon2id record (RFC 9106) in the PHC string
//! format, `$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>`: with a random salt
//! of its own, and with the parameters it was made with. [`Cost::default`]
//! has the parameters of OWASP. When they change, a record is made anew at the
//! next sign-in with it.
//!
//! [`Passwords`] knows how a record is made and checked. Where the records are
//! is the part of [`PasswordRecords`]: in memory with [`Passwords::in_memory`],
//! or wherever a program puts them.
//!
//! A password has one form, whatever the keyboard has made of it: blanks other
//! than the one of ASCII become that one, and the text is in Unicode
//! Normalization Form C, as RFC 8265 section 4.2.2 has it. Characters that this
//! profile does not allow, such as control characters, are not refused.
//!
//! Nothing here decides which password is good enough, or how often somebody
//! may try.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use argon2::password_hash::phc::PasswordHash;
use argon2::{Algorithm, Argon2, Params, PasswordHasher, PasswordVerifier, Version};
use tokio::sync::Semaphore;
use unicode_normalization::UnicodeNormalization as _;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::checks::OnceAMinute;

/// The longest password, in octets as it arrives.
pub const LONGEST: usize = 1024;

/// How many may wait for each check that runs. Whoever comes then is told to
/// come again, and does not wait longer than a connection lasts.
pub const WAITING: usize = 16;

/// How many checks run at once: one for every second processor. The server has
/// other work, too.
pub fn at_once() -> usize {
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    (processors / 2).max(1)
}

/// What one check costs, for this server and for whoever tries passwords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    pub memory_kib: u32,
    pub iterations: u32,
    pub lanes: u32,
}

impl Default for Cost {
    /// 19 MiB, two iterations, one lane: the parameters for Argon2id in the
    /// Password Storage Cheat Sheet of OWASP.
    fn default() -> Self {
        Self {
            memory_kib: 19 * 1024,
            iterations: 2,
            lanes: 1,
        }
    }
}

/// A record that costs more is not tried, unless the cost of today is as high:
/// whoever can write records could keep the server busy with one.
const HIGHEST: Cost = Cost {
    memory_kib: 256 * 1024,
    iterations: 16,
    lanes: 16,
};

/// Where the records are. A record is text in one line.
///
/// The functions may wait for a disk: they are called where that holds up
/// nobody else. A program that keeps users on disk implements this trait.
pub trait PasswordRecords: Send + Sync {
    fn get(&self, realm: &str, user: Uuid) -> io::Result<Option<String>>;

    /// Keeps `record`, in the place of the one that is there.
    fn put(&self, realm: &str, user: Uuid, record: &str) -> io::Result<()>;

    /// Keeps `new` if the record is `old` still, in one step, and says whether
    /// it was. So a record that is made anew does not take the place of a
    /// password that was set meanwhile.
    fn replace(&self, realm: &str, user: Uuid, old: &str, new: &str) -> io::Result<bool>;

    fn remove(&self, realm: &str, user: Uuid) -> io::Result<()>;
}

#[derive(Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("the password is empty")]
    Empty,
    #[error("the password has more than {LONGEST} octets")]
    TooLong,
    #[error("too many passwords are being checked, try again")]
    Busy,
    #[error("there is no such user")]
    NoUser,
    #[error("the record of a password cannot be read or kept: {0}")]
    Records(#[from] io::Error),
    #[error("Argon2 does not take this cost: {0}")]
    Cost(String),
    #[error("the password cannot be hashed: {0}")]
    Hash(String),
}

/// The passwords of the users of all realms.
#[derive(Clone)]
pub struct Passwords {
    records: Arc<dyn PasswordRecords>,
    cost: Cost,
    /// See [`at_once`].
    places: Arc<Semaphore>,
    /// The ones that run, and those that wait.
    room: Arc<Semaphore>,
    /// When it was last in the log that there is no room.
    full: Arc<OnceAMinute>,
}

impl Default for Passwords {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl Passwords {
    pub fn new(records: Arc<dyn PasswordRecords>, cost: Cost) -> Result<Self, PasswordError> {
        let places = at_once();
        let passwords = Self {
            records,
            cost,
            places: Arc::new(Semaphore::new(places)),
            room: Arc::new(Semaphore::new(places * (1 + WAITING))),
            full: Arc::default(),
        };
        passwords.function()?;
        Ok(passwords)
    }

    /// The same for other records. Both together have the places of one.
    pub fn with_records(&self, records: Arc<dyn PasswordRecords>) -> Self {
        Self {
            records,
            ..self.clone()
        }
    }

    /// Records that end with the process.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(InMemory::default()), Cost::default())
            .expect("Argon2 takes the default cost")
    }

    /// Sets the password of a user.
    pub async fn set(&self, realm: &str, user: Uuid, password: &str) -> Result<(), PasswordError> {
        if password.is_empty() {
            return Err(PasswordError::Empty);
        }
        if password.len() > LONGEST {
            return Err(PasswordError::TooLong);
        }
        let (this, realm) = (self.clone(), realm.to_owned());
        let password = one_form(password);
        self.apart(move || {
            let record = this.record(&password)?;
            Ok(this.records.put(&realm, user, &record)?)
        })
        .await?
    }

    /// Whether `password` is the one of the user. A record with other
    /// parameters than the ones of today is made anew if it is.
    ///
    /// For a user without a record this takes as long as for a wrong password.
    /// An error is not an answer about the password: [`PasswordError::Busy`]
    /// for whoever cannot wait, [`PasswordError::Records`] when the record
    /// cannot be read.
    pub async fn check(
        &self,
        realm: &str,
        user: Uuid,
        password: &str,
    ) -> Result<bool, PasswordError> {
        if password.is_empty() || password.len() > LONGEST {
            return Ok(false);
        }
        let (this, realm) = (self.clone(), realm.to_owned());
        let password = one_form(password);
        self.apart(move || this.compare(&realm, user, &password))
            .await?
    }

    /// Writes to the log why a sign-in was not checked. That too many come is
    /// one line a minute.
    pub(crate) fn write_to_log(&self, error: &PasswordError) {
        if !matches!(error, PasswordError::Busy) || self.full.is_time() {
            tracing::warn!(%error, "a sign-in was not checked");
        }
    }

    pub async fn remove(&self, realm: &str, user: Uuid) -> Result<(), PasswordError> {
        let (this, realm) = (self.clone(), realm.to_owned());
        // It costs nothing, so it does not wait for a place.
        tokio::task::spawn_blocking(move || Ok(this.records.remove(&realm, user)?))
            .await
            .unwrap_or_else(|e| Err(PasswordError::Hash(e.to_string())))
    }

    /// Runs `work` where it does not hold up other requests, when there is a
    /// place for it.
    async fn apart<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, PasswordError> {
        let room = self.room.clone().try_acquire_owned();
        let room = room.map_err(|_| PasswordError::Busy)?;
        let place = self.places.clone().acquire_owned().await;
        let place = place.map_err(|e| PasswordError::Hash(e.to_string()))?;
        tokio::task::spawn_blocking(move || {
            let done = work();
            drop((place, room));
            done
        })
        .await
        .map_err(|e| PasswordError::Hash(e.to_string()))
    }

    fn function(&self) -> Result<Argon2<'static>, PasswordError> {
        let Cost {
            memory_kib,
            iterations,
            lanes,
        } = self.cost;
        let params = Params::new(memory_kib, iterations, lanes, None)
            .map_err(|e| PasswordError::Cost(e.to_string()))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }

    fn record(&self, password: &str) -> Result<String, PasswordError> {
        // With a salt from the random source of the operating system.
        self.function()?
            .hash_password(password.as_bytes())
            .map(|record| record.to_string())
            .map_err(|e| PasswordError::Hash(e.to_string()))
    }

    fn compare(&self, realm: &str, user: Uuid, password: &str) -> Result<bool, PasswordError> {
        let stored = self.records.get(realm, user)?;
        let record = stored.as_deref().and_then(|text| {
            let record = self.read(text);
            if record.is_none() {
                tracing::error!(%realm, %user, "the record of a password is not one of this server");
            }
            Some((text, record?))
        });
        let Some((text, (record, cost))) = record else {
            // The time of a wrong password, and nothing else.
            let _ = self.record(password);
            return Ok(false);
        };
        let right = match Argon2::default().verify_password(password.as_bytes(), &record) {
            Ok(()) => true,
            Err(argon2::password_hash::Error::PasswordInvalid) => false,
            Err(error) => return Err(PasswordError::Hash(error.to_string())),
        };
        if right && cost != self.cost {
            let renewed = self
                .record(password)
                .and_then(|new| Ok(self.records.replace(realm, user, text, &new)?));
            if let Err(error) = renewed {
                // The old one is good still.
                tracing::warn!(%realm, %user, %error, "the record of a password stays an old one");
            }
        }
        Ok(right)
    }

    /// The record in `text`, if it is one that [`Self::record`] has made, now
    /// or with another cost.
    fn read(&self, text: &str) -> Option<(PasswordHash, Cost)> {
        let record = PasswordHash::new(text).ok()?;
        let params = Params::try_from(&record).ok()?;
        let cost = Cost {
            memory_kib: params.m_cost(),
            iterations: params.t_cost(),
            lanes: params.p_cost(),
        };
        let affordable = cost.memory_kib <= HIGHEST.memory_kib.max(self.cost.memory_kib)
            && cost.iterations <= HIGHEST.iterations.max(self.cost.iterations)
            && cost.lanes <= HIGHEST.lanes.max(self.cost.lanes);
        let ours = record.algorithm.as_str() == "argon2id"
            && record.version == Some(Version::V0x13.into())
            && record.salt.is_some()
            && record.hash.as_ref().map(|hash| hash.len()) == Some(Params::DEFAULT_OUTPUT_LEN);
        (ours && affordable).then_some((record, cost))
    }
}

/// `password` in the one form that is hashed. Whoever counts its characters, or
/// compares it with another one, does it in this form.
pub(crate) fn one_form(password: &str) -> Zeroizing<String> {
    // The blanks of Unicode, category Zs.
    let blank = |c: char| match c {
        '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => {
            ' '
        }
        other => other,
    };
    // With room for all of it, so that no part stays behind in memory when
    // the text grows: three times the length is the most NFC makes of one.
    let mut form = Zeroizing::new(String::with_capacity(3 * password.len()));
    form.extend(password.chars().map(blank).nfc());
    form
}

#[derive(Default)]
struct InMemory(Mutex<HashMap<(String, Uuid), String>>);

impl InMemory {
    fn all(&self) -> MutexGuard<'_, HashMap<(String, Uuid), String>> {
        // Every change is one call, so there is none that is half done.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PasswordRecords for InMemory {
    fn get(&self, realm: &str, user: Uuid) -> io::Result<Option<String>> {
        Ok(self.all().get(&(realm.to_owned(), user)).cloned())
    }

    fn put(&self, realm: &str, user: Uuid, record: &str) -> io::Result<()> {
        self.all().insert((realm.to_owned(), user), record.into());
        Ok(())
    }

    fn replace(&self, realm: &str, user: Uuid, old: &str, new: &str) -> io::Result<bool> {
        let mut all = self.all();
        let record = all.get_mut(&(realm.to_owned(), user));
        let Some(record) = record.filter(|record| *record == old) else {
            return Ok(false);
        };
        *record = new.into();
        Ok(true)
    }

    fn remove(&self, realm: &str, user: Uuid) -> io::Result<()> {
        self.all().remove(&(realm.to_owned(), user));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycloak::user::UserStore;
    use crate::log_lines::Lines;

    /// The server has other work than passwords.
    #[test]
    fn half_of_the_processors_is_for_passwords() {
        let all = std::thread::available_parallelism().map_or(1, usize::from);
        let one = Passwords::in_memory();
        assert_eq!(one.places.available_permits(), (all / 2).max(1));
        let other = one.with_records(Arc::new(InMemory::default()));
        assert!(Arc::ptr_eq(&one.places, &other.places));
    }

    struct Unreadable;

    impl PasswordRecords for Unreadable {
        fn get(&self, _: &str, _: Uuid) -> io::Result<Option<String>> {
            Err(io::Error::other("the disk is away"))
        }
        fn put(&self, _: &str, _: Uuid, _: &str) -> io::Result<()> {
            Ok(())
        }
        fn replace(&self, _: &str, _: Uuid, _: &str, _: &str) -> io::Result<bool> {
            Ok(false)
        }
        fn remove(&self, _: &str, _: Uuid) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_log_says_why_a_sign_in_was_not_checked() {
        let (lines, _guard) = Lines::here();
        let passwords = Passwords::new(Arc::new(Unreadable), Cost::default()).expect("a cost");
        let users = UserStore::with_passwords(passwords.clone());
        for _ in 0..3 {
            let answer = users.sign_in("r", "alice", "pw").await;
            assert!(matches!(answer, Err(PasswordError::Records(_))));
        }
        assert_eq!(lines.with("the disk is away"), 3);

        // Too many at once is one line a minute, whoever comes.
        let all = passwords.room.available_permits() as u32;
        let _all = passwords.room.clone().acquire_many_owned(all).await;
        for _ in 0..20 {
            let answer = users.clone().sign_in("r", "alice", "pw").await;
            assert!(matches!(answer, Err(PasswordError::Busy)));
        }
        assert_eq!(lines.with("too many passwords"), 1);
    }
}
