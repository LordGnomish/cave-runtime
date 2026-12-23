// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use super::login::{SignedIn, may_give};
use crate::VaultState;
use crate::error::{VaultError, VaultResult};
use crate::response::VaultResponse;
use crate::token::Origin;
use axum::{
    Router,
    extract::{Json, Path, State},
    http::HeaderMap,
    routing::{delete, get, post},
};
use cave_auth::passwords::{self, Cost, PasswordError, PasswordRecords, Passwords};
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::RwLock;
use uuid::Uuid;

fn extract_token(headers: &HeaderMap) -> VaultResult<String> {
    headers
        .get("x-vault-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .ok_or(VaultError::BadToken)
}

/// What was kept of a password before there were records: a SHA-256 digest.
fn earlier_record(password: &str) -> String {
    let digest = digest::digest(&digest::SHA256, password.as_bytes());
    hex::encode(digest.as_ref())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserpassEntry {
    pub username: String,
    /// The record of the password, see [`cave_auth::passwords`].
    pub password_hash: String,
    pub policies: Vec<String>,
    pub token_ttl: i64,
    pub token_max_ttl: i64,
    pub token_bound_cidrs: Vec<String>,
}

#[derive(Default)]
pub struct UserpassStore {
    pub users: HashMap<String, UserpassEntry>,
}

/// The passwords of the users. How they are kept and compared is the part of
/// [`Passwords`]; the records are those of the users in the store.
pub struct UserPasswords {
    passwords: Passwords,
    records: Arc<Records>,
}

struct Records {
    store: Arc<RwLock<UserpassStore>>,
    /// Records that are made and not in the store yet, by the id that each was
    /// made for.
    made: Mutex<HashMap<Uuid, String>>,
}

/// The realm is the name of the user. These functions run where they may wait.
impl PasswordRecords for Records {
    fn get(&self, user: &str, _: Uuid) -> io::Result<Option<String>> {
        let store = self.store.blocking_read();
        Ok(store.users.get(user).map(|user| user.password_hash.clone()))
    }

    fn put(&self, _: &str, id: Uuid, record: &str) -> io::Result<()> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        made.insert(id, record.to_owned());
        Ok(())
    }

    fn replace(&self, user: &str, _: Uuid, old: &str, new: &str) -> io::Result<bool> {
        Ok(self.store.blocking_write().replace_record(user, old, new))
    }

    fn remove(&self, _: &str, id: Uuid) -> io::Result<()> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        made.remove(&id);
        Ok(())
    }
}

impl UserpassStore {
    /// Changes the record of a user if it is `old` still.
    fn replace_record(&mut self, user: &str, old: &str, new: &str) -> bool {
        let user = self.users.get_mut(user);
        let Some(user) = user.filter(|user| user.password_hash == old) else {
            return false;
        };
        user.password_hash = new.to_owned();
        true
    }
}

impl UserPasswords {
    pub fn of(store: Arc<RwLock<UserpassStore>>) -> Self {
        let records = Arc::new(Records {
            store,
            made: Mutex::default(),
        });
        let passwords = Passwords::new(records.clone(), Cost::default())
            .expect("Argon2 takes the default cost");
        Self { passwords, records }
    }

    /// The record that is kept of `password`.
    async fn record(&self, password: &str) -> VaultResult<String> {
        let id = Uuid::new_v4();
        self.passwords.set("", id, password).await.map_err(|e| {
            let reason = e.to_string();
            match e {
                PasswordError::Empty | PasswordError::TooLong => VaultError::InvalidRequest(reason),
                PasswordError::Busy => VaultError::Busy(reason),
                _ => VaultError::Internal(reason),
            }
        })?;
        let mut made = self
            .records
            .made
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        made.remove(&id)
            .ok_or_else(|| VaultError::Internal("the record of the password is gone".into()))
    }

    /// Whether `password` is the one of `user`. An earlier record is made anew
    /// if it is. For a user that is not there it takes as long.
    async fn is_right(&self, user: &str, password: &str) -> VaultResult<bool> {
        let known = {
            let store = self.records.store.read().await;
            store.users.get(user).map(|user| user.password_hash.clone())
        };
        if let Some(earlier) = known.filter(|record| !record.starts_with('$')) {
            // It costs as much as every other check, also for a wrong one.
            let new = self.record(password).await?;
            let given = earlier_record(password);
            let is_right = given.len() == earlier.len()
                && given
                    .bytes()
                    .zip(earlier.bytes())
                    .fold(0, |sum, (a, b)| sum | (a ^ b))
                    == 0;
            if is_right {
                let mut store = self.records.store.write().await;
                store.replace_record(user, &earlier, &new);
            }
            return Ok(is_right);
        }
        let checked = self.passwords.check(user, Uuid::nil(), password).await;
        checked.map_err(|e| match e {
            PasswordError::Busy => VaultError::Busy(e.to_string()),
            _ => VaultError::Internal(e.to_string()),
        })
    }
}

