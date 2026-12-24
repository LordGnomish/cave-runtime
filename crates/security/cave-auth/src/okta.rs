// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Okta Authorization Server integration.
//!
//! ## What this module covers
//!
//! 1. **OktaAuthServer** — thin async client for the Okta OAuth 2.0 /
//!    Authorization Server REST API: `/authorize`, `/token`, `/introspect`,
//!    `/revoke`.
//! 2. **Group sync** — periodically fetches Okta group memberships and maps
//!    them to CAVE roles (runs as a background `tokio` task).
//! 3. **SCIM 2.0 provisioning** — axum route handlers implementing the SCIM
//!    User resource so that Okta can push user create/update/deactivate events
//!    directly into CAVE.  Deactivating a user revokes all their PATs.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::tokens::TokenStore;

// ─── Okta Authorization Server client ────────────────────────────────────────

/// Okta custom authorization server configuration.
#[derive(Debug, Clone)]
pub struct OktaAuthServerConfig {
    /// Okta org domain, e.g. "https://company.okta.com"
    pub domain: String,
    /// Custom authorization server ID (or "default")
    pub auth_server_id: String,
    /// OAuth 2.0 client ID
    pub client_id: String,
    /// OAuth 2.0 client secret
    pub client_secret: String,
}

impl OktaAuthServerConfig {
    fn base_url(&self) -> String {
        format!("{}/oauth2/{}", self.domain, self.auth_server_id)
    }

    /// JWKS URI for this authorization server.
    pub fn jwks_uri(&self) -> String {
        format!("{}/v1/keys", self.base_url())
    }

    /// Issuer URL used in JWT `iss` claim.
    pub fn issuer(&self) -> String {
        self.base_url()
    }
}

// ─── Okta API response types ──────────────────────────────────────────────────

/// Response from `/v1/token`.
#[derive(Debug, Deserialize, Serialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
    #[serde(default)]
    pub scope: String,
    pub id_token: Option<String>,
    pub refresh_token: Option<String>,
}

/// Response from `/v1/introspect`.
#[derive(Debug, Deserialize, Serialize)]
pub struct IntrospectResponse {
    /// Whether the token is active (not expired / not revoked).
    pub active: bool,
    pub sub: Option<String>,
    pub username: Option<String>,
    pub scope: Option<String>,
    pub client_id: Option<String>,
    pub exp: Option<i64>,
    pub iat: Option<i64>,
    pub uid: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
}

/// A single Okta group returned from the Groups API.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OktaGroup {
    pub id: String,
    #[serde(rename = "profile")]
    pub profile: OktaGroupProfile,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OktaGroupProfile {
    pub name: String,
    pub description: Option<String>,
}

/// A single Okta user returned from the Users API.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OktaUser {
    pub id: String,
    pub status: String,
    pub profile: OktaUserProfile,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OktaUserProfile {
    pub login: String,
    pub email: String,
    #[serde(rename = "firstName")]
    pub first_name: String,
    #[serde(rename = "lastName")]
    pub last_name: String,
}

// ─── Okta AS client ───────────────────────────────────────────────────────────

/// Async Okta Authorization Server client.
#[derive(Clone)]
pub struct OktaAuthServer {
    config: OktaAuthServerConfig,
    client: reqwest::Client,
}

impl OktaAuthServer {
    pub fn new(config: OktaAuthServerConfig) -> Self {
        Self {
            config,
            client: reqwest::Client::new(),
        }
    }

    // ── /v1/token ────────────────────────────────────────────────────────

