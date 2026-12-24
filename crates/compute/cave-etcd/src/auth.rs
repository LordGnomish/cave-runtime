// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may do what: users, roles, tokens and the decision about a request.
//!
//! The behaviour is that of etcd (Apache-2.0, Copyright The etcd
//! Authors): `server/auth/store.go`, `server/auth/range_perm_cache.go`,
//! `server/auth/simple_token.go`, `server/etcdserver/apply/auth.go`,
//! `server/etcdserver/txn/txn.go` and the checks in
//! `server/etcdserver/v3_server.go`. `AUTH.md` has the rule of each route.
//!
//! Every decision is one of the methods of [`Judge`]. It is made under the
//! lock of the auth state, and the request is carried out before that lock is
//! released. A change of a user or a role waits for the requests before it, and
//! those after it are decided by the new state. etcd carries requests out one
//! after another, and has to refuse one whose auth revision is old by then
//! (`ErrAuthOldRevision`); here that is left to a sign-in that is overtaken by
//! changes again and again.

use crate::auth_token::SimpleTokenIssuer;
use crate::error::{EtcdError, EtcdResult};
use crate::models::*;
use crate::pb::{self, request_op::Request};
use crate::store::{KvStore, Writer};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard};
use std::time::Duration;
use tokio::sync::{watch, Semaphore};

/// The user that administers the server, and the role that lets a user do so.
pub const ROOT_USER: &str = "root";
pub const ROOT_ROLE: &str = "root";

/// `--auth-token-ttl` of etcd.
const TOKEN_TTL: Duration = Duration::from_secs(300);

/// bcrypt reads no more than this; Go's refuses to hash a longer password.
const MAX_PASSWORD_BYTES: usize = 72;

/// How many requests with a password may be there at a time, the ones that are
/// being hashed included, and how many of them for one name. The next one is
/// refused: it would wait longer than anybody asks for a token.
const PASSWORDS_WAITING: usize = 128;
const PASSWORDS_OF_ONE_NAME: usize = 10;

/// How often a sign-in starts again when users or roles change under it.
const SIGN_IN_TRIES: usize = 10;

#[cfg(test)]
const BCRYPT_COST: u32 = 4;
#[cfg(not(test))]
const BCRYPT_COST: u32 = 12;

// ── Ranges of keys ────────────────────────────────────────────────────────

/// Keys from the first one to the second, which is not in it; `None`: no end.
type Span = (Vec<u8>, Option<Vec<u8>>);

/// The span a request or a permission names. Without an end it is the key
/// alone, which is all there is before the next key, `key\0`. An end of `\0`
/// is none (rules b1 to b3 in range_perm_cache.go).
fn span(key: &[u8], end: Option<&[u8]>) -> Span {
    let end = match end {
        None | Some(b"") => {
            let mut next = key.to_vec();
            next.push(0);
            Some(next)
        }
        Some(b"\0") => None,
        Some(end) => Some(end.to_vec()),
    };
    (key.to_vec(), end)
}

/// Whether `end` is not behind `other`.
fn ends_within(end: &Option<Vec<u8>>, other: &Option<Vec<u8>>) -> bool {
    match (end, other) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(end), Some(other)) => end <= other,
    }
}

/// `isValidPermissionRange`: a key, and an end behind it or none.
fn is_valid_permission(perm: &Permission) -> bool {
    let end = perm.range_end.as_deref().unwrap_or_default();
    !perm.key.is_empty() && (end.is_empty() || end == b"\0" || &*perm.key < end)
}

/// Permitted keys as spans that neither meet nor overlap, in order.
#[derive(Debug, Default)]
struct Spans(Vec<Span>);

impl Spans {
    fn merge(mut spans: Vec<Span>) -> Self {
        spans.sort();
        let mut merged: Vec<Span> = Vec::new();
        for (start, end) in spans {
            if let Some((_, last)) = merged.last_mut() {
                if last.as_ref().is_none_or(|last| start <= *last) {
                    if !ends_within(&end, last) {
                        *last = end;
                    }
                    continue;
                }
            }
            merged.push((start, end));
        }
        Spans(merged)
    }

    /// Whether every key of the span is in here. Where the spans are merged,
    /// one of them has it all or there is a gap.
    fn cover(&self, (start, end): &Span) -> bool {
        let behind = self.0.partition_point(|(key, _)| key <= start);
        let Some((_, last)) = behind.checked_sub(1).map(|i| &self.0[i]) else {
            return false;
        };
        last.as_ref().is_none_or(|last| start < last) && ends_within(end, last)
    }
}

// ── State ─────────────────────────────────────────────────────────────────

#[derive(Debug)]
struct User {
    account: AuthUser,
    /// The auth revision at which the password was set. What a user signed in
    /// for before that has ended.
    since: u64,
    read: Spans,
    write: Spans,
}

impl User {
    fn is_root(&self) -> bool {
        self.account.roles.iter().any(|role| role == ROOT_ROLE)
    }
}

