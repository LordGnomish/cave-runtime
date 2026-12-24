// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use super::login::may_give;
use crate::VaultState;
use crate::error::{VaultError, VaultResult};
use crate::response::VaultResponse;
use axum::{
    Router,
    extract::{Json, Path, State},
    http::HeaderMap,
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

fn extract_token(headers: &HeaderMap) -> VaultResult<String> {
    headers
        .get("x-vault-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .ok_or(VaultError::BadToken)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LdapConfig {
    pub url: String,
    pub starttls: bool,
    pub tls_min_version: String,
    pub bind_dn: String,
    pub bind_pass: String,
    pub user_dn: String,
    pub user_attr: String,
    pub group_dn: String,
    pub group_attr: String,
    pub group_filter: String,
    pub certificate: String,
    pub token_ttl: i64,
    pub token_max_ttl: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LdapGroup {
    pub name: String,
    pub policies: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LdapUser {
    pub username: String,
    pub policies: Vec<String>,
    pub groups: Vec<String>,
}

#[derive(Default)]
pub struct LdapStore {
    pub config: LdapConfig,
    pub groups: HashMap<String, LdapGroup>,
    pub users: HashMap<String, LdapUser>,
}

pub async fn configure(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<LdapConfig>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let mut store = state.ldap_store.write().await;
    store.config = body;
    Ok(VaultResponse::new())
}

pub async fn read_config(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.ldap_store.read().await;
    let mut cfg = serde_json::to_value(&store.config).unwrap_or_default();
    // Mask bind_pass
    if let Some(obj) = cfg.as_object_mut() {
        obj.remove("bind_pass");
    }
    Ok(VaultResponse::new().with_data(cfg))
}

#[derive(Deserialize)]
pub struct GroupRequest {
    pub policies: Option<Vec<String>>,
}

pub async fn create_group(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(group_name): Path<String>,
    Json(body): Json<GroupRequest>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let policies = body.policies.unwrap_or_default();
    may_give(&state, &headers, &policies).await?;
    let mut store = state.ldap_store.write().await;
    store.groups.insert(
        group_name.clone(),
        LdapGroup {
            name: group_name,
            policies,
        },
    );
    Ok(VaultResponse::new())
}

pub async fn read_group(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(group_name): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.ldap_store.read().await;
    let group = store
        .groups
        .get(&group_name)
        .ok_or_else(|| VaultError::NotFound(format!("group {} not found", group_name)))?;
    Ok(VaultResponse::new().with_data(serde_json::to_value(group).unwrap_or_default()))
}

pub async fn delete_group(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(group_name): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let mut store = state.ldap_store.write().await;
    store.groups.remove(&group_name);
    Ok(VaultResponse::new())
}

pub async fn list_groups(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.ldap_store.read().await;
    let keys: Vec<String> = store.groups.keys().cloned().collect();
    Ok(VaultResponse::new().with_data(json!({ "keys": keys })))
}

#[derive(Deserialize)]
pub struct UserPolicyRequest {
    pub policies: Option<Vec<String>>,
    pub groups: Option<Vec<String>>,
}

pub async fn create_user_policy(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(body): Json<UserPolicyRequest>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let policies = body.policies.unwrap_or_default();
    may_give(&state, &headers, &policies).await?;
    let mut store = state.ldap_store.write().await;
    store.users.insert(
        username.clone(),
        LdapUser {
            username: username,
            policies,
            groups: body.groups.unwrap_or_default(),
        },
    );
    Ok(VaultResponse::new())
}

pub async fn delete_user_policy(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let mut store = state.ldap_store.write().await;
    store.users.remove(&username);
    Ok(VaultResponse::new())
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

/// Refused: a password is checked by the directory, and the server has no
/// connection to one. Users, groups and the configuration are stored for when
/// it does.
pub async fn login(
    State(_state): State<Arc<VaultState>>,
    Path(_username): Path<String>,
    Json(_body): Json<LoginRequest>,
) -> Result<VaultResponse, VaultError> {
    Err(VaultError::InvalidRequest(
        "LDAP logins are not available: this server cannot ask a directory about a password".into(),
    ))
}

pub fn router(state: Arc<VaultState>) -> Router {
    Router::new()
        .route("/v1/auth/ldap/config", post(configure).get(read_config))
        .route("/v1/auth/ldap/groups", get(list_groups))
        .route(
            "/v1/auth/ldap/groups/{group_name}",
            post(create_group).get(read_group).delete(delete_group),
        )
        .route(
            "/v1/auth/ldap/users/{username}",
            post(create_user_policy).delete(delete_user_policy),
        )
        .route("/v1/auth/ldap/login/{username}", post(login))
        .with_state(state)
}
