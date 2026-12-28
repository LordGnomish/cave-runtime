// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The people who use the server, and their sessions.
//!
//! They are in the data folder ([`PEOPLE`]), in a file that only the user reads
//! whom the server runs as. The first start makes an administrator and writes
//! the password into another file there ([`FIRST_SIGN_IN`]).
//!
//! A person who signs in gets a session, and the token names it. The server has
//! the list of the sessions that go on, and a token whose session is not in it
//! is not good. So a session is over when it is taken out of the list:
//!
//! - when the person signs out, there or everywhere;
//! - when their password or their roles change, or they are disabled or
//!   removed, or lose their account at a provider. That ends all of theirs;
//! - when its time is over, or there are more than [`MOST_SESSIONS`].
//!
//! The list is in the same file, so all of this holds after a restart, and for
//! every server that has the same folder. **Servers with folders of their own
//! know nothing of each other**: each has its own people, and a session of one
//! is none at another, also if they sign with the same key (`CAVE_JWT_SECRET`).
//! Whoever signs in at one is not signed in at another.
//!
//! A token of a program names no session ([`Gate::read`]) and is good until it
//! ends.

mod gate;
mod kept;
mod rules;

pub use crate::somebody::{Holder, Somebody};
pub use gate::Gate;
pub use kept::{Account, FIRST_SIGN_IN, Kind, MOST_SESSIONS, PEOPLE, Session};
pub use rules::LEAST_CHARACTERS;

use crate::checks::OnceAMinute;
use crate::jwt_middleware::JwtClaims;
pub use crate::kept_file::KeptError;
use crate::passwords::{Cost, PasswordError, PasswordRecords, Passwords, one_form};
use crate::private_file;
use chrono::Utc;
use kept::{Keeper, Kept, Person};
use rand::{RngCore, rngs::OsRng};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use uuid::Uuid;

/// What [`Passwords`] calls the place where these people are.
const REALM: &str = "cave-runtime";
/// The name of the administrator that the first start makes.
pub const FIRST: &str = "admin";

#[derive(Debug, thiserror::Error)]
pub enum PeopleError {
    #[error("there is nobody with this name")]
    NoSuchPerson,
    #[error("there is somebody with this name")]
    NameTaken,
    #[error("somebody else has this account")]
    AccountTaken,
    #[error("{0}")]
    Invalid(String),
    #[error("nobody would be left who can do this: another platform_admin has to be there first")]
    LastAdministrator,
    #[error("the name or the password is not right")]
    Wrong,
    /// Too many passwords are checked or set at the moment.
    #[error("too many passwords are being checked, try again")]
    Busy,
    #[error("the people: {0}")]
    Kept(#[from] KeptError),
    #[error("the password: {0}")]
    Password(PasswordError),
    #[error("it was not done: {0}")]
    NotDone(String),
}

impl From<PasswordError> for PeopleError {
    fn from(error: PasswordError) -> Self {
        match error {
            PasswordError::Busy => Self::Busy,
            error => Self::Password(error),
        }
    }
}

/// Somebody who is added.
#[derive(Clone)]
pub struct NewPerson {
    pub name: String,
    /// Can be empty.
    pub email: String,
    pub roles: Vec<String>,
    /// The tenant that the roles that begin with `tenant` are for.
    pub tenant: Option<String>,
    pub password: String,
}

impl fmt::Debug for NewPerson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewPerson")
            .field("name", &self.name)
            .field("email", &self.email)
            .field("roles", &self.roles)
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

/// How many there are, for whoever watches the server.
#[derive(Debug, Clone, Copy, Default)]
pub struct Numbers {
    pub people: usize,
    /// The sessions that go on.
    pub portal: usize,
    pub registry: usize,
}

/// What is known of a person, without the password.
#[derive(Debug, Clone, Serialize)]
pub struct About {
    pub name: String,
    pub email: String,
    pub roles: Vec<String>,
    pub tenant: Option<String>,
    pub disabled: bool,
    pub account: Option<Account>,
    pub added: i64,
    /// How many sessions go on.
    pub sessions: usize,
}

/// A person whose password was right. With `holder.session` it is one who is
/// signed in.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub claims: JwtClaims,
    pub holder: Holder,
    /// Whether the password is the one that the first start has made.
    pub has_first_password: bool,
}