/// Users, roles and whether they count.
#[derive(Debug)]
struct State {
    enabled: bool,
    /// Goes up with every change; etcd's starts at 1 too.
    revision: u64,
    users: BTreeMap<String, User>,
    roles: BTreeMap<String, AuthRole>,
}

/// What a data folder keeps of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSnapshot {
    pub enabled: bool,
    pub revision: u64,
    pub users: Vec<AuthUser>,
    pub roles: Vec<AuthRole>,
}

impl State {
    fn user(&mut self, name: &str) -> EtcdResult<&mut User> {
        self.users
            .get_mut(name)
            .ok_or_else(|| EtcdError::UserNotFound(name.to_string()))
    }

    fn role(&mut self, name: &str) -> EtcdResult<&mut AuthRole> {
        self.roles
            .get_mut(name)
            .ok_or_else(|| EtcdError::RoleNotFound(name.to_string()))
    }

    /// `refreshRangePermCache`: the permissions of each user, merged.
    fn refresh(&mut self) {
        for user in self.users.values_mut() {
            let (mut read, mut write) = (Vec::new(), Vec::new());
            let roles = user.account.roles.iter();
            for perm in roles
                .filter_map(|role| self.roles.get(role))
                .flat_map(|role| &role.key_permission)
            {
                let span = span(&perm.key, perm.range_end.as_deref());
                if perm.perm_type != PermType::Write {
                    read.push(span.clone());
                }
                if perm.perm_type != PermType::Read {
                    write.push(span);
                }
            }
            user.read = Spans::merge(read);
            user.write = Spans::merge(write);
        }
    }

    fn put_user(&mut self, account: AuthUser) {
        let user = User {
            since: self.revision,
            account,
            read: Spans::default(),
            write: Spans::default(),
        };
        self.users.insert(user.account.name.clone(), user);
    }

    /// The root user and the root role stay while they are what lets anyone
    /// administer the server.
    fn keeps(&self, is_root: bool) -> EtcdResult<()> {
        if self.enabled && is_root {
            return Err(EtcdError::InvalidAuthMgmt);
        }
        Ok(())
    }
}

/// Users, roles and tokens of a store.
pub(crate) struct AuthStore {
    state: RwLock<State>,
    tokens: SimpleTokenIssuer,
    /// Moves on with every change, for the watches that are open.
    changes: watch::Sender<u64>,
    /// The hash a password is compared with when there is no such user.
    nobody: OnceLock<String>,
    /// As many passwords are hashed at a time as there are processors.
    pub(crate) hashing: Arc<Semaphore>,
    /// How many are waiting for that, and hashing, by name.
    waiting: Mutex<HashMap<String, usize>>,
}

/// A place among those whose password is looked at.
struct Place {
    store: Arc<KvStore>,
    name: String,
}

impl Place {
    fn take(store: Arc<KvStore>, name: &str) -> EtcdResult<Self> {
        let mut waiting = store.auth.waiting();
        let of_this_name = waiting.get(name).copied().unwrap_or(0);
        if of_this_name >= PASSWORDS_OF_ONE_NAME
            || waiting.values().sum::<usize>() >= PASSWORDS_WAITING
        {
            return Err(EtcdError::TooManyRequests);
        }
        let name = name.to_string();
        waiting.insert(name.clone(), of_this_name + 1);
        drop(waiting);
        Ok(Self { store, name })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut waiting = self.store.auth.waiting();
        if let Some(n) = waiting.get_mut(&self.name) {
            *n -= 1;
            if *n == 0 {
                waiting.remove(&self.name);
            }
        }
    }
}

impl AuthStore {
    pub(crate) fn new() -> Self {
        let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
        Self {
            state: RwLock::new(State {
                enabled: false,
                revision: 1,
                users: BTreeMap::new(),
                roles: BTreeMap::new(),
            }),
            tokens: SimpleTokenIssuer::with_prefix(TOKEN_TTL, "etcd"),
            changes: watch::Sender::new(0),
            nobody: OnceLock::new(),
            hashing: Arc::new(Semaphore::new(processors)),
            waiting: Mutex::new(HashMap::new()),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// `AuthInfoFromCtx`: nobody without a token, an error with one that is
    /// not (or no longer) good.
    fn who(&self, state: &State, token: Option<&str>) -> EtcdResult<Option<Who>> {
        let Some(token) = token.filter(|_| state.enabled) else {
            return Ok(None);
        };
        let name = self
            .tokens
            .renew(token)
            .map_err(|_| EtcdError::InvalidToken)?;
        let user = state.users.get(&name).ok_or(EtcdError::InvalidToken)?;
        let since = user.since;
        Ok(Some(Who { name, since }))
    }

    fn nobody(&self) -> EtcdResult<&str> {
        if self.nobody.get().is_none() {
            let _ = self.nobody.set(hash_password("nobody")?);
        }
        Ok(self.nobody.get().map_or("", String::as_str))
    }
}

fn hash_password(password: &str) -> EtcdResult<String> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(EtcdError::PasswordTooLong);
    }
    bcrypt::hash(password, BCRYPT_COST).map_err(|e| EtcdError::Internal(e.to_string()))
}

