// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Axum middleware for JWT authentication.
//! Validates tokens, extracts CaveIdentity, injects into request extensions.

use crate::claims::RawClaims;
use crate::jwks::{JwksCache, verify_with_cache};
use axum::{
    Json,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use cave_core::types::CaveIdentity;
use jsonwebtoken::{Algorithm, Validation};
use serde_json::json;
use std::sync::Arc;
use tracing::{debug, warn};

/// Auth layer that validates JWTs and injects CaveIdentity into request extensions.
#[derive(Clone)]
pub struct CaveAuthLayer {
    jwks_cache: Arc<JwksCache>,
    audience: String,
    issuer: String,
}

impl CaveAuthLayer {
    pub fn new(jwks_cache: Arc<JwksCache>, audience: String, issuer: String) -> Self {
        Self {
            jwks_cache,
            audience,
            issuer,
        }
    }
}

/// Middleware function — use with `axum::middleware::from_fn_with_state`.
pub async fn auth_middleware(
    state: Arc<CaveAuthLayer>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    // Extract Bearer token
    let token = match extract_bearer_token(&req) {
        Some(t) => t,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Missing or invalid Authorization header" })),
            )
                .into_response();
        }
    };

    match authenticate(&state, &token).await {
        Ok(Ok(identity)) => {
            debug!(cave_uid = %identity.cave_uid, tenant = %identity.tenant_id, "Authenticated");
            req.extensions_mut().insert(identity);
            next.run(req).await
        }
        Ok(Err(reason)) => {
            warn!(%reason, "Token refused");
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Invalid or expired token" })),
            )
                .into_response()
        }
        Err(error) => {
            warn!(%error, "Failed to fetch JWKS");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Authentication service unavailable" })),
            )
                .into_response()
        }
    }
}

/// The identity of an RS256 access token of the provider, or why there is
/// none. The outer error is for a key set that is not available.
async fn authenticate(
    state: &CaveAuthLayer,
    token: &str,
) -> Result<Result<CaveIdentity, String>, String> {
    // An empty value would be compared like any other one.
    if state.audience.is_empty() || state.issuer.is_empty() {
        return Ok(Err("no issuer or no audience is configured".to_string()));
    }
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[&state.audience]);
    validation.set_issuer(&[&state.issuer]);
    validation.set_required_spec_claims(&["exp", "aud", "iss"]);
    validation.validate_nbf = true;

    let verified = verify_with_cache::<RawClaims>(token, &state.jwks_cache, &validation).await?;
    Ok(verified
        .map_err(|refusal| refusal.to_string())
        .and_then(|data| data.claims.to_identity()))
}

fn extract_bearer_token(req: &Request<Body>) -> Option<String> {
    req.headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(|s| s.to_string())
}