impl From<SignedIn> for Somebody {
    fn from(SignedIn { claims, holder, .. }: SignedIn) -> Self {
        Self {
            claims,
            holder: Some(holder),
        }
    }
}

/// How the end of a session moves while somebody uses it.
#[derive(Debug, Clone, Copy)]
pub struct Sliding {
    /// How long it goes on when nobody uses it.
    pub idle: Duration,
    /// How long it goes on at most, however often it is used.
    pub most: Duration,
}

impl Sliding {
    /// When a session ends that is used `now`.
    fn end(&self, session: &Session, now: i64) -> i64 {
        let seconds = |time: Duration| time.as_secs() as i64;
        (now + seconds(self.idle)).min(session.began + seconds(self.most))
    }

    /// The end is on the disk, so it does not move with every request.
    fn step(&self) -> i64 {
        (self.idle.as_secs() / 32).max(1) as i64
    }
}

/// How long the registry takes a name and a password for that were right,
/// where there is no session. A token of it is good for less.
const WITHOUT_SESSION: i64 = 12 * 60 * 60;

#[derive(Clone)]
pub struct People {
    keeper: Arc<Keeper>,
    passwords: Passwords,
    maker: Maker,
    /// When the log last had that nobody is signed in.
    said: Arc<OnceAMinute>,
    /// One change at a time. Each of them can wait for another server, and would
    /// take a thread for that from those who look at passwords.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl People {
    /// The people in `folder`. If there are none yet, this makes an
    /// administrator, and returns the file that has the password.
    pub async fn open(folder: &Path) -> Result<(Self, Option<PathBuf>), PeopleError> {
        let folder = folder.to_owned();
        let keeper = Arc::new(apart(move || Keeper::in_folder(&folder)).await?);
        let passwords = Passwords::new(keeper.clone(), Cost::default());
        let passwords = passwords?;
        let people = Self {
            maker: Maker::beside(&passwords),
            said: Arc::default(),
            turn: Arc::default(),
            passwords,
            keeper,
        };
        let made = match people.keeper.is_there()? {
            true => None,
            false => people.first().await?,
        };
        people.keeper.now()?;
        Ok((people, made))
    }

    async fn first(&self) -> Result<Option<PathBuf>, PeopleError> {
        let password = random_password()?;
        let record = self.maker.record(&password).await?;
        let keeper = self.keeper.clone();
        apart(move || {
            let file = keeper.file(FIRST_SIGN_IN);
            let made = keeper.begin(|| {
                // First the password: without the people the next start makes
                // both anew.
                private_file::replace(&file, &format!("{password}\n")).map_err(|reason| {
                    PeopleError::Kept(KeptError::NotKept {
                        file: file.clone(),
                        reason,
                    })
                })?;
                let mut kept = Kept::default();
                kept.people.push(Person {
                    id: Uuid::new_v4(),
                    name: FIRST.into(),
                    email: String::new(),
                    roles: vec!["platform_admin".into()],
                    tenant: None,
                    disabled: false,
                    password: record,
                    has_first_password: true,
                    account: None,
                    added: Utc::now().timestamp(),
                    changes: 0,
                });
                Ok(kept)
            })?;
            Ok(made.then_some(file))
        })
        .await
    }

    pub fn list(&self) -> Result<Vec<About>, PeopleError> {
        let kept = self.keeper.now()?;
        let now = Utc::now().timestamp();
        let about = |person: &Person| About {
            name: person.name.clone(),
            email: person.email.clone(),
            roles: person.roles.clone(),
            tenant: person.tenant.clone(),
            disabled: person.disabled,
            account: person.account.clone(),
            added: person.added,
            sessions: (kept.sessions.iter())
                .filter(|session| session.person == person.id && session.ends > now)
                .count(),
        };
        Ok(kept.people.iter().map(about).collect())
    }