// ── The decision ──────────────────────────────────────────────────────────

/// Who a request comes from.
#[derive(Debug, Clone)]
pub enum Caller {
    /// The server itself: it asks nobody.
    Server,
    /// A client, with the token it sent.
    Client(Option<String>),
}

/// A user who has signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Who {
    name: String,
    since: u64,
}

/// Decides about the request of one caller, in one state of users and roles.
pub struct Judge<'a> {
    /// `None` where nobody has to be asked.
    state: Option<&'a State>,
    who: Option<Who>,
    store: &'a KvStore,
}

impl Judge<'_> {
    /// The user, and `ErrUserEmpty` when there is none; `None` where every
    /// request is permitted.
    fn user(&self) -> EtcdResult<Option<&User>> {
        let Some(state) = self.state else {
            return Ok(None);
        };
        let who = self.who.as_ref().ok_or(EtcdError::UserEmpty)?;
        let user = state.users.get(&who.name).ok_or(EtcdError::InvalidToken)?;
        Ok(Some(user))
    }

    /// `requireAuthInfo`: any user.
    pub fn signed_in(&self) -> EtcdResult<()> {
        self.user().map(|_| ())
    }

    /// `IsAdminPermitted`: a user with the root role.
    pub fn root(&self) -> EtcdResult<()> {
        match self.user()? {
            Some(user) if !user.is_root() => Err(EtcdError::PermissionDenied),
            _ => Ok(()),
        }
    }

    /// `isOpPermitted`.
    fn keys(&self, key: &[u8], end: Option<&[u8]>, kind: PermType) -> EtcdResult<()> {
        let Some(user) = self.user()? else {
            return Ok(());
        };
        let span = span(key, end);
        let may = |spans: &Spans| user.is_root() || spans.cover(&span);
        let permitted = match kind {
            PermType::Read => may(&user.read),
            PermType::Write => may(&user.write),
            PermType::Readwrite => may(&user.read) && may(&user.write),
        };
        if permitted {
            Ok(())
        } else {
            Err(EtcdError::PermissionDenied)
        }
    }

    /// Reading a key, or the keys up to `end`.
    pub fn read(&self, key: &[u8], end: Option<&[u8]>) -> EtcdResult<()> {
        self.keys(key, end, PermType::Read)
    }

    /// Changing them.
    pub fn write(&self, key: &[u8], end: Option<&[u8]>) -> EtcdResult<()> {
        self.keys(key, end, PermType::Write)
    }

    /// A put. The key goes to a lease only if the user could revoke it.
    pub fn put(&self, req: &PutRequest) -> EtcdResult<()> {
        self.kv_put(&req.into())
    }

    pub fn kv_put(&self, req: &pb::PutRequest) -> EtcdResult<()> {
        let key = req.key.as_slice();
        self.write(key, None)?;
        if req.lease != 0 {
            self.write_lease(req.lease)?;
        }
        if req.prev_kv {
            self.read(key, None)?;
        }
        Ok(())
    }

    pub fn range(&self, req: &RangeRequest) -> EtcdResult<()> {
        self.kv_range(&req.into())
    }

    pub fn kv_range(&self, req: &pb::RangeRequest) -> EtcdResult<()> {
        self.read(&req.key, end_of(&req.range_end))
    }

    pub fn delete_range(&self, req: &DeleteRangeRequest) -> EtcdResult<()> {
        self.kv_delete_range(&req.into())
    }

    pub fn kv_delete_range(&self, req: &pb::DeleteRangeRequest) -> EtcdResult<()> {
        let (key, end) = (req.key.as_slice(), end_of(&req.range_end));
        self.write(key, end)?;
        if req.prev_kv {
            self.read(key, end)?;
        }
        Ok(())
    }

    /// `CheckTxnAuth`: what is compared, and both branches whichever is taken.
    /// A put in it asks for what a put alone does.
    pub fn txn(&self, req: &TxnRequest) -> EtcdResult<()> {
        self.kv_txn(&req.into())
    }

    pub fn kv_txn(&self, req: &pb::TxnRequest) -> EtcdResult<()> {
        self.signed_in()?;
        for compare in &req.compare {
            self.read(&compare.key, end_of(&compare.range_end))?;
        }
        let ops = req.success.iter().chain(&req.failure);
        for op in ops.filter_map(|op| op.request.as_ref()) {
            match op {
                Request::RequestRange(range) => self.kv_range(range)?,
                Request::RequestPut(put) => self.kv_put(put)?,
                Request::RequestDeleteRange(delete) => self.kv_delete_range(delete)?,
                Request::RequestTxn(txn) => self.kv_txn(txn)?,
            }
        }
        Ok(())
    }

    /// `checkLeasePuts`: ending or renewing a lease is a change of its keys.
    pub fn write_lease(&self, id: i64) -> EtcdResult<()> {
        self.signed_in()?;
        let keys = self.store.lease_keys(id);
        keys.iter().try_for_each(|k| self.write(k, None))
    }

    /// `checkLeaseTimeToLive`: the time is for every user, the keys for those
    /// who may read them.
    pub fn read_lease(&self, id: i64, with_keys: bool) -> EtcdResult<()> {
        self.signed_in()?;
        let keys = if with_keys {
            self.store.lease_keys(id)
        } else {
            Vec::new()
        };
        keys.iter().try_for_each(|k| self.read(k, None))
    }

    /// `checkLeaseLeases`: to read the keys of every lease.
    pub fn all_leases(&self) -> EtcdResult<()> {
        self.signed_in()?;
        let leases = self.store.lease_leases().leases;
        leases.iter().try_for_each(|l| self.read_lease(l.id, true))
    }

    /// `UserGet` in apply_auth.go: root, and the user.
    pub fn see_user(&self, name: &str) -> EtcdResult<()> {
        match self.user()? {
            Some(user) if user.account.name == name => Ok(()),
            _ => self.root(),
        }
    }

    /// `RoleGet` in apply_auth.go: root, and whoever has the role.
    pub fn see_role(&self, name: &str) -> EtcdResult<()> {
        match self.user()? {
            Some(user) if user.account.roles.iter().any(|role| role == name) => Ok(()),
            _ => self.root(),
        }
    }

    /// `authMaintenanceServer.Alarm`: every user sees them, root changes them.
    pub fn alarm(&self, req: &AlarmRequest) -> EtcdResult<()> {
        match req.action {
            AlarmAction::Get => self.signed_in(),
            AlarmAction::Activate | AlarmAction::Deactivate => self.root(),
        }
    }
}

