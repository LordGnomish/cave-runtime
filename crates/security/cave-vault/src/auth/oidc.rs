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
pub struct OidcConfig {
    pub oidc_discovery_url: String,
    pub oidc_client_id: String,
    pub oidc_client_secret: String,
    pub bound_issuer: String,
    pub jwks_url: String,
    /// Public keys as PEM. A token is taken if one of them has signed it.
    pub jwt_validation_pubkeys: Vec<String>,
    pub jwt_supported_algs: Vec<String>,
    pub default_role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcRole {
    pub name: String,
    pub role_type: String, // "jwt" or "oidc"
    pub bound_audiences: Vec<String>,
    pub bound_subject: String,
    pub bound_claims: HashMap<String, String>,
    pub user_claim: String,
    pub token_ttl: i64,
    pub token_max_ttl: i64,
    pub token_policies: Vec<String>,
    pub allowed_redirect_uris: Vec<String>,
    pub groups_claim: String,
    pub claim_mappings: HashMap<String, String>,
}

impl Default for OidcRole {
    fn default() -> Self {
        Self {
            name: String::new(),
            role_type: "jwt".to_string(),
            bound_audiences: Vec::new(),
            bound_subject: String::new(),
            bound_claims: HashMap::new(),
            user_claim: "sub".to_string(),
            token_ttl: 3600,
            token_max_ttl: 0,
            token_policies: vec!["default".to_string()],
            allowed_redirect_uris: Vec::new(),
            groups_claim: String::new(),
            claim_mappings: HashMap::new(),
        }
    }
}

#[derive(Default)]
pub struct OidcStore {
    pub config: OidcConfig,
    pub roles: HashMap<String, OidcRole>,
}

pub async fn configure(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Json(body): Json<OidcConfig>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    outside_token::check_keys("jwt_validation_pubkeys", &body.jwt_validation_pubkeys)?;
    let mut store = state.oidc_store.write().await;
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
    let store = state.oidc_store.read().await;
    let mut cfg = serde_json::to_value(&store.config).unwrap_or_default();
    if let Some(obj) = cfg.as_object_mut() {
        obj.remove("oidc_client_secret");
    }
    Ok(VaultResponse::new().with_data(cfg))
}

/// What a client writes. A name that is not here is refused: the role would be
/// wider than the client thinks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRoleRequest {
    pub role_type: Option<String>,
    pub bound_audiences: Option<Vec<String>>,
    pub bound_subject: Option<String>,
    pub bound_claims: Option<HashMap<String, String>>,
    pub user_claim: Option<String>,
    pub token_ttl: Option<String>,
    pub token_max_ttl: Option<String>,
    pub token_policies: Option<Vec<String>>,
    pub allowed_redirect_uris: Option<Vec<String>>,
    pub groups_claim: Option<String>,
}

pub async fn create_role(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(role_name): Path<String>,
    Json(body): Json<CreateRoleRequest>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let mut store = state.oidc_store.write().await;
    let known = store.roles.get(&role_name).cloned();
    let mut role = known.unwrap_or_else(|| OidcRole {
        name: role_name.clone(),
        ..Default::default()
    });
    if let Some(rt) = body.role_type {
        role.role_type = rt;
    }
    if let Some(aud) = body.bound_audiences {
        role.bound_audiences = aud;
    }
    if let Some(sub) = body.bound_subject {
        role.bound_subject = sub;
    }
    if let Some(claims) = body.bound_claims {
        role.bound_claims = claims;
    }
    if let Some(uc) = body.user_claim {
        role.user_claim = uc;
    }
    if let Some(ttl) = body.token_ttl {
        role.token_ttl = crate::token::parse_duration(&ttl);
    }
    if let Some(ttl) = body.token_max_ttl {
        role.token_max_ttl = crate::token::parse_duration(&ttl);
    }
    if let Some(p) = body.token_policies {
        role.token_policies = p;
    }
    if let Some(uris) = body.allowed_redirect_uris {
        role.allowed_redirect_uris = uris;
    }
    if let Some(gc) = body.groups_claim {
        role.groups_claim = gc;
    }
    if role.role_type != "jwt" && role.role_type != "oidc" {
        return Err(VaultError::InvalidRequest(
            "role_type is `jwt` or `oidc`".into(),
        ));
    }
    let is_bound = !role.bound_audiences.is_empty()
        || !role.bound_subject.is_empty()
        || !role.bound_claims.is_empty();
    if role.role_type == "jwt" && !is_bound {
        return Err(VaultError::InvalidRequest(
            "a role of the type `jwt` needs one of bound_audiences, bound_subject and \
             bound_claims"
                .into(),
        ));
    }
    may_give(&state, &headers, &role.token_policies).await?;
    store.roles.insert(role_name, role);
    Ok(VaultResponse::new())
}