    pub fn numbers(&self) -> Result<Numbers, PeopleError> {
        let kept = self.keeper.now()?;
        let now = Utc::now().timestamp();
        let of = |kind| {
            let goes_on = |session: &&Session| session.kind == kind && session.ends > now;
            kept.sessions.iter().filter(goes_on).count()
        };
        Ok(Numbers {
            people: kept.people.len(),
            portal: of(Kind::Portal),
            registry: of(Kind::Registry),
        })
    }

    /// The sessions of a person that go on.
    pub fn sessions(&self, name: &str) -> Result<Vec<Session>, PeopleError> {
        let kept = self.keeper.now()?;
        let person = kept.named(name).ok_or(PeopleError::NoSuchPerson)?;
        let now = Utc::now().timestamp();
        let theirs = |session: &&Session| session.person == person.id && session.ends > now;
        Ok(kept.sessions.iter().filter(theirs).cloned().collect())
    }

    // ── Changes ─────────────────────────────────────────────────────────────

    pub async fn add(&self, new: NewPerson) -> Result<(), PeopleError> {
        rules::name(&new.name)?;
        rules::email(&new.email)?;
        let roles = rules::roles(&new.roles, new.tenant.as_deref())?;
        rules::password(&new.name, &new.password)?;
        // Before the work with the password; it is asked again below.
        if self.keeper.now()?.named(&new.name).is_some() {
            return Err(PeopleError::NameTaken);
        }
        let password = self.maker.record(&new.password).await?;
        self.change(move |kept| {
            if kept.named(&new.name).is_some() {
                return Err(PeopleError::NameTaken);
            }
            kept.people.push(Person {
                id: Uuid::new_v4(),
                name: new.name,
                email: new.email,
                roles,
                tenant: new.tenant,
                disabled: false,
                password,
                has_first_password: false,
                account: None,
                added: Utc::now().timestamp(),
                changes: 0,
            });
            Ok(())
        })
        .await
    }

    pub async fn set_password(&self, name: &str, password: &str) -> Result<(), PeopleError> {
        let id = self.id(name)?;
        rules::password(name, password)?;
        let record = self.maker.record(password).await?;
        self.in_turn(move |keeper| keeper.set_record(id, &record, None))
            .await
    }

    /// Sets the password of somebody who has the present one.
    pub async fn change_own_password(
        &self,
        name: &str,
        present: &str,
        password: &str,
    ) -> Result<(), PeopleError> {
        let signed_in = self.sign_in(name, present).await?;
        let signed_in = signed_in.ok_or(PeopleError::Wrong)?;
        self.replace_password(&signed_in, present, password).await
    }

    /// Sets the password of somebody whose present one was right, unless the
    /// person has changed since.
    pub async fn replace_password(
        &self,
        signed_in: &SignedIn,
        present: &str,
        password: &str,
    ) -> Result<(), PeopleError> {
        if one_form(present) == one_form(password) {
            let why = "the new password is the present one";
            return Err(PeopleError::Invalid(why.into()));
        }
        rules::password(&signed_in.claims.sub, password)?;
        let record = self.maker.record(password).await?;
        let holder = signed_in.holder.clone();
        self.in_turn(move |keeper| keeper.set_record(holder.person, &record, Some(holder.changes)))
            .await
    }

    pub async fn set_roles(
        &self,
        name: &str,
        roles: Vec<String>,
        tenant: Option<String>,
    ) -> Result<(), PeopleError> {
        let name = name.to_owned();
        self.change(move |kept| {
            let person = kept.named_mut(&name)?;
            let roles = rules::roles(&roles, tenant.as_deref())?;
            (person.roles, person.tenant) = (roles, tenant);
            let id = person.id;
            kept.changed(id);
            has_administrator(kept)
        })
        .await
    }