    /// Exchange an authorization code for tokens (Authorization Code flow).
    pub async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<TokenResponse, String> {
        let url = format!("{}/v1/token", self.config.base_url());
        let resp = self
            .client
            .post(&url)
            .basic_auth(&self.config.client_id, Some(&self.config.client_secret))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
            ])
            .send()
            .await
            .map_err(|e| format!("token exchange failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("token endpoint {status}: {body}"));
        }

        resp.json::<TokenResponse>()
            .await
            .map_err(|e| format!("token parse failed: {e}"))
    }

    /// Client Credentials flow — for service-to-service calls.
    pub async fn client_credentials(&self, scope: &str) -> Result<TokenResponse, String> {
        let url = format!("{}/v1/token", self.config.base_url());
        let resp = self
            .client
            .post(&url)
            .basic_auth(&self.config.client_id, Some(&self.config.client_secret))
            .form(&[("grant_type", "client_credentials"), ("scope", scope)])
            .send()
            .await
            .map_err(|e| format!("client_credentials failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("token endpoint {status}: {body}"));
        }

        resp.json::<TokenResponse>()
            .await
            .map_err(|e| format!("token parse failed: {e}"))
    }

    // ── /v1/introspect ────────────────────────────────────────────────────

    /// Introspect a token to check liveness + claims.
    pub async fn introspect(&self, token: &str) -> Result<IntrospectResponse, String> {
        let url = format!("{}/v1/introspect", self.config.base_url());
        let resp = self
            .client
            .post(&url)
            .basic_auth(&self.config.client_id, Some(&self.config.client_secret))
            .form(&[("token", token), ("token_type_hint", "access_token")])
            .send()
            .await
            .map_err(|e| format!("introspect request failed: {e}"))?;

        resp.json::<IntrospectResponse>()
            .await
            .map_err(|e| format!("introspect parse failed: {e}"))
    }

    // ── /v1/revoke ────────────────────────────────────────────────────────

    /// Revoke an access or refresh token at Okta.
    pub async fn revoke(&self, token: &str) -> Result<(), String> {
        let url = format!("{}/v1/revoke", self.config.base_url());
        let resp = self
            .client
            .post(&url)
            .basic_auth(&self.config.client_id, Some(&self.config.client_secret))
            .form(&[("token", token)])
            .send()
            .await
            .map_err(|e| format!("revoke request failed: {e}"))?;

        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("revoke returned {}", resp.status()))
        }
    }

    // ── Groups API ────────────────────────────────────────────────────────

    /// Fetch all groups from the Okta Groups API.
    pub async fn list_groups(&self, api_token: &str) -> Result<Vec<OktaGroup>, String> {
        let url = format!("{}/api/v1/groups", self.config.domain);
        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("SSWS {api_token}"))
            .send()
            .await
            .map_err(|e| format!("list_groups failed: {e}"))?;

        resp.json::<Vec<OktaGroup>>()
            .await
            .map_err(|e| format!("list_groups parse failed: {e}"))
    }

    /// Fetch group members for a given group ID.
    pub async fn get_group_members(
        &self,
        api_token: &str,
        group_id: &str,
    ) -> Result<Vec<OktaUser>, String> {
        let url = format!("{}/api/v1/groups/{}/users", self.config.domain, group_id);
        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("SSWS {api_token}"))
            .send()
            .await
            .map_err(|e| format!("get_group_members failed: {e}"))?;

        resp.json::<Vec<OktaUser>>()
            .await
            .map_err(|e| format!("get_group_members parse failed: {e}"))
    }

    // ── Group sync ────────────────────────────────────────────────────────

    /// Sync Okta groups → CAVE role mappings and return a group→members map.
    /// The caller (e.g. `RbacEngine`) is responsible for updating role bindings.
    pub async fn sync_groups(
        &self,
        api_token: &str,
    ) -> Result<HashMap<String, Vec<String>>, String> {
        let groups = self.list_groups(api_token).await?;
        let mut result: HashMap<String, Vec<String>> = HashMap::new();

        for group in &groups {
            let group_name = &group.profile.name;
            match self.get_group_members(api_token, &group.id).await {
                Ok(members) => {
                    let logins: Vec<String> =
                        members.iter().map(|u| u.profile.login.clone()).collect();
                    info!(
                        group = %group_name,
                        members = logins.len(),
                        "Okta group synced"
                    );
                    result.insert(group_name.clone(), logins);
                }
                Err(e) => {
                    warn!(group = %group_name, error = %e, "Failed to fetch group members");
                }
            }
        }

        Ok(result)
    }

    /// Start a background task that syncs groups every `interval_secs` seconds.
    pub fn start_group_sync(self: Arc<Self>, api_token: String, interval_secs: u64) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
            loop {
                interval.tick().await;
                match self.sync_groups(&api_token).await {
                    Ok(groups) => {
                        info!(groups = groups.len(), "Okta group sync complete");
                    }
                    Err(e) => {
                        warn!(error = %e, "Okta group sync failed");
                    }
                }
            }
        });
    }
}

