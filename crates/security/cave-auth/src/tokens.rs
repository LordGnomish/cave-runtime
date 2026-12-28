// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Personal Access Token (PAT) and Service-to-Service token management.
//!
//! ## Token formats
//!
//! ```text
//! PAT:            cave_pat_<32 random bytes in base64url>
//! Service token:  cave_svc_<32 random bytes in base64url>
//! ```
//!
//! The raw token is returned ONCE on creation.  Only a SHA-256 hash is stored,
//! and an ID that has nothing in common with the token.
//!
//! ## Where they are
//!
//! In memory with [`TokenStore::new`], or in the file [`TOKENS`] of the data
//! folder with [`TokenStore::in_folder`]. Several stores can have one folder: a
//! change is on the disk when the function comes back, and counts for all of
//! them from then on. An error means that nothing has changed, but for one that
//! says so ([`TokensError::Kept`] has the text).
//!
//! ## Who has a token
//!
//! [`TokenStore::read`] is the one question for a program that takes tokens. A
//! token knows its owner by ID and has the roles of the time it was made, so
//! the program says when they change ([`TokenStore::set_roles`]), and when the
//! owner may not sign in any more ([`TokenStore::revoke_all_for_user`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use rand::{Rng, rand_core::UnwrapErr, rngs::SysRng};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::claims::resolve_permissions;
use crate::jwt_middleware::JwtClaims;
#[cfg(unix)]
use crate::kept_file::{KeptError, KeptFile};
use cave_core::types::CaveRole;

// ─── SHA-256 helper (ring) ────────────────────────────────────────────────────

fn sha256_hex(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

const PERSONAL: &str = "cave_pat_";
const SERVICE: &str = "cave_svc_";

/// A new token: `prefix` and 32 bytes from the random source of the operating
/// system, in base64url.
pub(crate) fn random_token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    UnwrapErr(SysRng).fill_bytes(&mut bytes);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

// ─── Token data models ────────────────────────────────────────────────────────

/// Scope controlling what a PAT can do: never more than its owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PATScope {
    /// What the roles of the owner allow
    Full,
    /// Restricted to specific module+action pairs, e.g. "cave-flags:write",
    /// as far as the roles of the owner allow them
    Limited(Vec<String>),
}

impl PATScope {
    /// The permissions of a token with this scope, whose owner has
    /// `user_permissions`. Both can have `*` and `<module>:*`.
    pub fn permissions(&self, user_permissions: &[String]) -> Vec<String> {
        match self {
            PATScope::Full => user_permissions.to_vec(),
            PATScope::Limited(scopes) => {
                let mut both: Vec<String> = scopes
                    .iter()
                    .flat_map(|scope| {
                        user_permissions.iter().filter_map(|held| {
                            // The narrower one of the two.
                            if covers(held, scope) {
                                Some(scope.clone())
                            } else if covers(scope, held) {
                                Some(held.clone())
                            } else {
                                None
                            }
                        })
                    })
                    .collect();
                both.sort();
                both.dedup();
                both
            }
        }
    }
}

/// Whether one of `permissions` stands for `permission`.
pub(crate) fn allow(permissions: &[String], permission: &str) -> bool {
    permissions.iter().any(|one| covers(one, permission))
}

/// Whether `wide` stands for `narrow` and maybe for more.
fn covers(wide: &str, narrow: &str) -> bool {
    wide == "*"
        || wide == narrow
        || wide
            .strip_suffix('*')
            .is_some_and(|module| module.ends_with(':') && narrow.starts_with(module))
}

/// Stored (hashed) record for a Personal Access Token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatEntry {
    pub token_id: Uuid,
    /// SHA-256 of the raw token string
    pub token_hash: String,
    pub cave_uid: Uuid,
    pub label: String,
    pub roles: Vec<CaveRole>,
    pub scope: PATScope,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub last_used: Option<DateTime<Utc>>,
    pub revoked: bool,
}