/// What a client writes. A name that is not here is refused: the user would
/// have more than the client thinks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateUserRequest {
    pub password: String,
    #[serde(alias = "token_policies")]
    pub policies: Option<Vec<String>>,
    pub token_ttl: Option<String>,
    pub token_max_ttl: Option<String>,
    pub token_bound_cidrs: Option<Vec<String>>,
}

pub async fn create_user(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(body): Json<CreateUserRequest>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let policies = body.policies.unwrap_or_else(|| vec!["default".to_string()]);
    may_give(&state, &headers, &policies).await?;
    let entry = UserpassEntry {
        username: username.clone(),
        password_hash: state.userpass_passwords.record(&body.password).await?,
        policies,
        token_ttl: body
            .token_ttl
            .as_deref()
            .map(crate::token::parse_duration)
            .unwrap_or(3600),
        token_max_ttl: body
            .token_max_ttl
            .as_deref()
            .map(crate::token::parse_duration)
            .unwrap_or(0),
        token_bound_cidrs: body.token_bound_cidrs.unwrap_or_default(),
    };
    let mut store = state.userpass_store.write().await;
    store.users.insert(username, entry);
    Ok(VaultResponse::new())
}

pub async fn read_user(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.userpass_store.read().await;
    let user = store
        .users
        .get(&username)
        .ok_or_else(|| VaultError::NotFound(format!("user {} not found", username)))?;
    Ok(VaultResponse::new().with_data(json!({
        "username": user.username,
        "policies": user.policies,
        "token_ttl": user.token_ttl,
        "token_max_ttl": user.token_max_ttl,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateUserRequest {
    pub password: Option<String>,
    #[serde(alias = "token_policies")]
    pub policies: Option<Vec<String>>,
    pub token_ttl: Option<String>,
}

pub async fn update_user(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(body): Json<UpdateUserRequest>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let record = match body.password {
        Some(password) => Some(state.userpass_passwords.record(&password).await?),
        None => None,
    };
    let mut store = state.userpass_store.write().await;
    let user = store
        .users
        .get_mut(&username)
        .ok_or_else(|| VaultError::NotFound(format!("user {} not found", username)))?;
    // Whoever sets the password can sign in with it, and whoever changes the
    // policies has had them in their hands.
    may_give(&state, &headers, &user.policies).await?;
    may_give(
        &state,
        &headers,
        body.policies.as_deref().unwrap_or_default(),
    )
    .await?;
    if let Some(record) = record {
        user.password_hash = record;
    }
    if let Some(p) = body.policies {
        user.policies = p;
    }
    if let Some(ttl) = body.token_ttl {
        user.token_ttl = crate::token::parse_duration(&ttl);
    }
    Ok(VaultResponse::new())
}

pub async fn delete_user(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let mut store = state.userpass_store.write().await;
    store.users.remove(&username);
    Ok(VaultResponse::new())
}

pub async fn list_users(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.userpass_store.read().await;
    let keys: Vec<String> = store.users.keys().cloned().collect();
    Ok(VaultResponse::new().with_data(json!({ "keys": keys })))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

pub async fn login(
    State(state): State<Arc<VaultState>>,
    Path(username): Path<String>,
    Json(body): Json<LoginRequest>,
) -> Result<VaultResponse, VaultError> {
    let refused = || VaultError::Auth("invalid credentials".into());
    // As the user is before the password is compared, so that a password never
    // gives what the user has got with another one.
    let user = {
        let store = state.userpass_store.read().await;
        store.users.get(&username).cloned()
    };
    let given = &body.password;
    let can_be = !given.is_empty() && given.len() <= passwords::LONGEST;
    if !can_be || !state.userpass_passwords.is_right(&username, given).await? {
        return Err(refused());
    }
    let user = user.ok_or_else(refused)?;
    let signed_in = SignedIn {
        policies: user.policies,
        ttl: user.token_ttl,
        max_ttl: user.token_max_ttl,
        bound_cidrs: user.token_bound_cidrs,
        display_name: Some(format!("userpass-{username}")),
        metadata: vec![("username", username.clone())],
        ..SignedIn::by(Origin::Userpass(username))
    };
    signed_in.answer(&state).await
}

pub fn router(state: Arc<VaultState>) -> Router {
    Router::new()
        .route("/v1/auth/userpass/users", get(list_users))
        .route(
            "/v1/auth/userpass/users/{username}",
            post(create_user).get(read_user).delete(delete_user),
        )
        .route(
            "/v1/auth/userpass/users/{username}/password",
            post(update_user),
        )
        .route("/v1/auth/userpass/login/{username}", post(login))
        .with_state(state)
}