// ─── SCIM 2.0 provisioning ────────────────────────────────────────────────────

/// SCIM User resource (simplified to the subset Okta sends).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScimUser {
    pub id: Option<String>,
    pub user_name: String,
    pub active: bool,
    pub name: Option<ScimName>,
    #[serde(default)]
    pub emails: Vec<ScimEmail>,
    #[serde(default)]
    pub groups: Vec<ScimGroupMembership>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimName {
    pub formatted: Option<String>,
    #[serde(rename = "givenName")]
    pub given_name: Option<String>,
    #[serde(rename = "familyName")]
    pub family_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimEmail {
    pub value: String,
    pub primary: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScimGroupMembership {
    pub value: String,
    pub display: Option<String>,
}

/// SCIM ListResponse wrapper.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScimListResponse<T> {
    pub schemas: Vec<String>,
    pub total_results: usize,
    pub start_index: usize,
    pub items_per_page: usize,
    #[serde(rename = "Resources")]
    pub resources: Vec<T>,
}

/// Shared state for SCIM handlers.
#[derive(Clone)]
pub struct ScimState {
    /// In-memory SCIM user store (keyed by SCIM id = cave_uid string)
    users: Arc<RwLock<HashMap<String, ScimUser>>>,
    token_store: Arc<TokenStore>,
}

impl ScimState {
    pub fn new(token_store: Arc<TokenStore>) -> Self {
        Self {
            users: Arc::new(RwLock::new(HashMap::new())),
            token_store,
        }
    }
}

// ── SCIM handlers ─────────────────────────────────────────────────────────────

const SCIM_USER_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const SCIM_LIST_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";

async fn scim_list_users(State(state): State<Arc<ScimState>>) -> impl IntoResponse {
    let users = state.users.read().await;
    let list = users.values().cloned().collect::<Vec<_>>();
    let resp = ScimListResponse {
        schemas: vec![SCIM_LIST_SCHEMA.to_string()],
        total_results: list.len(),
        start_index: 1,
        items_per_page: list.len(),
        resources: list,
    };
    (StatusCode::OK, Json(resp))
}

/// A request that cannot be read: the kind of RFC 7644 section 3.12, and what
/// is wrong with it.
struct NotRead(&'static str, &'static str);

impl IntoResponse for NotRead {
    fn into_response(self) -> axum::response::Response {
        let Self(kind, detail) = self;
        let error = serde_json::json!({
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:Error"],
            "scimType": kind,
            "detail": detail,
            "status": "400",
        });
        (StatusCode::BAD_REQUEST, Json(error)).into_response()
    }
}

/// The value with this name. Names are the same in small and capital letters
/// (RFC 7643 section 2.1), so one that is there twice is an error.
fn named<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    is_name: impl Fn(&str) -> bool,
) -> Result<Option<&'a serde_json::Value>, NotRead> {
    let mut found = object.iter().filter(|(name, _)| is_name(name));
    match (found.next(), found.next()) {
        (_, Some(_)) => Err(NotRead("invalidSyntax", "a name is there twice")),
        (one, None) => Ok(one.map(|(_, value)| value)),
    }
}

/// Whether `name` is `active` of a user, alone or with its schema (RFC 7644
/// section 3.10).
fn is_active(name: &str) -> bool {
    let schema = name.get(..SCIM_USER_SCHEMA.len());
    let of_user = schema.is_some_and(|schema| schema.eq_ignore_ascii_case(SCIM_USER_SCHEMA));
    let alone = if of_user {
        name[SCIM_USER_SCHEMA.len()..].strip_prefix(':')
    } else {
        Some(name)
    };
    alone.is_some_and(|name| name.eq_ignore_ascii_case("active"))
}