/// Claims extracted when a PAT is validated successfully.
#[derive(Debug, Clone)]
pub struct PatClaims {
    pub token_id: Uuid,
    pub cave_uid: Uuid,
    /// The roles of the owner for a full token. A limited one has none, since
    /// a role allows more than its scopes.
    pub roles: Vec<CaveRole>,
    /// Resolved permission strings
    pub scopes: Vec<String>,
    /// What is on a limited token, as it was asked for. What its owner may do
    /// by something else than a role ends there too.
    pub limits: Option<Vec<String>>,
    pub expires_at: DateTime<Utc>,
}

/// Stored record for a service-to-service token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceTokenEntry {
    pub token_id: Uuid,
    /// SHA-256 of the raw token string
    pub token_hash: String,
    pub service_name: String,
    /// Allowed module:action pairs, e.g. "cave-flags:read"
    pub scopes: Vec<String>,
    /// The role of the service, if it was given one
    #[serde(default)]
    pub role: Option<CaveRole>,
    pub expires_at: DateTime<Utc>,
    pub revoked: bool,
}

/// Claims extracted when a service token is validated.
#[derive(Debug, Clone)]
pub struct ServiceTokenClaims {
    pub token_id: Uuid,
    pub service_name: String,
    /// The role it was made with; without one it has its scopes alone
    pub role: Option<CaveRole>,
    /// Its scopes, and the permissions of its role
    pub scopes: Vec<String>,
    pub expires_at: DateTime<Utc>,
}

// ─── Token store ──────────────────────────────────────────────────────────────

/// The name of the file with the tokens.
pub const TOKENS: &str = "tokens.json";
/// How long the entry of a token stays that is over, for whoever asks what it
/// was.
const KEPT_AFTER_THE_END: Duration = Duration::days(30);
/// How exact the last use is kept: not every use is worth a new file.
const EXACT_TO: Duration = Duration::hours(1);
/// When a use is noted again that could not be noted.
const NOTED_AGAIN_AFTER: Duration = Duration::minutes(1);
/// The longest time a token is good for, in days.
pub const LONGEST_DAYS: i64 = 400;

/// Why a change was not kept.
#[derive(Debug, thiserror::Error)]
pub enum TokensError {
    #[cfg(unix)]
    #[error(transparent)]
    Kept(#[from] KeptError),
    #[error("a token is good for 0 to {LONGEST_DAYS} days")]
    Time,
    #[error("the change of a token did not come to its end: {0}")]
    Stopped(String),
}

/// All tokens, by the SHA-256 of the raw token.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Tokens {
    personal: BTreeMap<String, PatEntry>,
    service: BTreeMap<String, ServiceTokenEntry>,
}

enum Place {
    Memory(RwLock<Arc<Tokens>>),
    #[cfg(unix)]
    Folder(KeptFile<Tokens>),
}

/// Who has a token, for whatever takes it in the place of a session.
#[derive(Debug, Clone)]
pub struct TokenHolder {
    /// The user who has made a personal token
    pub owner: Option<Uuid>,
    /// What a session of the holder would say. A limited token gives no role.
    pub claims: JwtClaims,
    /// What is on the token, if that is a limit, see
    /// [`crate::auth_middleware::AuthContext::is_within_limits`]
    pub limits: Option<Vec<String>>,
}

/// Thread-safe store for PATs and service tokens.
#[derive(Clone)]
pub struct TokenStore {
    place: Arc<Place>,
    /// One change of this store at a time, so that those that wait for another
    /// server do not take all threads.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The tokens whose use is being noted, and from when on again.
    noting: Arc<Mutex<BTreeMap<String, DateTime<Utc>>>>,
}

impl Tokens {
    /// Takes out what was over long ago.
    fn tidy(&mut self) {
        let since = Utc::now() - KEPT_AFTER_THE_END;
        self.personal.retain(|_, entry| entry.expires_at > since);
        self.service.retain(|_, entry| entry.expires_at > since);
    }
}

/// When a token ends that is good for so many hours; `None` is too many.
fn end_after(now: DateTime<Utc>, hours: Option<i64>) -> Result<DateTime<Utc>, TokensError> {
    let hours = hours.filter(|hours| (0..=LONGEST_DAYS * 24).contains(hours));
    Ok(now + Duration::hours(hours.ok_or(TokensError::Time)?))
}

