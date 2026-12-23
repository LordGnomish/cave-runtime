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
//! ## In-memory store
//!
//! Phase 1 uses an in-memory `HashMap` protected by `tokio::sync::RwLock`.
//! A future phase will back this with `cave-db` (PostgreSQL).

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tracing::{info, warn};
use uuid::Uuid;

use crate::claims::resolve_permissions;
use cave_core::types::CaveRole;

// ─── SHA-256 helper (ring) ────────────────────────────────────────────────────

fn sha256_hex(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// A new token: `prefix` and 32 bytes from the random source of the operating
/// system, in base64url.
pub(crate) fn random_token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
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
}

// ─── Token store ──────────────────────────────────────────────────────────────

/// Thread-safe in-memory store for PATs and service tokens.
#[derive(Clone)]
pub struct TokenStore {
    /// Key = SHA-256(raw_token)
    pats: Arc<RwLock<HashMap<String, PatEntry>>>,
    service_tokens: Arc<RwLock<HashMap<String, ServiceTokenEntry>>>,
}

impl TokenStore {
    pub fn new(_signing_secret: &[u8]) -> Self {
        Self {
            pats: Arc::new(RwLock::new(HashMap::new())),
            service_tokens: Arc::new(RwLock::new(HashMap::new())),
        }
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
    ) -> String {
        let raw_token = random_token("cave_pat_");
        let token_hash = sha256_hex(raw_token.as_bytes());
        let now = Utc::now();

        let entry = PatEntry {
            token_id: Uuid::new_v4(),
            token_hash: token_hash.clone(),
            cave_uid,
            label: label.to_string(),
            roles,
            scope,
            expires_at: now + Duration::days(ttl_days),
            created_at: now,
            last_used: None,
            revoked: false,
        };

        self.pats.write().await.insert(token_hash, entry);
        info!(cave_uid = %cave_uid, label, ttl_days, "PAT created");
        raw_token
    }

    /// Validate a PAT and return its claims, updating `last_used`.
    pub async fn validate_pat(&self, raw_token: &str) -> Option<PatClaims> {
        let hash = sha256_hex(raw_token.as_bytes());
        let mut store = self.pats.write().await;
        let entry = store.get_mut(&hash)?;

        if entry.revoked {
            warn!(token_id = %entry.token_id, "PAT is revoked");
            return None;
        }
        if entry.expires_at <= Utc::now() {
            warn!(token_id = %entry.token_id, "PAT is expired");
            return None;
        }

        entry.last_used = Some(Utc::now());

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
    pub async fn set_roles(&self, cave_uid: Uuid, roles: Vec<CaveRole>) {
        for entry in self.pats.write().await.values_mut() {
            if entry.cave_uid == cave_uid {
                entry.roles = roles.clone();
            }
        }
    }

    /// Revoke a PAT belonging to `cave_uid`.
    pub async fn revoke_pat(&self, token_id: Uuid, cave_uid: Uuid) -> bool {
        let mut store = self.pats.write().await;
        for entry in store.values_mut() {
            if entry.token_id == token_id && entry.cave_uid == cave_uid {
                entry.revoked = true;
                info!(%token_id, %cave_uid, "PAT revoked");
                return true;
            }
        }
        warn!(%token_id, "PAT not found for revocation");
        false
    }

    /// Rotate a PAT: revoke the old one, create a new one with the same settings.
    /// Returns the new raw token, and `None` for one that is revoked or over.
    pub async fn rotate_pat(&self, token_id: Uuid, cave_uid: Uuid) -> Option<String> {
        let now = Utc::now();
        // Held to the end: a revocation comes before all of this or after it.
        let mut store = self.pats.write().await;
        let old = store.values_mut().find(|e| {
            e.token_id == token_id && e.cave_uid == cave_uid && !e.revoked && e.expires_at > now
        })?;
        old.revoked = true;
        let raw_token = random_token("cave_pat_");
        let new = PatEntry {
            token_id: Uuid::new_v4(),
            token_hash: sha256_hex(raw_token.as_bytes()),
            expires_at: now + (old.expires_at - old.created_at),
            created_at: now,
            last_used: None,
            revoked: false,
            ..old.clone()
        };
        store.insert(new.token_hash.clone(), new);
        info!(%token_id, %cave_uid, "PAT rotated");
        Some(raw_token)
    }

    /// List PATs owned by `cave_uid` (metadata only, no raw tokens).
    pub async fn list_pats(&self, cave_uid: Uuid) -> Vec<PatEntry> {
        self.pats
            .read()
            .await
            .values()
            .filter(|e| e.cave_uid == cave_uid && !e.revoked)
            .cloned()
            .collect()
    }

    // ── Service token management ──────────────────────────────────────────

    /// Create a service-to-service token and return the raw token. It has no
    /// role: `scopes` are all it may do.
    pub async fn create_service_token(
        &self,
        service_name: &str,
        scopes: Vec<String>,
        ttl_hours: i64,
    ) -> String {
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
    ) -> String {
        self.new_service_token(service_name, Some(role), scopes, ttl_hours)
            .await
    }

    async fn new_service_token(
        &self,
        service_name: &str,
        role: Option<CaveRole>,
        scopes: Vec<String>,
        ttl_hours: i64,
    ) -> String {
        let raw_token = random_token("cave_svc_");
        let token_hash = sha256_hex(raw_token.as_bytes());

        let entry = ServiceTokenEntry {
            token_id: Uuid::new_v4(),
            token_hash: token_hash.clone(),
            service_name: service_name.to_string(),
            scopes,
            role,
            expires_at: Utc::now() + Duration::hours(ttl_hours),
            revoked: false,
        };

        self.service_tokens.write().await.insert(token_hash, entry);
        info!(service_name, ttl_hours, "Service token created");
        raw_token
    }

    /// Validate a service token.
    pub async fn validate_service_token(&self, raw_token: &str) -> Option<ServiceTokenClaims> {
        let hash = sha256_hex(raw_token.as_bytes());
        let store = self.service_tokens.read().await;
        let entry = store.get(&hash)?;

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
        })
    }

    /// Revoke a service token by ID.
    pub async fn revoke_service_token(&self, token_id: Uuid) -> bool {
        let mut store = self.service_tokens.write().await;
        for entry in store.values_mut() {
            if entry.token_id == token_id {
                entry.revoked = true;
                info!(%token_id, "Service token revoked");
                return true;
            }
        }
        false
    }

    /// Revoke ALL tokens (PATs + service tokens) for a user — used when Okta
    /// deactivates the user via SCIM.
    pub async fn revoke_all_for_user(&self, cave_uid: Uuid) {
        let mut store = self.pats.write().await;
        let mut count = 0usize;
        for entry in store.values_mut() {
            if entry.cave_uid == cave_uid && !entry.revoked {
                entry.revoked = true;
                count += 1;
            }
        }
        if count > 0 {
            warn!(%cave_uid, revoked = count, "All PATs revoked for deactivated user");
        }
    }
}