/// The value of `active`: `false`, or the text of it, as some providers write
/// it.
fn active_value(value: &serde_json::Value) -> Result<bool, NotRead> {
    let text = value.as_str().unwrap_or_default();
    match value {
        serde_json::Value::Bool(active) => Ok(*active),
        _ if text.eq_ignore_ascii_case("false") => Ok(false),
        _ if text.eq_ignore_ascii_case("true") => Ok(true),
        _ => Err(NotRead("invalidValue", "active is true or false")),
    }
}

/// The user in the body of a request (RFC 7644 sections 3.3 and 3.5.1).
fn user_in(body: serde_json::Value) -> Result<ScimUser, NotRead> {
    let serde_json::Value::Object(mut user) = body else {
        return Err(NotRead("invalidSyntax", "a user is an object"));
    };
    let active = named(&user, is_active)?;
    let active = active_value(active.unwrap_or(&serde_json::Value::Null))?;
    user.retain(|name, _| !is_active(name));
    user.insert("active".into(), active.into());
    serde_json::from_value(user.into()).map_err(|_| {
        NotRead(
            "invalidValue",
            "a value of the user is missing or of another type",
        )
    })
}

async fn scim_create_user(
    State(state): State<Arc<ScimState>>,
    Json(body): Json<serde_json::Value>,
) -> axum::response::Response {
    let mut user = match user_in(body) {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    let id = uuid::Uuid::new_v4().to_string();
    user.id = Some(id.clone());

    info!(scim_user = %user.user_name, "SCIM: user provisioned");
    state.users.write().await.insert(id.clone(), user.clone());

    (StatusCode::CREATED, Json(user)).into_response()
}

async fn scim_get_user(
    State(state): State<Arc<ScimState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let users = state.users.read().await;
    match users.get(&id) {
        Some(user) => (StatusCode::OK, Json(user.clone())).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "User not found" })),
        )
            .into_response(),
    }
}

async fn scim_replace_user(
    State(state): State<Arc<ScimState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> axum::response::Response {
    let mut user = match user_in(body) {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    user.id = Some(id.clone());
    if !user.active {
        if let Err(answer) = end_tokens(&state, &id).await {
            return answer;
        }
    }
    state.users.write().await.insert(id, user.clone());
    (StatusCode::OK, Json(user)).into_response()
}

/// What a PATCH request makes of `active` (RFC 7644 section 3.5.2), if it is
/// about that. What the request says and cannot be read is an error, so that
/// nobody takes it for done.
fn active_after(patch: &serde_json::Value) -> Result<Option<bool>, NotRead> {
    use serde_json::Value;

    let syntax = |detail| NotRead("invalidSyntax", detail);
    let called = |name: &'static str| move |other: &str| other.eq_ignore_ascii_case(name);
    let patch = patch.as_object().ok_or(syntax("a patch is an object"))?;
    let operations = named(patch, called("Operations"))?.and_then(Value::as_array);
    let operations = operations.filter(|operations| !operations.is_empty());
    let mut after = None;
    for operation in operations.ok_or(syntax("Operations has one or more"))? {
        let operation = operation.as_object();
        let operation = operation.ok_or(syntax("an operation is an object"))?;
        let op = named(operation, called("op"))?.and_then(Value::as_str);
        let op = op.unwrap_or_default().to_ascii_lowercase();
        if !["add", "remove", "replace"].contains(&op.as_str()) {
            return Err(syntax("op is add, remove or replace"));
        }
        let value = named(operation, called("value"))?;
        let path = match named(operation, called("path"))? {
            None => None,
            Some(path) => {
                let path = path.as_str().map(str::trim).filter(|path| !path.is_empty());
                Some(path.ok_or(NotRead("invalidPath", "path is the name of an attribute"))?)
            }
        };
        // To add a value to an attribute that has one is to replace it.
        let value = match path {
            None if op == "remove" => {
                return Err(NotRead("noTarget", "what is removed has a path"));
            }
            Some(path) if is_active(path) => {
                if op == "remove" {
                    return Err(NotRead("mutability", "active has a value always"));
                }
                Some(value.unwrap_or(&Value::Null))
            }
            // It has no parts, and is not a list to choose from.
            Some(path) if part_of(path).is_some_and(is_active) => {
                return Err(NotRead("invalidPath", "active is one value"));
            }
            Some(path) if !path.eq_ignore_ascii_case(SCIM_USER_SCHEMA) => None,
            _ => {
                let attributes = value.and_then(Value::as_object);
                let attributes =
                    attributes.ok_or(syntax("without a path, value has attributes"))?;
                let of_user = named(attributes, called(SCIM_USER_SCHEMA))?;
                let of_user = of_user.and_then(Value::as_object);
                let of_user = of_user.map(|user| named(user, is_active)).transpose()?;
                match (named(attributes, is_active)?, of_user.flatten()) {
                    (Some(_), Some(_)) => return Err(syntax("active is there twice")),
                    (one, other) => one.or(other),
                }
            }
        };
        if let Some(value) = value {
            after = Some(active_value(value)?);
        }
    }
    Ok(after)
}

/// The attribute that `path` is about a part of, or chooses values of.
fn part_of(path: &str) -> Option<&str> {
    let schema = path.get(..SCIM_USER_SCHEMA.len());
    let of_user = schema.is_some_and(|schema| schema.eq_ignore_ascii_case(SCIM_USER_SCHEMA));
    // The schema has a dot of its own.
    let from = if of_user { SCIM_USER_SCHEMA.len() } else { 0 };
    let end = path[from..].find(['.', '['])?;
    Some(path[..from + end].trim_end())
}

/// Revokes the tokens of a user, if the ID is a `cave_uid`. The error is the
/// answer: the provider sends the request again then.
async fn end_tokens(state: &ScimState, id: &str) -> Result<(), axum::response::Response> {
    let Ok(uid) = uuid::Uuid::parse_str(id) else {
        return Ok(());
    };
    let ended = state.token_store.revoke_all_for_user(uid).await;
    ended.map_err(|error| {
        tracing::error!(%error, "SCIM: the tokens of a user were not revoked");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "The change was not kept" })),
        )
            .into_response()
    })
}