/// The end of a range in a request, where an empty one is none.
pub(crate) fn end_of(end: &[u8]) -> Option<&[u8]> {
    Some(end).filter(|end| !end.is_empty())
}

/// A watch that is open, and who reads it.
pub struct Reader {
    /// `None` for the server itself.
    who: Option<Option<Who>>,
    key: Vec<u8>,
    end: Option<Vec<u8>>,
    changes: watch::Receiver<u64>,
}

impl Reader {
    /// Waits until users or roles have changed.
    pub async fn changed(&mut self) {
        if self.changes.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Whether the watch may go on. Costs nothing while nothing has changed.
    pub fn may_go_on(&mut self, store: &KvStore) -> EtcdResult<()> {
        if self.changes.has_changed().unwrap_or(false) {
            self.changes.mark_unchanged();
        } else {
            return Ok(());
        }
        self.decide(store)
    }

    /// Decides anew, whether or not a change has been seen.
    pub fn decide(&self, store: &KvStore) -> EtcdResult<()> {
        let state = store.auth.read();
        let Some(who) = self.who.as_ref().filter(|_| state.enabled) else {
            return Ok(());
        };
        if let Some(who) = who {
            let user = state.users.get(&who.name);
            if user.is_none_or(|user| user.since != who.since) {
                return Err(EtcdError::InvalidToken);
            }
        }
        let judge = Judge {
            state: Some(&state),
            who: who.clone(),
            store,
        };
        judge.read(&self.key, self.end.as_deref())
    }
}

// ── The store, asked ──────────────────────────────────────────────────────

impl KvStore {
    fn judge<'a>(&'a self, state: &'a State, caller: &Caller) -> EtcdResult<Judge<'a>> {
        let (state, who) = match caller {
            Caller::Client(token) if state.enabled => {
                (Some(state), self.auth.who(state, token.as_deref())?)
            }
            _ => (None, None),
        };
        let store = self;
        Ok(Judge { state, who, store })
    }

    /// Does `op` if `decide` permits it.
    pub fn read_as<T>(
        &self,
        caller: &Caller,
        decide: impl FnOnce(&Judge) -> EtcdResult<()>,
        op: impl FnOnce(&Self) -> EtcdResult<T>,
    ) -> EtcdResult<T> {
        let state = self.auth.read();
        decide(&self.judge(&state, caller)?)?;
        op(self)
    }

    /// Does `op`, with no other change of the store between the decision and
    /// the end of it.
    pub fn write_as<T>(
        &self,
        caller: &Caller,
        decide: impl FnOnce(&Judge) -> EtcdResult<()>,
        op: impl FnOnce(&Writer) -> EtcdResult<T>,
    ) -> EtcdResult<T> {
        let state = self.auth.read();
        let writer = self.writer();
        decide(&self.judge(&state, caller)?)?;
        op(&writer)
    }

    /// Whether a watch of `key` to `end` may be read by the caller, and what
    /// it takes to ask again later. `op` runs before anything can change.
    pub fn watch_as<T>(
        &self,
        caller: &Caller,
        key: &[u8],
        end: Option<&[u8]>,
        op: impl FnOnce(&Writer) -> T,
    ) -> EtcdResult<(T, Reader)> {
        let state = self.auth.read();
        let writer = self.writer();
        let judge = self.judge(&state, caller)?;
        judge.read(key, end)?;
        let reader = Reader {
            who: matches!(caller, Caller::Client(_)).then_some(judge.who),
            key: key.to_vec(),
            end: end.map(<[u8]>::to_vec),
            changes: self.auth.changes.subscribe(),
        };
        Ok((op(&writer), reader))
    }