    pub async fn set_disabled(&self, name: &str, disabled: bool) -> Result<(), PeopleError> {
        let name = name.to_owned();
        self.change(move |kept| {
            let person = kept.named_mut(&name)?;
            person.disabled = disabled;
            let id = person.id;
            if disabled {
                kept.changed(id);
            }
            has_administrator(kept)
        })
        .await
    }

    pub async fn remove(&self, name: &str) -> Result<(), PeopleError> {
        let name = name.to_owned();
        let keeper = self.keeper.clone();
        let removed = self.change(move |kept| {
            let person = kept.named_mut(&name)?;
            let (id, first) = (person.id, person.has_first_password);
            kept.people.retain(|person| person.id != id);
            kept.end_all_of(id);
            has_administrator(kept)?;
            Ok(first)
        });
        if removed.await? {
            keeper.remove_first_password();
        }
        Ok(())
    }

    // ── Sessions ────────────────────────────────────────────────────────────

    /// Who has this name and this password. It takes as long for a name that
    /// is not there. The person has no session yet.
    pub async fn sign_in(
        &self,
        name: &str,
        password: &str,
    ) -> Result<Option<SignedIn>, PeopleError> {
        // Whoever is changed after this does not get a session from it.
        let kept = self.keeper.now()?;
        let person = kept.named(name);
        let id = person.map_or(Uuid::nil(), |person| person.id);
        let right = self.passwords.check(REALM, id, password).await;
        if let Err(error @ PasswordError::Busy) = &right {
            self.passwords.write_to_log(error);
        }
        let right = right?;
        Ok(person.filter(|_| right).and_then(without_session))
    }

    /// Who has this account at a provider, which has said so a moment ago. The
    /// person has no session yet.
    pub fn with_account(&self, account: &Account) -> Result<Option<SignedIn>, PeopleError> {
        let kept = self.keeper.now()?;
        Ok(kept.with_account(account).and_then(without_session))
    }

    /// Gives whoever is signed in an account at a provider, in the place of the
    /// one they had.
    pub async fn link(&self, holder: &Holder, account: Account) -> Result<(), PeopleError> {
        if account.issuer.is_empty() || account.subject.is_empty() {
            let why = "an account has an issuer and a subject";
            return Err(PeopleError::Invalid(why.into()));
        }
        let holder = holder.clone();
        self.change(move |kept| {
            let id = still(kept, &holder).ok_or(PeopleError::NoSuchPerson)?.id;
            if kept
                .with_account(&account)
                .is_some_and(|other| other.id != id)
            {
                return Err(PeopleError::AccountTaken);
            }
            let person = kept.people.iter_mut().find(|person| person.id == id);
            person.ok_or(PeopleError::NoSuchPerson)?.account = Some(account);
            Ok(())
        })
        .await
    }

    /// Takes the account away, and ends all sessions of the person.
    pub async fn unlink(&self, name: &str) -> Result<(), PeopleError> {
        let name = name.to_owned();
        self.change(move |kept| {
            let person = kept.named_mut(&name)?;
            person.account = None;
            let id = person.id;
            kept.changed(id);
            Ok(())
        })
        .await
    }

    /// Begins a session for somebody whose password was right. `None` if the
    /// person has changed since.
    pub async fn begin(
        &self,
        signed_in: &SignedIn,
        kind: Kind,
        lifetime: Duration,
        from: &str,
    ) -> Result<Option<SignedIn>, PeopleError> {
        let holder = signed_in.holder.clone();
        let from = from.to_owned();
        self.change(move |kept| {
            let Some(person) = still(kept, &holder) else {
                return Ok(None);
            };
            let began = Utc::now().timestamp();
            let session = Session {
                id: Uuid::new_v4(),
                person: person.id,
                kind,
                began,
                ends: began + lifetime.as_secs() as i64,
                from,
            };
            let signed_in = SignedIn {
                claims: claims(person, session.ends),
                holder: Holder {
                    session: Some(session.id),
                    ..holder
                },
                has_first_password: person.has_first_password,
            };
            kept.sessions.push(session);
            Ok(Some(signed_in))
        })
        .await
    }

