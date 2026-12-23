// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use super::login::{SignedIn, may_give};
use super::outside_token;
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
#[serde(default, deny_unknown_fields)]
pub struct KubernetesConfig {
    pub kubernetes_host: String,
    pub kubernetes_ca_cert: String,
    pub token_reviewer_jwt: String,
    pub disable_local_ca_jwt: bool,
    /// Public keys as PEM that the cluster signs the tokens of service
    /// accounts with.
    pub pem_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KubernetesRole {
    pub name: String,
    pub bound_service_account_names: Vec<String>,
    pub bound_service_account_namespaces: Vec<String>,
    /// The `aud` that a token has to have. Empty: any or none.
    #[serde(default)]
    pub audience: String,
    pub token_ttl: i64,
    pub token_max_ttl: i64,
    pub token_policies: Vec<String>,
}

#[derive(Default)]
pub struct KubernetesStore {
    pub config: KubernetesConfig,
    pub roles: HashMap<String, KubernetesRole>,
}

pub async fn configure(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<KubernetesConfig>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    outside_token::check_keys("pem_keys", &body.pem_keys)?;
    let mut store = state.kubernetes_store.write().await;
    // Whoever has the keys can sign in with every role.
    let roles = store.roles.values();
    let given: Vec<_> = roles.flat_map(|role| role.token_policies.clone()).collect();
    may_give(&state, &headers, &given).await?;
    store.config = body;
    Ok(VaultResponse::new())
}

pub async fn read_config(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.kubernetes_store.read().await;
    let mut shown = serde_json::to_value(&store.config).unwrap_or_default();
    // Whether there is a token, and not which one.
    if let Some(shown) = shown.as_object_mut() {
        shown.remove("token_reviewer_jwt");
        let is_set = !store.config.token_reviewer_jwt.is_empty();
        shown.insert("token_reviewer_jwt_set".into(), is_set.into());
    }
    Ok(VaultResponse::new().with_data(shown))
}

/// What a client writes. A name that is not here is refused: the role would be
/// wider than the client thinks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRoleRequest {
    pub bound_service_account_names: Vec<String>,
    pub bound_service_account_namespaces: Vec<String>,
    #[serde(default)]
    pub audience: String,
    pub token_ttl: Option<String>,
    pub token_max_ttl: Option<String>,
    pub token_policies: Option<Vec<String>>,
}

pub async fn create_role(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(role_name): Path<String>,
    Json(body): Json<CreateRoleRequest>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let role = KubernetesRole {
        name: role_name.clone(),
        bound_service_account_names: body.bound_service_account_names,
        bound_service_account_namespaces: body.bound_service_account_namespaces,
        audience: body.audience,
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
        token_policies: body
            .token_policies
            .unwrap_or_else(|| vec!["default".to_string()]),
    };
    may_give(&state, &headers, &role.token_policies).await?;
    let mut store = state.kubernetes_store.write().await;
    store.roles.insert(role_name, role);
    Ok(VaultResponse::new())
}

pub async fn read_role(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(role_name): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.kubernetes_store.read().await;
    let role = store
        .roles
        .get(&role_name)
        .ok_or_else(|| VaultError::RoleNotFound(role_name))?;
    Ok(VaultResponse::new().with_data(serde_json::to_value(role).unwrap_or_default()))
}

pub async fn delete_role(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(role_name): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let mut store = state.kubernetes_store.write().await;
    store.roles.remove(&role_name);
    Ok(VaultResponse::new())
}

pub async fn list_roles(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.kubernetes_store.read().await;
    let keys: Vec<String> = store.roles.keys().cloned().collect();
    Ok(VaultResponse::new().with_data(json!({ "keys": keys })))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub role: String,
    pub jwt: String,
}

/// A login with the token of a service account that one of the keys in
/// `pem_keys` has signed. The server does not ask the cluster
/// (`TokenReview`).
pub async fn login(
    State(state): State<Arc<VaultState>>,
    Json(body): Json<LoginRequest>,
) -> Result<VaultResponse, VaultError> {
    let store = state.kubernetes_store.read().await;
    let role = store
        .roles
        .get(&body.role)
        .ok_or_else(|| VaultError::RoleNotFound(body.role.clone()))?
        .clone();

    if store.config.pem_keys.is_empty() {
        return Err(VaultError::InvalidRequest(
            "there is no key to check the token with: set pem_keys in the configuration of this \
             auth method"
                .into(),
        ));
    }
    let claims = outside_token::claims(&body.jwt, &store.config.pem_keys, &[])?;
    if !role.audience.is_empty() && !outside_token::is_for(&claims, &role.audience) {
        return Err(VaultError::Auth("audience mismatch".into()));
    }

    let sub = claims.get("sub").and_then(|v| v.as_str()).unwrap_or("");

    // sub format: system:serviceaccount:<namespace>:<name>
    let parts: Vec<&str> = sub.splitn(4, ':').collect();
    let (sa_namespace, sa_name) =
        if parts.len() == 4 && parts[0] == "system" && parts[1] == "serviceaccount" {
            (parts[2], parts[3])
        } else {
            return Err(VaultError::Auth("invalid service account subject".into()));
        };

    let name_ok = role
        .bound_service_account_names
        .contains(&sa_name.to_string())
        || role.bound_service_account_names.contains(&"*".to_string());
    let ns_ok = role
        .bound_service_account_namespaces
        .contains(&sa_namespace.to_string())
        || role
            .bound_service_account_namespaces
            .contains(&"*".to_string());

    if !name_ok || !ns_ok {
        return Err(VaultError::Auth("service account not authorized".into()));
    }

    drop(store);

    let signed_in = SignedIn {
        policies: role.token_policies,
        ttl: role.token_ttl,
        max_ttl: role.token_max_ttl,
        metadata: vec![
            ("service_account_name", sa_name.to_owned()),
            ("service_account_namespace", sa_namespace.to_owned()),
        ],
        ..SignedIn::by(Origin::Kubernetes(body.role))
    };
    signed_in.answer(&state).await
}

pub fn router(state: Arc<VaultState>) -> Router {
    Router::new()
        .route(
            "/v1/auth/kubernetes/config",
            post(configure).get(read_config),
        )
        .route("/v1/auth/kubernetes/role", get(list_roles))
        .route(
            "/v1/auth/kubernetes/role/{role_name}",
            post(create_role).get(read_role).delete(delete_role),
        )
        .route("/v1/auth/kubernetes/login", post(login))
        .with_state(state)
}