    /// Changes users and roles, which root may. Tokens that `op` names end.
    fn change_auth(
        &self,
        caller: &Caller,
        op: impl FnOnce(&mut State) -> EtcdResult<Changed>,
    ) -> EtcdResult<()> {
        let mut state = self
            .auth
            .state
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        self.judge(&state, caller)?.root()?;
        match op(&mut state)? {
            Changed::Nothing => return Ok(()),
            Changed::Roles => {}
            Changed::TokensOf(name) => self.auth.tokens.revoke_user(&name),
            Changed::EveryToken => self.auth.tokens.revoke_all(),
        }
        state.refresh();
        self.auth.changes.send_modify(|n| *n += 1);
        Ok(())
    }

    // ── Enable, disable, sign in ──────────────────────────────────────────

    pub fn auth_enable(&self) -> EtcdResult<AuthEnableResponse> {
        self.auth_enable_as(&Caller::Server)
    }

    /// `AuthEnable`: needs a root user with the root role. Once enabled, doing
    /// it again is no error.
    pub fn auth_enable_as(&self, caller: &Caller) -> EtcdResult<AuthEnableResponse> {
        self.change_auth(caller, |state| {
            if state.enabled {
                return Ok(Changed::Nothing);
            }
            let root = state.users.get(ROOT_USER);
            if !root.ok_or(EtcdError::RootUserNotExist)?.is_root() {
                return Err(EtcdError::RootRoleNotExist);
            }
            state.enabled = true;
            Ok(Changed::EveryToken)
        })?;
        let header = self.header();
        Ok(AuthEnableResponse { header })
    }

    pub fn auth_disable(&self) -> EtcdResult<AuthDisableResponse> {
        self.auth_disable_as(&Caller::Server)
    }

    /// `AuthDisable`: ends every token.
    pub fn auth_disable_as(&self, caller: &Caller) -> EtcdResult<AuthDisableResponse> {
        self.change_auth(caller, |state| {
            if !state.enabled {
                return Ok(Changed::Nothing);
            }
            state.enabled = false;
            state.revision += 1;
            Ok(Changed::EveryToken)
        })?;
        let header = self.header();
        Ok(AuthDisableResponse { header })
    }

    /// `Authenticate` and `CheckPassword`. A wrong name takes as long as a wrong
    /// password, and the answer is the same.
    ///
    /// Hashing takes a while: in async code see [`KvStore::with_password`].
    pub fn authenticate(&self, req: &AuthenticateRequest) -> EtcdResult<AuthenticateResponse> {
        for _ in 0..SIGN_IN_TRIES {
            let (stored, revision) = {
                let state = self.auth.read();
                if !state.enabled {
                    return Err(EtcdError::AuthNotEnabled);
                }
                // A user without a password cannot sign in with one.
                let user = state.users.get(&req.name).map(|user| &user.account);
                let user = user.filter(|user| !user.no_password && !user.password.is_empty());
                (user.map(|user| user.password.clone()), state.revision)
            };
            let nobody = self.auth.nobody()?;
            let hash = stored.as_deref().unwrap_or(nobody);
            let right = bcrypt::verify(&req.password, hash).unwrap_or(false);
            if !right || stored.is_none() {
                return Err(EtcdError::InvalidPassword);
            }
            let state = self.auth.read();
            if state.enabled && state.revision == revision {
                // Tokens that nobody came back with are not kept.
                self.auth.tokens.sweep();
                return Ok(AuthenticateResponse {
                    header: self.header(),
                    token: self.auth.tokens.assign(&req.name, Vec::new()),
                });
            }
        }
        Err(EtcdError::AuthOldRevision)
    }

    /// Runs something that hashes a password of the user `name` where it holds
    /// up no other request, and not more of it at a time than there are
    /// processors. With too many before it, it is `ErrTooManyRequests`.
    pub async fn with_password<T: Send + 'static>(
        self: Arc<Self>,
        name: &str,
        op: impl FnOnce(&Self) -> EtcdResult<T> + Send + 'static,
    ) -> EtcdResult<T> {
        let internal = |e: &dyn std::fmt::Display| EtcdError::Internal(e.to_string());
        let place = Place::take(self.clone(), name)?;
        let turn = self.auth.hashing.clone().acquire_owned().await;
        let turn = turn.map_err(|e| internal(&e))?;
        tokio::task::spawn_blocking(move || {
            let _held = (turn, place);
            op(&self)
        })
        .await
        .map_err(|e| internal(&e))?
    }

    /// The time a token lives without being used, for those given from now on.
    pub fn set_auth_token_ttl(&self, ttl: Duration) {
        self.auth.tokens.set_ttl(ttl);
    }