    /// Whether [`Self::go_on`] would move the end of the session of `holder` by
    /// `step` or more.
    pub fn is_due(&self, holder: &Holder, how: &Sliding) -> bool {
        let Ok(kept) = self.keeper.now() else {
            return false;
        };
        let session = holder.session.and_then(|id| kept.session(id));
        let now = Utc::now().timestamp();
        session.is_some_and(|session| {
            session.kind == Kind::Portal && how.end(session, now) - session.ends >= how.step()
        })
    }

    /// Moves the end of a session that is in use. `None` if it is over.
    pub async fn go_on(
        &self,
        holder: &Holder,
        how: Sliding,
    ) -> Result<Option<SignedIn>, PeopleError> {
        let holder = holder.clone();
        self.change(move |kept| {
            let Some(person) = still(kept, &holder).cloned() else {
                return Ok(None);
            };
            let is = |session: &&mut Session| holder.session == Some(session.id);
            let Some(session) = kept.sessions.iter_mut().find(is) else {
                return Ok(None);
            };
            session.ends = session.ends.max(how.end(session, Utc::now().timestamp()));
            Ok(Some(SignedIn {
                claims: claims(&person, session.ends),
                holder,
                has_first_password: person.has_first_password,
            }))
        })
        .await
    }

    /// Ends a session. One that is not there is over already.
    pub async fn end(&self, session: Uuid) -> Result<(), PeopleError> {
        self.change(move |kept| {
            kept.sessions.retain(|kept| kept.id != session);
            Ok(())
        })
        .await
    }

    /// Ends a session of the person who asks, and says whether there was one.
    pub async fn end_own(&self, holder: &Holder, session: Uuid) -> Result<bool, PeopleError> {
        let person = holder.person;
        self.change(move |kept| {
            let before = kept.sessions.len();
            let is = |kept: &Session| kept.id == session && kept.person == person;
            kept.sessions.retain(|kept| !is(kept));
            Ok(kept.sessions.len() < before)
        })
        .await
    }

    /// Ends all sessions of a person, and what the registry has given.
    pub async fn end_all(&self, name: &str) -> Result<(), PeopleError> {
        let name = name.to_owned();
        self.change(move |kept| {
            let id = kept.named_mut(&name)?.id;
            kept.changed(id);
            Ok(())
        })
        .await
    }

    /// What somebody may do now who has a token for `holder`, until `until`.
    /// `None` if the token is not good any more. An error is for the log.
    pub fn now(&self, holder: &Holder, until: i64) -> Option<JwtClaims> {
        let kept = self.keeper.now();
        let kept = kept
            .map_err(|error| {
                // Every request asks.
                if self.said.is_time() {
                    tracing::error!(%error, "nobody is signed in");
                }
            })
            .ok()?;
        still(&kept, holder).map(|person| claims(person, until))
    }

    fn id(&self, name: &str) -> Result<Uuid, PeopleError> {
        let kept = self.keeper.now()?;
        let person = kept.named(name).ok_or(PeopleError::NoSuchPerson)?;
        Ok(person.id)
    }

    async fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Kept) -> Result<T, PeopleError> + Send + 'static,
    ) -> Result<T, PeopleError> {
        self.in_turn(move |keeper| keeper.change(work)).await
    }

    /// Lets `work` change something when those before it are done. It goes on to
    /// its end also when whoever has asked for it is gone.
    async fn in_turn<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Keeper) -> Result<T, PeopleError> + Send + 'static,
    ) -> Result<T, PeopleError> {
        let turn = self.turn.clone().lock_owned();
        // As long as for the lock on the file.
        let turn = tokio::time::timeout(Duration::from_secs(10), turn).await;
        let turn = turn.map_err(|_| PeopleError::NotDone("others have waited before it".into()))?;
        let keeper = self.keeper.clone();
        apart(move || {
            let _turn = turn;
            work(&keeper)
        })
        .await
    }
}