impl TokenStore {
    /// Tokens that end with the process.
    pub fn new(_signing_secret: &[u8]) -> Self {
        Self::at(Place::Memory(RwLock::default()))
    }

    fn at(place: Place) -> Self {
        Self {
            place: Arc::new(place),
            turn: Arc::default(),
            noting: Arc::default(),
        }
    }

    /// The tokens in `folder`, which is made if it is not there. A file that is
    /// damaged or open to others is an error.
    #[cfg(unix)]
    pub fn in_folder(folder: &std::path::Path) -> Result<Self, TokensError> {
        let name = TOKENS.trim_end_matches(".json");
        Ok(Self::at(Place::Folder(KeptFile::in_folder(folder, name)?)))
    }

    fn now(&self) -> Result<Arc<Tokens>, TokensError> {
        match &*self.place {
            Place::Memory(tokens) => {
                let tokens = tokens.read().unwrap_or_else(PoisonError::into_inner);
                Ok(tokens.clone())
            }
            #[cfg(unix)]
            Place::Folder(file) => Ok(file.now()?),
        }
    }

    /// The tokens there are, for the question whether one is good. With an
    /// error there are none; the file has written it to the log.
    fn good_ones(&self) -> Arc<Tokens> {
        self.now().unwrap_or_default()
    }