    /// The auth revision: it goes up with every change of users and roles.
    pub fn auth_revision(&self) -> u64 {
        self.auth.read().revision
    }

    // ── Users ─────────────────────────────────────────────────────────────

    pub fn user_add(&self, req: &AuthUserAddRequest) -> EtcdResult<AuthUserAddResponse> {
        self.user_add_as(&Caller::Server, req)
    }

    pub fn user_add_as(
        &self,
        caller: &Caller,
        req: &AuthUserAddRequest,
    ) -> EtcdResult<AuthUserAddResponse> {
        // Hashing is for those who may add a user.
        self.read_as(caller, |judge| judge.root(), |_| Ok(()))?;
        self.add_user(caller, &req.name, Some(&req.password))
    }

    /// `UserAdd` with the option `no_password`: nobody signs in with a password
    /// as this user, whatever password is given later.
    pub fn user_add_without_password_as(
        &self,
        caller: &Caller,
        name: &str,
    ) -> EtcdResult<AuthUserAddResponse> {
        self.add_user(caller, name, None)
    }

    fn add_user(
        &self,
        caller: &Caller,
        name: &str,
        password: Option<&str>,
    ) -> EtcdResult<AuthUserAddResponse> {
        if name.is_empty() {
            // Who may not add a user is told that first.
            self.read_as(caller, |judge| judge.root(), |_| Ok(()))?;
            return Err(EtcdError::UserEmpty);
        }
        let account = AuthUser {
            name: name.to_string(),
            password: password.map(hash_password).transpose()?.unwrap_or_default(),
            no_password: password.is_none(),
            roles: Vec::new(),
        };
        self.change_auth(caller, |state| {
            if state.users.contains_key(name) {
                return Err(EtcdError::UserAlreadyExists(name.to_string()));
            }
            state.revision += 1;
            state.put_user(account);
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthUserAddResponse { header })
    }

    pub fn user_delete(&self, req: &AuthUserDeleteRequest) -> EtcdResult<AuthUserDeleteResponse> {
        self.user_delete_as(&Caller::Server, req)
    }

    pub fn user_delete_as(
        &self,
        caller: &Caller,
        req: &AuthUserDeleteRequest,
    ) -> EtcdResult<AuthUserDeleteResponse> {
        self.change_auth(caller, |state| {
            state.keeps(req.name == ROOT_USER)?;
            state.user(&req.name)?;
            state.users.remove(&req.name);
            state.revision += 1;
            Ok(Changed::TokensOf(req.name.clone()))
        })?;
        let header = self.header();
        Ok(AuthUserDeleteResponse { header })
    }

    pub fn user_change_password(
        &self,
        req: &AuthUserChangePasswordRequest,
    ) -> EtcdResult<AuthUserChangePasswordResponse> {
        self.user_change_password_as(&Caller::Server, req)
    }

    /// Ends the tokens the user has. An empty password is none, as it is for
    /// etcd: nobody signs in with it. A user that was added without a password
    /// stays so.
    pub fn user_change_password_as(
        &self,
        caller: &Caller,
        req: &AuthUserChangePasswordRequest,
    ) -> EtcdResult<AuthUserChangePasswordResponse> {
        self.read_as(caller, |judge| judge.root(), |_| Ok(()))?;
        let password = if req.password.is_empty() {
            String::new()
        } else {
            hash_password(&req.password)?
        };
        self.change_auth(caller, |state| {
            let since = state.revision + 1;
            let user = state.user(&req.name)?;
            if !user.account.no_password {
                user.account.password = password;
            }
            user.since = since;
            state.revision = since;
            Ok(Changed::TokensOf(req.name.clone()))
        })?;
        let header = self.header();
        Ok(AuthUserChangePasswordResponse { header })
    }

    pub fn user_get_as(
        &self,
        caller: &Caller,
        req: &AuthUserGetRequest,
    ) -> EtcdResult<AuthUserGetResponse> {
        self.read_as(caller, |judge| judge.see_user(&req.name), |_| Ok(()))?;
        self.user_get(req)
    }

    pub fn user_get(&self, req: &AuthUserGetRequest) -> EtcdResult<AuthUserGetResponse> {
        let user = self.auth_user(&req.name)?;
        Ok(AuthUserGetResponse {
            header: self.header(),
            roles: user.roles,
        })
    }

    /// The account of a user, with the hash of the password.
    pub(crate) fn auth_user(&self, name: &str) -> EtcdResult<AuthUser> {
        let state = self.auth.read();
        let user = state.users.get(name).map(|user| user.account.clone());
        user.ok_or_else(|| EtcdError::UserNotFound(name.to_string()))
    }

    pub fn user_list_as(&self, caller: &Caller) -> EtcdResult<AuthUserListResponse> {
        self.read_as(caller, |judge| judge.root(), |_| Ok(()))?;
        Ok(self.user_list())
    }

    pub fn user_list(&self) -> AuthUserListResponse {
        AuthUserListResponse {
            header: self.header(),
            users: self.auth.read().users.keys().cloned().collect(),
        }
    }

    pub fn user_grant_role(
        &self,
        req: &AuthUserGrantRoleRequest,
    ) -> EtcdResult<AuthUserGrantRoleResponse> {
        self.user_grant_role_as(&Caller::Server, req)
    }

    pub fn user_grant_role_as(
        &self,
        caller: &Caller,
        req: &AuthUserGrantRoleRequest,
    ) -> EtcdResult<AuthUserGrantRoleResponse> {
        self.change_auth(caller, |state| {
            state.user(&req.user)?;
            // The root role is there without having been added.
            if req.role != ROOT_ROLE {
                state.role(&req.role)?;
            }
            let roles = &mut state.user(&req.user)?.account.roles;
            let Err(place) = roles.binary_search(&req.role) else {
                return Ok(Changed::Nothing);
            };
            roles.insert(place, req.role.clone());
            state.revision += 1;
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthUserGrantRoleResponse { header })
    }

    pub fn user_revoke_role(
        &self,
        req: &AuthUserRevokeRoleRequest,
    ) -> EtcdResult<AuthUserRevokeRoleResponse> {
        self.user_revoke_role_as(&Caller::Server, req)
    }

    pub fn user_revoke_role_as(
        &self,
        caller: &Caller,
        req: &AuthUserRevokeRoleRequest,
    ) -> EtcdResult<AuthUserRevokeRoleResponse> {
        self.change_auth(caller, |state| {
            state.keeps(req.name == ROOT_USER && req.role == ROOT_ROLE)?;
            let roles = &mut state.user(&req.name)?.account.roles;
            let place = roles.iter().position(|role| *role == req.role);
            roles.remove(place.ok_or(EtcdError::RoleNotGranted)?);
            state.revision += 1;
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthUserRevokeRoleResponse { header })
    }

    // ── Roles ─────────────────────────────────────────────────────────────

    pub fn role_add(&self, req: &AuthRoleAddRequest) -> EtcdResult<AuthRoleAddResponse> {
        self.role_add_as(&Caller::Server, req)
    }

    pub fn role_add_as(
        &self,
        caller: &Caller,
        req: &AuthRoleAddRequest,
    ) -> EtcdResult<AuthRoleAddResponse> {
        self.change_auth(caller, |state| {
            if req.name.is_empty() {
                return Err(EtcdError::RoleEmpty);
            }
            if state.roles.contains_key(&req.name) {
                return Err(EtcdError::RoleAlreadyExists(req.name.clone()));
            }
            let role = AuthRole {
                name: req.name.clone(),
                key_permission: Vec::new(),
            };
            state.roles.insert(req.name.clone(), role);
            state.revision += 1;
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthRoleAddResponse { header })
    }

    pub fn role_delete(&self, req: &AuthRoleDeleteRequest) -> EtcdResult<AuthRoleDeleteResponse> {
        self.role_delete_as(&Caller::Server, req)
    }

    /// Takes the role from its users too.
    pub fn role_delete_as(
        &self,
        caller: &Caller,
        req: &AuthRoleDeleteRequest,
    ) -> EtcdResult<AuthRoleDeleteResponse> {
        self.change_auth(caller, |state| {
            state.keeps(req.role == ROOT_ROLE)?;
            state.role(&req.role)?;
            state.roles.remove(&req.role);
            for user in state.users.values_mut() {
                user.account.roles.retain(|role| *role != req.role);
            }
            state.revision += 1;
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthRoleDeleteResponse { header })
    }

    pub fn role_get_as(
        &self,
        caller: &Caller,
        req: &AuthRoleGetRequest,
    ) -> EtcdResult<AuthRoleGetResponse> {
        self.read_as(caller, |judge| judge.see_role(&req.role), |_| Ok(()))?;
        self.role_get(req)
    }

    /// The root role has every permission, whatever was granted to it.
    pub fn role_get(&self, req: &AuthRoleGetRequest) -> EtcdResult<AuthRoleGetResponse> {
        let role = self.auth.read().roles.get(&req.role).cloned();
        let role = role.ok_or_else(|| EtcdError::RoleNotFound(req.role.clone()))?;
        let perm = if role.name == ROOT_ROLE {
            vec![Permission {
                perm_type: PermType::Readwrite,
                key: Bytes::default(),
                range_end: Some("\0".into()),
            }]
        } else {
            role.key_permission
        };
        Ok(AuthRoleGetResponse {
            header: self.header(),
            name: role.name,
            perm,
        })
    }

    pub fn role_list_as(&self, caller: &Caller) -> EtcdResult<AuthRoleListResponse> {
        self.read_as(caller, |judge| judge.root(), |_| Ok(()))?;
        Ok(self.role_list())
    }

    pub fn role_list(&self) -> AuthRoleListResponse {
        AuthRoleListResponse {
            header: self.header(),
            roles: self.auth.read().roles.keys().cloned().collect(),
        }
    }

    pub fn role_grant_permission(
        &self,
        req: &AuthRoleGrantPermissionRequest,
    ) -> EtcdResult<AuthRoleGrantPermissionResponse> {
        self.role_grant_permission_as(&Caller::Server, req)
    }

    pub fn role_grant_permission_as(
        &self,
        caller: &Caller,
        req: &AuthRoleGrantPermissionRequest,
    ) -> EtcdResult<AuthRoleGrantPermissionResponse> {
        self.change_auth(caller, |state| {
            if !is_valid_permission(&req.perm) {
                return Err(EtcdError::InvalidAuthMgmt);
            }
            let perms = &mut state.role(&req.name)?.key_permission;
            perms.retain(|p| !is_for(p, &req.perm.key, &req.perm.range_end));
            perms.push(req.perm.clone());
            perms.sort_by(|a, b| (&a.key, &a.range_end).cmp(&(&b.key, &b.range_end)));
            state.revision += 1;
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthRoleGrantPermissionResponse { header })
    }

    pub fn role_revoke_permission(
        &self,
        req: &AuthRoleRevokePermissionRequest,
    ) -> EtcdResult<AuthRoleRevokePermissionResponse> {
        self.role_revoke_permission_as(&Caller::Server, req)
    }

    pub fn role_revoke_permission_as(
        &self,
        caller: &Caller,
        req: &AuthRoleRevokePermissionRequest,
    ) -> EtcdResult<AuthRoleRevokePermissionResponse> {
        self.change_auth(caller, |state| {
            let perms = &mut state.role(&req.role)?.key_permission;
            let before = perms.len();
            perms.retain(|p| !is_for(p, &req.key, &req.range_end));
            if perms.len() == before {
                return Err(EtcdError::PermissionNotGranted);
            }
            state.revision += 1;
            Ok(Changed::Roles)
        })?;
        let header = self.header();
        Ok(AuthRoleRevokePermissionResponse { header })
    }

    // ── For the server itself ─────────────────────────────────────────────

    /// Whether whoever has the token may read or change the key.
    pub fn check_auth_token(
        &self,
        token: Option<&str>,
        key: &[u8],
        perm: PermType,
    ) -> EtcdResult<()> {
        let caller = Caller::Client(token.map(str::to_string));
        self.read_as(&caller, |judge| judge.keys(key, None, perm), |_| Ok(()))
    }

    /// Whether the user could read or change the key, enabled or not.
    pub fn user_may(&self, name: &str, key: &[u8], perm: PermType) -> EtcdResult<bool> {
        let state = self.auth.read();
        let user = state.users.get(name);
        let since = user.map(|user| user.since);
        let since = since.ok_or_else(|| EtcdError::UserNotFound(name.to_string()))?;
        let name = name.to_string();
        let judge = Judge {
            state: Some(&state),
            who: Some(Who { name, since }),
            store: self,
        };
        match judge.keys(key, None, perm) {
            Ok(()) => Ok(true),
            Err(EtcdError::PermissionDenied) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn auth_is_enabled(&self) -> bool {
        self.auth.read().enabled
    }

    /// Changes whenever users or roles do.
    /// A number that goes up with every change of users and roles, and when
    /// signing in is turned on or off. The auth revision does not at each of them.
    pub fn auth_state(&self) -> u64 {
        *self.auth.changes.borrow()
    }

    pub(crate) fn auth_changes(&self) -> watch::Receiver<u64> {
        self.auth.changes.subscribe()
    }

    /// Users and roles for a data folder; `None` while there are none.
    pub fn auth_snapshot(&self) -> Option<AuthSnapshot> {
        let state = self.auth.read();
        if state.users.is_empty() && state.roles.is_empty() {
            return None;
        }
        Some(AuthSnapshot {
            enabled: state.enabled,
            revision: state.revision,
            users: state.users.values().map(|u| u.account.clone()).collect(),
            roles: state.roles.values().cloned().collect(),
        })
    }

    /// Takes over the users and roles of a data folder. Tokens do not outlive
    /// the server that gave them.
    pub fn restore_auth(&self, saved: AuthSnapshot) -> EtcdResult<()> {
        self.change_auth(&Caller::Server, |state| {
            state.enabled = saved.enabled;
            state.revision = saved.revision;
            state.users.clear();
            for mut account in saved.users {
                account.roles.sort();
                state.put_user(account);
            }
            let roles = saved.roles.into_iter();
            state.roles = roles.map(|role| (role.name.clone(), role)).collect();
            Ok(Changed::EveryToken)
        })
    }
}

/// Whether the permission is the one for this key or range. No end and an
/// empty one are the same.
fn is_for(perm: &Permission, key: &Bytes, end: &Option<Bytes>) -> bool {
    let end = end.as_deref().unwrap_or_default();
    perm.key == *key && perm.range_end.as_deref().unwrap_or_default() == end
}

/// What a change of users and roles has done.
enum Changed {
    Nothing,
    Roles,
    /// The tokens of this user end.
    TokensOf(String),
    EveryToken,
}
