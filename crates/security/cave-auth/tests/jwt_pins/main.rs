// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The three places where this crate issues or reads JSON Web Tokens,
//! driven through the public API with literal tokens:
//!
//! * `session_tokens` — HS256 session tokens: `auth_routes` issues them and
//!   `jwt_middleware` reads them.
//! * `realm_tokens` — the HS256 access and refresh tokens of
//!   `keycloak::token_endpoint`.
//! * `realm_grants` — who gets a realm token: the client and the user.
//! * `provider_tokens` — RS256 tokens of an identity provider, verified
//!   with the keys of its JWKS document by `middleware` and by
//!   `auth_middleware`.
//!
//! The tokens in `fixtures.rs` are fixed texts: signed once and never
//! regenerated, or, for the realm tokens under the key of the process, put
//! together to the same text every time.
//! So each test states what the crate does with one fixed input: which
//! tokens it accepts and with which claims, which it refuses, and how the
//! refusal is answered. A change in any of these, for example after an
//! update of the `jsonwebtoken` dependency, shows up as a failing test.

use std::sync::Once;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

mod fixtures;
mod provider_tokens;
mod realm_grants;
mod realm_tokens;
mod session_tokens;

/// 2100-01-01T00:00:00Z, the `exp` of every stored token that is not
/// expired.
const FAR_FUTURE: i64 = 4_102_444_800;

/// `{"typ":"JWT","alg":"HS256"}` in base64url: the header part of every
/// HS256 token the crate issues and of every stored HS256 token.
const HS256_HEADER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9";

/// `auth_routes::create_token`, `keycloak::token_endpoint` and
/// `AuthLayer::new` take their secret from the process environment, and the
/// first also asks for `CAVE_DEV_MODE`. Both variables are set here, once for
/// the whole test binary; every test that reaches one of the three calls this
/// first.
fn environment() {
    static SET: Once = Once::new();
    SET.call_once(|| {
        // SAFETY: the two variables are written exactly once and to fixed
        // values. Everything in this binary that reads them does so through
        // `std::env::var` after calling `environment()`, so it either waits
        // for this closure or runs after it.
        unsafe {
            std::env::set_var("CAVE_JWT_SECRET", fixtures::SESSION_SECRET);
            std::env::set_var("CAVE_DEV_MODE", "true");
        }
    });
}

/// `GET uri` with `token` as a bearer token.
fn bearer(uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request")
}

/// Sends one request through `app` and returns the status with the JSON
/// body (`Value::Null` for an empty or non-JSON body).
async fn send(app: Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.oneshot(request).await.expect("the router answers");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the body is in memory");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}