async fn scim_patch_user(
    State(state): State<Arc<ScimState>>,
    Path(id): Path<String>,
    Json(patch): Json<serde_json::Value>,
) -> axum::response::Response {
    let Some(before) = state.users.read().await.get(&id).map(|user| user.active) else {
        return no_such_user();
    };
    let after = match active_after(&patch) {
        Ok(after) => after,
        Err(error) => return error.into_response(),
    };
    // This can wait for another server, so nobody waits for the users then.
    if !after.unwrap_or(before) {
        if let Err(answer) = end_tokens(&state, &id).await {
            return answer;
        }
    }
    let mut users = state.users.write().await;
    let Some(user) = users.get_mut(&id) else {
        return no_such_user();
    };
    if let Some(active) = after {
        user.active = active;
    }
    if !user.active {
        warn!(scim_user = %user.user_name, "SCIM: user deactivated — all PATs revoked");
    }
    (StatusCode::OK, Json(user.clone())).into_response()
}

fn no_such_user() -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "User not found" })),
    )
        .into_response()
}

async fn scim_delete_user(
    State(state): State<Arc<ScimState>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    if !state.users.read().await.contains_key(&id) {
        return no_such_user();
    }
    if let Err(answer) = end_tokens(&state, &id).await {
        return answer;
    }
    match state.users.write().await.remove(&id) {
        Some(user) => {
            info!(scim_user = %user.user_name, "SCIM: user deprovisioned");
            StatusCode::NO_CONTENT.into_response()
        }
        None => no_such_user(),
    }
}

/// Build the SCIM 2.0 axum router.  Mount at the app level with
/// `app.merge(scim_router(token_store))`.
pub fn scim_router(token_store: Arc<TokenStore>) -> Router {
    let state = Arc::new(ScimState::new(token_store));

    Router::new()
        .route(
            "/scim/v2/Users",
            get(scim_list_users).post(scim_create_user),
        )
        .route(
            "/scim/v2/Users/{id}",
            get(scim_get_user)
                .put(scim_replace_user)
                .patch(scim_patch_user)
                .delete(scim_delete_user),
        )
        .with_state(state)
}
