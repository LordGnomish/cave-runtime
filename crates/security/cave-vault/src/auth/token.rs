// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use super::login::may_renew;
use crate::VaultState;
use crate::core::Capability;
use crate::error::{VaultError, VaultResult};
use crate::response::VaultResponse;
use crate::token::{CreateTokenParams, VaultToken};
use axum::{
    Router,
    extract::{Extension, Json, State},
    http::HeaderMap,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

pub(super) fn extract_token(headers: &HeaderMap) -> VaultResult<String> {
    headers
        .get("x-vault-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .ok_or(VaultError::BadToken)
}

/// What `caller` may ask of a new token on `path`. Without `sudo` there it has
/// the policies of `caller` or fewer, `caller` as its parent and an id of the
/// server's choice; only a `root` token makes another one. The addresses that
/// `caller` is bound to are those of the new token as well.
async fn within_the_rights_of(
    state: &VaultState,
    caller: &VaultToken,
    path: &str,
    mut params: CreateTokenParams,
) -> VaultResult<CreateTokenParams> {
    let no = |reason: &str| Err(VaultError::NotAllowed(reason.to_owned()));
    if caller.num_uses > 0 {
        return no("a token with a number of uses makes no tokens");
    }
    let holds = |name: &str| caller.policies.iter().any(|held| held == name);
    let has_sudo = {
        let policies = state.policy_store.read().await;
        policies.check(&caller.policies, path, &Capability::Sudo)
    };
    let asked = params.policies.as_deref().unwrap_or_default();
    if !holds("root") && asked.iter().any(|name| name == "root") {
        return no("only a token with the policy `root` makes another one");
    }
    if !has_sudo {
        if let Some(more) = asked.iter().find(|name| !holds(name)) {
            return no(&format!("the policy {more:?} takes that policy, or `sudo`"));
        }
        let is_special =
            params.id.is_some() || params.no_parent == Some(true) || params.period.is_some();
        if is_special {
            return no("an id, a period or no parent takes `sudo`");
        }
        if !holds("default") {
            params.no_default_policy = Some(true);
        }
    }
    if !caller.bound_cidrs.is_empty() {
        match params.bound_cidrs {
            Some(_) if !has_sudo => return no("other bound_cidrs take `sudo`"),
            Some(_) => {}
            None => params.bound_cidrs = Some(caller.bound_cidrs.clone()),
        }
    }
    Ok(params)
}

pub async fn create_token(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(params): Json<CreateTokenParams>,
) -> Result<VaultResponse, VaultError> {
    let token_str = extract_token(&headers)?;
    let ts = state.token_store.read().await;
    let caller = ts.lookup(&token_str).ok_or(VaultError::BadToken)?.clone();
    drop(ts);
    let params = within_the_rights_of(&state, &caller, "auth/token/create", params).await?;

    let mut ts = state.token_store.write().await;
    let new_token = ts.create(&params, Some(&caller))?;
    Ok(VaultResponse::new().with_auth(new_token.to_auth_info()))
}

pub async fn create_orphan_token(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(mut params): Json<CreateTokenParams>,
) -> Result<VaultResponse, VaultError> {
    let token_str = extract_token(&headers)?;
    let ts = state.token_store.read().await;
    let caller = ts.lookup(&token_str).ok_or(VaultError::BadToken)?.clone();
    drop(ts);
    params.no_parent = Some(true);
    let params = within_the_rights_of(&state, &caller, "auth/token/create-orphan", params).await?;
    let mut ts = state.token_store.write().await;
    let new_token = ts.create(&params, None)?;
    Ok(VaultResponse::new().with_auth(new_token.to_auth_info()))
}

pub async fn lookup_self(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let token_str = extract_token(&headers)?;
    let ts = state.token_store.read().await;
    let token = ts.lookup(&token_str).ok_or(VaultError::BadToken)?;
    Ok(VaultResponse::new().with_data(serde_json::to_value(token).unwrap_or_default()))
}

#[derive(Deserialize)]
pub struct LookupRequest {
    pub token: Option<String>,
}

pub async fn lookup_token(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<LookupRequest>,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let target = body
        .token
        .ok_or_else(|| VaultError::InvalidRequest("token required".into()))?;
    let ts = state.token_store.read().await;
    let token = ts.lookup(&target).ok_or(VaultError::TokenNotFound)?;
    Ok(VaultResponse::new().with_data(serde_json::to_value(token).unwrap_or_default()))
}

#[derive(Deserialize)]
pub struct LookupAccessorRequest {
    pub accessor: Option<String>,
}

pub async fn lookup_accessor(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<LookupAccessorRequest>,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let accessor = body
        .accessor
        .ok_or_else(|| VaultError::InvalidRequest("accessor required".into()))?;
    let ts = state.token_store.read().await;
    let token = ts
        .lookup_by_accessor(&accessor)
        .ok_or(VaultError::TokenNotFound)?;
    let mut shown = serde_json::to_value(token).unwrap_or_default();
    // An accessor is there to speak of a token without having it.
    shown["id"] = json!("");
    shown["parent"] = json!(null);
    Ok(VaultResponse::new().with_data(shown))
}

#[derive(Deserialize)]
pub struct RenewRequest {
    pub token: Option<String>,
    pub increment: Option<String>,
}

pub async fn renew_token(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<RenewRequest>,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let target = body
        .token
        .ok_or_else(|| VaultError::InvalidRequest("token required".into()))?;
    let increment = body
        .increment
        .as_deref()
        .map(crate::token::parse_duration)
        .unwrap_or(0);
    may_renew(&state, &target).await?;
    let mut ts = state.token_store.write().await;
    let token = ts.renew(&target, increment)?;
    Ok(VaultResponse::new().with_auth(token.to_auth_info()))
}

pub async fn renew_self(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<RenewRequest>,
) -> Result<VaultResponse, VaultError> {
    let token_str = extract_token(&headers)?;
    let increment = body
        .increment
        .as_deref()
        .map(crate::token::parse_duration)
        .unwrap_or(0);
    may_renew(&state, &token_str).await?;
    let mut ts = state.token_store.write().await;
    let token = ts.renew(&token_str, increment)?;
    Ok(VaultResponse::new().with_auth(token.to_auth_info()))
}

#[derive(Deserialize)]
pub struct RevokeRequest {
    pub token: Option<String>,
}

pub async fn revoke_token(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<RevokeRequest>,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let target = body
        .token
        .ok_or_else(|| VaultError::InvalidRequest("token required".into()))?;
    let mut ts = state.token_store.write().await;
    ts.revoke_tree(&target);
    Ok(VaultResponse::new())
}

pub async fn revoke_self(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let token_str = extract_token(&headers)?;
    let mut ts = state.token_store.write().await;
    ts.revoke_tree(&token_str);
    Ok(VaultResponse::new())
}

#[derive(Deserialize)]
pub struct RevokeAccessorRequest {
    pub accessor: Option<String>,
}

pub async fn revoke_accessor(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<RevokeAccessorRequest>,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let accessor = body
        .accessor
        .ok_or_else(|| VaultError::InvalidRequest("accessor required".into()))?;
    let mut ts = state.token_store.write().await;
    let token_id = {
        ts.lookup_by_accessor(&accessor)
            .map(|t| t.id.clone())
            .ok_or(VaultError::TokenNotFound)?
    };
    ts.revoke_tree(&token_id);
    Ok(VaultResponse::new())
}

pub async fn revoke_orphan(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<RevokeRequest>,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let target = body
        .token
        .ok_or_else(|| VaultError::InvalidRequest("token required".into()))?;
    let mut ts = state.token_store.write().await;
    ts.revoke(&target);
    Ok(VaultResponse::new())
}

pub async fn list_accessors(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _caller_token = extract_token(&headers)?;
    let ts = state.token_store.read().await;
    let accessors = ts.list_accessors();
    Ok(VaultResponse::new().with_data(json!({ "keys": accessors })))
}

pub fn router(state: Arc<VaultState>) -> Router {
    Router::new()
        .route("/v1/auth/token/create", post(create_token))
        .route("/v1/auth/token/create-orphan", post(create_orphan_token))
        .route("/v1/auth/token/lookup-self", get(lookup_self))
        .route("/v1/auth/token/lookup", post(lookup_token))
        .route("/v1/auth/token/lookup-accessor", post(lookup_accessor))
        .route("/v1/auth/token/renew", post(renew_token))
        .route("/v1/auth/token/renew-self", post(renew_self))
        .route("/v1/auth/token/revoke", post(revoke_token))
        .route("/v1/auth/token/revoke-self", post(revoke_self))
        .route("/v1/auth/token/revoke-accessor", post(revoke_accessor))
        .route("/v1/auth/token/revoke-orphan", post(revoke_orphan))
        .route("/v1/auth/token/accessors", get(list_accessors))
        .with_state(state)
}