    /// Lets `work` change the tokens. It says whether it did. A change goes on
    /// to its end when the request that asked for it does not.
    async fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Tokens) -> (T, bool) + Send + 'static,
    ) -> Result<T, TokensError> {
        let turn = self.turn.clone().lock_owned();
        // As long as for the lock on the file.
        let turn = tokio::time::timeout(std::time::Duration::from_secs(10), turn).await;
        let turn = turn.map_err(|_| {
            let error = TokensError::Stopped("others wait before it".into());
            tracing::error!(%error, "a change was not made");
            error
        })?;
        let place = self.place.clone();
        let changed = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let work = |tokens: &mut Tokens| {
                tokens.tidy();
                work(tokens)
            };
            match &*place {
                Place::Memory(tokens) => {
                    let mut tokens = tokens.write().unwrap_or_else(PoisonError::into_inner);
                    Ok(work(Arc::make_mut(&mut tokens)).0)
                }
                #[cfg(unix)]
                Place::Folder(file) => Ok(file.change(work)?),
            }
        });
        changed
            .await
            .unwrap_or_else(|e| Err(TokensError::Stopped(e.to_string())))
    }

    /// Notes that a token was used at `now`, if the last use is not as new.
    /// Nobody waits for that, and it is left out if somebody else changes
    /// something at the moment.
    fn note_use(&self, entry: &PatEntry, now: DateTime<Utc>) {
        let is_old =
            move |last: Option<DateTime<Utc>>| last.is_none_or(|last| now - last > EXACT_TO);
        if !is_old(entry.last_used) {
            return;
        }
        let hash = entry.token_hash.clone();
        let mut noting = self.noting.lock().unwrap_or_else(PoisonError::into_inner);
        noting.retain(|_, again| *again > now);
        if noting.contains_key(&hash) {
            return;
        }
        noting.insert(hash.clone(), now + NOTED_AGAIN_AFTER);
        drop(noting);

        let note = move |tokens: &mut Tokens| {
            // Another server can have been faster.
            let entry = tokens.personal.get_mut(&hash);
            let entry = entry.filter(|entry| is_old(entry.last_used));
            let noted = entry.map(|entry| entry.last_used = Some(now));
            ((), noted.is_some())
        };
        let place = self.place.clone();
        tokio::task::spawn_blocking(move || match &*place {
            Place::Memory(tokens) => {
                let mut tokens = tokens.write().unwrap_or_else(PoisonError::into_inner);
                note(Arc::make_mut(&mut tokens));
            }
            #[cfg(unix)]
            Place::Folder(file) => {
                if let Err(error) = file.try_change(note) {
                    warn!(%error, "the use of a token was not noted");
                }
            }
        });
    }

    /// Who has `raw_token`, if it is a personal or a service token that is
    /// good.
    pub async fn read(&self, raw_token: &str) -> Option<TokenHolder> {
        let claims = |sub: String, roles: &[CaveRole], ends: DateTime<Utc>| JwtClaims {
            sub,
            email: String::new(),
            roles: roles.iter().filter_map(role_name).collect(),
            tenant_id: None,
            exp: usize::try_from(ends.timestamp()).unwrap_or_default(),
        };
        if raw_token.starts_with(PERSONAL) {
            let token = self.validate_pat(raw_token).await?;
            return Some(TokenHolder {
                owner: Some(token.cave_uid),
                claims: claims(token.cave_uid.to_string(), &token.roles, token.expires_at),
                limits: token.limits,
            });
        }
        if raw_token.starts_with(SERVICE) {
            let token = self.validate_service_token(raw_token).await?;
            let sub = format!("service:{}", token.service_name);
            return Some(TokenHolder {
                owner: None,
                claims: claims(sub, token.role.as_slice(), token.expires_at),
                limits: Some(token.scopes),
            });
        }
        None
    }

    // ── PAT management ────────────────────────────────────────────────────

    /// Create a new PAT and return the raw token (shown once).
    pub async fn create_pat(
        &self,
        cave_uid: Uuid,
        label: &str,
        roles: Vec<CaveRole>,
        scope: PATScope,
        ttl_days: i64,
    ) -> Result<String, TokensError> {
        let raw_token = random_token(PERSONAL);
        let now = Utc::now();
        let expires_at = end_after(now, ttl_days.checked_mul(24))?;
        let entry = PatEntry {
            token_id: Uuid::new_v4(),
            token_hash: sha256_hex(raw_token.as_bytes()),
            cave_uid,
            label: label.to_string(),
            roles,
            scope,
            expires_at,
            created_at: now,
            last_used: None,
            revoked: false,
        };
        self.change(move |tokens| {
            tokens.personal.insert(entry.token_hash.clone(), entry);
            ((), true)
        })
        .await?;
        info!(cave_uid = %cave_uid, label, ttl_days, "PAT created");
        Ok(raw_token)
    }

    /// Validate a PAT and return its claims. Its last use is noted to the hour,
    /// a moment later.
    pub async fn validate_pat(&self, raw_token: &str) -> Option<PatClaims> {
        let hash = sha256_hex(raw_token.as_bytes());
        let tokens = self.good_ones();
        let entry = tokens.personal.get(&hash)?;
        let now = Utc::now();

        if entry.revoked {
            warn!(token_id = %entry.token_id, "PAT is revoked");
            return None;
        }
        if entry.expires_at <= now {
            warn!(token_id = %entry.token_id, "PAT is expired");
            return None;
        }

        self.note_use(entry, now);

        let scopes = entry
            .scope
            .permissions(&resolve_permissions(&entry.roles, None));
        let (roles, limits) = match &entry.scope {
            PATScope::Full => (entry.roles.clone(), None),
            PATScope::Limited(limits) => (Vec::new(), Some(limits.clone())),
        };

        Some(PatClaims {
            token_id: entry.token_id,
            cave_uid: entry.cave_uid,
            roles,
            scopes,
            limits,
            expires_at: entry.expires_at,
        })
    }

    /// Notes that a user has other roles now, for the tokens they have
    /// already. A token keeps the roles of the time it was made until then.
    pub async fn set_roles(&self, cave_uid: Uuid, roles: Vec<CaveRole>) -> Result<(), TokensError> {
        self.change(move |tokens| {
            let mut changed = false;
            for entry in tokens.personal.values_mut() {
                if entry.cave_uid == cave_uid && entry.roles != roles {
                    entry.roles = roles.clone();
                    changed = true;
                }
            }
            ((), changed)
        })
        .await
    }

    /// Revoke a PAT belonging to `cave_uid`. `false` if there is none.
    pub async fn revoke_pat(&self, token_id: Uuid, cave_uid: Uuid) -> Result<bool, TokensError> {
        let revoked = self
            .change(move |tokens| {
                let entry = tokens
                    .personal
                    .values_mut()
                    .find(|entry| entry.token_id == token_id && entry.cave_uid == cave_uid);
                let found = entry.map(|entry| entry.revoked = true).is_some();
                (found, found)
            })
            .await?;
        if revoked {
            info!(%token_id, %cave_uid, "PAT revoked");
        } else {
            warn!(%token_id, "PAT not found for revocation");
        }
        Ok(revoked)
    }

    /// Rotate a PAT: revoke the old one, create a new one with the same settings.
    /// Returns the new raw token, and `None` for one that is revoked or over.
    pub async fn rotate_pat(
        &self,
        token_id: Uuid,
        cave_uid: Uuid,
    ) -> Result<Option<String>, TokensError> {
        let now = Utc::now();
        let raw_token = random_token(PERSONAL);
        let token_hash = sha256_hex(raw_token.as_bytes());
        // One change: a revocation comes before all of it or after it.
        let rotated = self
            .change(move |tokens| {
                let old = tokens.personal.values_mut().find(|e| {
                    e.token_id == token_id
                        && e.cave_uid == cave_uid
                        && !e.revoked
                        && e.expires_at > now
                });
                let Some(old) = old else {
                    return (false, false);
                };
                old.revoked = true;
                let new = PatEntry {
                    token_id: Uuid::new_v4(),
                    token_hash: token_hash.clone(),
                    expires_at: now + (old.expires_at - old.created_at),
                    created_at: now,
                    last_used: None,
                    revoked: false,
                    ..old.clone()
                };
                tokens.personal.insert(token_hash, new);
                (true, true)
            })
            .await?;
        if rotated {
            info!(%token_id, %cave_uid, "PAT rotated");
        }
        Ok(rotated.then_some(raw_token))
    }

    /// List PATs owned by `cave_uid` (metadata only, no raw tokens).
    pub async fn list_pats(&self, cave_uid: Uuid) -> Result<Vec<PatEntry>, TokensError> {
        let tokens = self.now()?;
        let of_user = tokens
            .personal
            .values()
            .filter(|e| e.cave_uid == cave_uid && !e.revoked);
        Ok(of_user.cloned().collect())
    }

    // ── Service token management ──────────────────────────────────────────

    /// Create a service-to-service token and return the raw token. It has no
    /// role: `scopes` are all it may do.
    pub async fn create_service_token(
        &self,
        service_name: &str,
        scopes: Vec<String>,
        ttl_hours: i64,
    ) -> Result<String, TokensError> {
        self.new_service_token(service_name, None, scopes, ttl_hours)
            .await
    }

    /// The same with a role, whose permissions it has beside `scopes`.
    pub async fn create_service_token_with_role(
        &self,
        service_name: &str,
        role: CaveRole,
        scopes: Vec<String>,
        ttl_hours: i64,
    ) -> Result<String, TokensError> {
        self.new_service_token(service_name, Some(role), scopes, ttl_hours)
            .await
    }

    async fn new_service_token(
        &self,
        service_name: &str,
        role: Option<CaveRole>,
        scopes: Vec<String>,
        ttl_hours: i64,
    ) -> Result<String, TokensError> {
        let raw_token = random_token(SERVICE);
        let expires_at = end_after(Utc::now(), Some(ttl_hours))?;
        let entry = ServiceTokenEntry {
            token_id: Uuid::new_v4(),
            token_hash: sha256_hex(raw_token.as_bytes()),
            service_name: service_name.to_string(),
            scopes,
            role,
            expires_at,
            revoked: false,
        };
        self.change(move |tokens| {
            tokens.service.insert(entry.token_hash.clone(), entry);
            ((), true)
        })
        .await?;
        info!(service_name, ttl_hours, "Service token created");
        Ok(raw_token)
    }

    /// Validate a service token.
    pub async fn validate_service_token(&self, raw_token: &str) -> Option<ServiceTokenClaims> {
        let tokens = self.good_ones();
        let entry = tokens.service.get(&sha256_hex(raw_token.as_bytes()))?;

        if entry.revoked {
            warn!(token_id = %entry.token_id, "Service token is revoked");
            return None;
        }
        if entry.expires_at <= Utc::now() {
            warn!(token_id = %entry.token_id, "Service token is expired");
            return None;
        }

        let mut scopes = resolve_permissions(entry.role.as_slice(), None);
        scopes.extend(entry.scopes.iter().cloned());
        Some(ServiceTokenClaims {
            token_id: entry.token_id,
            service_name: entry.service_name.clone(),
            role: entry.role.clone(),
            scopes,
            expires_at: entry.expires_at,
        })
    }

    /// Revoke a service token by ID. `false` if there is none.
    pub async fn revoke_service_token(&self, token_id: Uuid) -> Result<bool, TokensError> {
        let revoked = self
            .change(move |tokens| {
                let mut all = tokens.service.values_mut();
                let entry = all.find(|entry| entry.token_id == token_id);
                let found = entry.map(|entry| entry.revoked = true).is_some();
                (found, found)
            })
            .await?;
        if revoked {
            info!(%token_id, "Service token revoked");
        }
        Ok(revoked)
    }

    /// Revoke all PATs of a user, who may not sign in any more. A service token
    /// has no user.
    pub async fn revoke_all_for_user(&self, cave_uid: Uuid) -> Result<(), TokensError> {
        let count = self
            .change(move |tokens| {
                let mut count = 0usize;
                for entry in tokens.personal.values_mut() {
                    if entry.cave_uid == cave_uid && !entry.revoked {
                        entry.revoked = true;
                        count += 1;
                    }
                }
                (count, count > 0)
            })
            .await?;
        if count > 0 {
            warn!(%cave_uid, revoked = count, "All PATs revoked for deactivated user");
        }
        Ok(())
    }
}