pub async fn read_role(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
    Path(role_name): Path<String>,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.oidc_store.read().await;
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
    let mut store = state.oidc_store.write().await;
    store.roles.remove(&role_name);
    Ok(VaultResponse::new())
}

pub async fn list_roles(
    State(state): State<Arc<VaultState>>,
    headers: HeaderMap,
) -> Result<VaultResponse, VaultError> {
    let _token = extract_token(&headers)?;
    let store = state.oidc_store.read().await;
    let keys: Vec<String> = store.roles.keys().cloned().collect();
    Ok(VaultResponse::new().with_data(json!({ "keys": keys })))
}

#[derive(Deserialize)]
pub struct JwtLoginRequest {
    pub role: Option<String>,
    pub jwt: String,
}

/// A login with a token that one of the keys in `jwt_validation_pubkeys` has
/// signed. The server fetches no keys: `jwks_url` and `oidc_discovery_url` are
/// stored and not asked.
pub async fn jwt_login(
    State(state): State<Arc<VaultState>>,
    Json(body): Json<JwtLoginRequest>,
) -> Result<VaultResponse, VaultError> {
    let store = state.oidc_store.read().await;
    let role_name = body
        .role
        .clone()
        .or_else(|| {
            if store.config.default_role.is_empty() {
                None
            } else {
                Some(store.config.default_role.clone())
            }
        })
        .ok_or_else(|| VaultError::InvalidRequest("role required".into()))?;
    let role = store
        .roles
        .get(&role_name)
        .ok_or_else(|| VaultError::RoleNotFound(role_name.clone()))?
        .clone();
    if role.role_type != "jwt" {
        return Err(VaultError::InvalidRequest(
            "this role is for a login in the browser, which this server does not have: a login \
             with a token needs a role of the type `jwt`"
                .into(),
        ));
    }

    let config = &store.config;
    if config.jwt_validation_pubkeys.is_empty() {
        return Err(VaultError::InvalidRequest(
            "there is no key to check the token with: set jwt_validation_pubkeys in the \
             configuration of this auth method"
                .into(),
        ));
    }
    let claims = outside_token::claims(
        &body.jwt,
        &config.jwt_validation_pubkeys,
        &config.jwt_supported_algs,
    )?;

    // Validate bound_issuer
    if !config.bound_issuer.is_empty() && claims["iss"] != config.bound_issuer.as_str() {
        return Err(VaultError::Auth("bound_issuer mismatch".into()));
    }

    // Validate bound_claims
    let differs = |(name, value): (&String, &String)| claims[name] != value.as_str();
    if role.bound_claims.iter().any(differs) {
        return Err(VaultError::Auth("bound_claims mismatch".into()));
    }

    // Validate bound_subject
    if !role.bound_subject.is_empty() {
        let sub = claims.get("sub").and_then(|v| v.as_str()).unwrap_or("");
        if sub != role.bound_subject {
            return Err(VaultError::Auth("bound_subject mismatch".into()));
        }
    }

    // Validate bound_audiences: a token for somebody needs a role that is
    // bound to them.
    let is_for = |audience: &String| outside_token::is_for(&claims, audience);
    let has_audience = claims.get("aud").is_some();
    if (has_audience || !role.bound_audiences.is_empty())
        && !role.bound_audiences.iter().any(is_for)
    {
        return Err(VaultError::Auth("bound_audiences mismatch".into()));
    }

    let user_claim_val = claims
        .get(&role.user_claim)
        .and_then(|v| v.as_str())
        .filter(|user| !user.is_empty())
        .ok_or_else(|| VaultError::Auth("the token does not have the user_claim".into()))?;

    drop(store);

    let signed_in = SignedIn {
        metadata: vec![
            ("role", role_name.clone()),
            ("user", user_claim_val.to_owned()),
        ],
        policies: role.token_policies,
        ttl: role.token_ttl,
        max_ttl: role.token_max_ttl,
        ..SignedIn::by(Origin::Jwt(role_name))
    };
    signed_in.answer(&state).await
}

pub fn router(state: Arc<VaultState>) -> Router {
    Router::new()
        .route("/v1/auth/jwt/config", post(configure).get(read_config))
        .route("/v1/auth/jwt/role", get(list_roles))
        .route(
            "/v1/auth/jwt/role/{role_name}",
            post(create_role).get(read_role).delete(delete_role),
        )
        .route("/v1/auth/jwt/login", post(jwt_login))
        .route("/v1/auth/oidc/config", post(configure).get(read_config))
        .route("/v1/auth/oidc/role", get(list_roles))
        .route(
            "/v1/auth/oidc/role/{role_name}",
            post(create_role).get(read_role).delete(delete_role),
        )
        .route("/v1/auth/oidc/login", post(jwt_login))
        .with_state(state)
}