/// The person a token is of, if it is good still.
fn still<'a>(kept: &'a Kept, holder: &Holder) -> Option<&'a Person> {
    let person = kept.with_id(holder.person)?;
    let same = !person.disabled && person.changes == holder.changes;
    let goes_on = holder.session.is_none_or(|id| {
        let session = kept.session(id);
        session.is_some_and(|session| session.person == person.id)
    });
    (same && goes_on).then_some(person)
}

/// The person, if they may sign in.
fn without_session(person: &Person) -> Option<SignedIn> {
    let until = Utc::now().timestamp() + WITHOUT_SESSION;
    (!person.disabled).then(|| SignedIn {
        claims: claims(person, until),
        holder: Holder {
            person: person.id,
            changes: person.changes,
            session: None,
        },
        has_first_password: person.has_first_password,
    })
}

fn claims(person: &Person, until: i64) -> JwtClaims {
    JwtClaims {
        sub: person.name.clone(),
        email: person.email.clone(),
        roles: person.roles.clone(),
        tenant_id: person.tenant.clone(),
        exp: usize::try_from(until).unwrap_or(0),
    }
}

fn has_administrator(kept: &Kept) -> Result<(), PeopleError> {
    let is = |person: &Person| !person.disabled && rules::is_administrator(&person.roles);
    match kept.people.iter().any(is) {
        true => Ok(()),
        false => Err(PeopleError::LastAdministrator),
    }
}

/// Runs `work`, which waits for the disk, where that holds up nobody else.
async fn apart<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, PeopleError> + Send + 'static,
) -> Result<T, PeopleError> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|e| Err(PeopleError::NotDone(e.to_string())))
}

/// 24 characters of 32 that nobody takes for another, 120 bits.
fn random_password() -> Result<String, PeopleError> {
    const CHARACTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = [0; 24];
    let filled = OsRng.try_fill_bytes(&mut bytes);
    filled.map_err(|e| PeopleError::NotDone(e.to_string()))?;
    let characters = bytes.map(|byte| char::from(CHARACTERS[usize::from(byte % 32)]));
    let groups = characters.chunks(6).map(String::from_iter);
    Ok(groups.collect::<Vec<_>>().join("-"))
}

/// Makes the record of a password, for a change that has more in it than the
/// record: a person is added with one, in one step.
#[derive(Clone)]
struct Maker {
    passwords: Passwords,
    made: Arc<Made>,
}

impl Maker {
    /// One that shares the places of `passwords`.
    fn beside(passwords: &Passwords) -> Self {
        let made = Arc::new(Made::default());
        Self {
            passwords: passwords.with_records(made.clone()),
            made,
        }
    }

    async fn record(&self, password: &str) -> Result<String, PeopleError> {
        let id = Uuid::new_v4();
        let made = self.passwords.set(REALM, id, password).await;
        made?;
        let record = self.made.records().remove(&id);
        record.ok_or_else(|| PeopleError::NotDone("there is no record".into()))
    }
}

/// The records that nobody has taken yet.
#[derive(Default)]
struct Made(Mutex<HashMap<Uuid, String>>);

impl Made {
    fn records(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PasswordRecords for Made {
    fn get(&self, _: &str, user: Uuid) -> io::Result<Option<String>> {
        Ok(self.records().get(&user).cloned())
    }

    fn put(&self, _: &str, user: Uuid, record: &str) -> io::Result<()> {
        self.records().insert(user, record.into());
        Ok(())
    }

    fn replace(&self, _: &str, user: Uuid, old: &str, new: &str) -> io::Result<bool> {
        let mut records = self.records();
        let record = records.get_mut(&user).filter(|record| *record == old);
        Ok(record.map(|record| *record = new.into()).is_some())
    }

    fn remove(&self, _: &str, user: Uuid) -> io::Result<()> {
        self.records().remove(&user);
        Ok(())
    }
}