/// The name of a role in the claims of a session.
fn role_name(role: &CaveRole) -> Option<String> {
    let name = serde_json::to_value(role).ok()?;
    name.as_str().map(str::to_owned)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn file(store: &TokenStore) -> &KeptFile<Tokens> {
        match &*store.place {
            Place::Folder(file) => file,
            Place::Memory(_) => panic!("a store in a folder"),
        }
    }

    /// Many requests come with one token at the same moment, and to more than
    /// one server.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_use_of_many_at_once_is_noted() {
        let folder = tempfile::TempDir::new().expect("a folder");
        let open = || TokenStore::in_folder(folder.path()).expect("a store");
        let stores = [open(), open()];
        let roles = vec![CaveRole::Developer];
        let token = stores[0]
            .create_pat(Uuid::nil(), "t", roles, PATScope::Full, 1)
            .await
            .expect("a token");
        let running: Vec<_> = (0..300)
            .map(|n| {
                let (store, token) = (stores[n % 2].clone(), token.clone());
                tokio::spawn(async move { store.read(&token).await.is_some() })
            })
            .collect();
        for one in running {
            assert!(one.await.expect("an answer"));
        }
        // The token, and one use.
        let writes = || -> usize { stores.iter().map(|store| file(store).writes()).sum() };
        until(|| writes() >= 2).await;
        moment().await;
        assert_eq!(writes(), 2);
    }

    /// Waits for something that is done in the background.
    async fn until(is_done: impl Fn() -> bool) {
        for _ in 0..1000 {
            if is_done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("it was not done in 20 seconds");
    }

    /// Time for something that should not happen. A test that is too fast here
    /// does not fail for that.
    async fn moment() {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }

    /// The other server has the token as it was before the first use.
    #[tokio::test]
    async fn a_use_that_another_server_has_noted_is_not_noted_again() {
        let folder = tempfile::TempDir::new().expect("a folder");
        let open = || TokenStore::in_folder(folder.path()).expect("a store");
        let (one, other) = (open(), open());
        one.create_pat(Uuid::nil(), "t", vec![], PATScope::Full, 1)
            .await
            .expect("a token");
        let unused = one.list_pats(Uuid::nil()).await.expect("tokens").remove(0);
        one.note_use(&unused, Utc::now());
        until(|| file(&one).writes() == 2).await;
        other.note_use(&unused, Utc::now());
        moment().await;
        assert_eq!((file(&one).writes(), file(&other).writes()), (2, 0));
    }

    /// A note that was left out comes with a use a minute later, and no other
    /// one tries before.
    #[tokio::test]
    async fn a_note_waits_for_nobody_and_is_tried_once_a_minute() {
        use nix::fcntl::{Flock, FlockArg};

        let folder = tempfile::TempDir::new().expect("a folder");
        let store = TokenStore::in_folder(folder.path()).expect("a store");
        store
            .create_pat(Uuid::nil(), "t", vec![], PATScope::Full, 1)
            .await
            .expect("a token");
        let last_use = async || {
            moment().await;
            let mut tokens = store.list_pats(Uuid::nil()).await.expect("tokens");
            tokens.remove(0)
        };
        let unused = last_use().await;
        let lock = std::fs::File::options()
            .write(true)
            .open(folder.path().join("tokens.lock"))
            .expect("the file of the lock");
        let lock = Flock::lock(lock, FlockArg::LockExclusive).expect("the lock");
        let now = Utc::now();
        store.note_use(&unused, now);
        moment().await;
        drop(lock);
        assert_eq!(last_use().await.last_used, None);
        store.note_use(&unused, now + Duration::seconds(59));
        assert_eq!(last_use().await.last_used, None);
        let later = now + Duration::seconds(61);
        store.note_use(&unused, later);
        until(|| file(&store).writes() == 2).await;
        assert_eq!(last_use().await.last_used, Some(later));
    }

    /// Whoever sends any text as a token asks for the file each time.
    #[tokio::test]
    async fn a_file_that_is_refused_is_read_once() {
        use std::os::unix::fs::PermissionsExt;

        let folder = tempfile::TempDir::new().expect("a folder");
        let store = TokenStore::in_folder(folder.path()).expect("a store");
        let token = store.create_service_token("s", vec![], 1).await;
        let token = token.expect("a token");
        let path = folder.path().join(TOKENS);
        let text = std::fs::read_to_string(&path).expect("text");
        let ask = async || {
            for _ in 0..20 {
                assert!(store.read(&token).await.is_none());
                assert!(store.list_pats(Uuid::nil()).await.is_err());
            }
            (file(&store).reads(), file(&store).lines())
        };
        std::fs::write(&path, "{").expect("damaged");
        assert_eq!(ask().await, (1, 1));
        // Another file, and the same reason.
        std::fs::write(&path, "{ ").expect("damaged");
        assert_eq!(ask().await, (2, 2));
        std::fs::write(&path, text).expect("as it was");
        let mode = |mode| std::fs::set_permissions(&path, PermissionsExt::from_mode(mode));
        mode(0o644).expect("open to others");
        assert_eq!(ask().await, (3, 3));
        mode(0o600).expect("private");
        assert!(store.read(&token).await.is_some());
        assert_eq!((file(&store).reads(), file(&store).lines()), (4, 3));
    }

    #[tokio::test]
    async fn a_change_that_has_waited_too_long_is_in_the_log() {
        let (lines, _guard) = crate::log_lines::Lines::here();
        let store = TokenStore::new(b"");
        let _turn = store.turn.lock().await;
        let refused = store.create_service_token("s", vec![], 1).await;
        assert!(matches!(refused, Err(TokensError::Stopped(_))));
        assert_eq!(lines.with("others wait before it"), 1);
    }

    #[tokio::test]
    async fn what_was_written_is_not_read_again() {
        let folder = tempfile::TempDir::new().expect("a folder");
        let store = TokenStore::in_folder(folder.path()).expect("a store");
        for _ in 0..3 {
            let token = store.create_service_token("s", vec![], 1).await;
            assert!(store.read(&token.expect("a token")).await.is_some());
        }
        assert_eq!(file(&store).reads(), 0);
    }

    #[tokio::test]
    async fn in_memory_an_entry_goes_too() {
        let store = TokenStore::new(b"");
        store
            .create_service_token("s", vec![], 1)
            .await
            .expect("a token");
        let long_ago = Utc::now() - KEPT_AFTER_THE_END - Duration::days(1);
        store
            .change(move |tokens| {
                for entry in tokens.service.values_mut() {
                    entry.expires_at = long_ago;
                }
                ((), true)
            })
            .await
            .expect("changed");
        store
            .create_service_token("s", vec![], 1)
            .await
            .expect("a token");
        assert_eq!(store.now().expect("tokens").service.len(), 1);
    }
}
