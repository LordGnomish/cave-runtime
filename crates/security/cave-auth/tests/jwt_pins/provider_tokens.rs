// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! RS256 tokens of an identity provider, verified with the keys of the
//! provider's JWKS document.
//!
//! The crate has two layers for this: the function `middleware::
//! auth_middleware` around a `CaveAuthLayer`, and the Tower layer
//! `auth_middleware::AuthLayer`. Every case runs through both. The JWKS
//! document is served on a loopback port for the duration of one test and
//! fetched by the `JwksCache` of the layer under test.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::routing::get;
use axum::{Json, Router};
use cave_auth::auth_middleware::{AuthCtx, AuthLayer, AuthLayerConfig};
use cave_auth::jwks::JwksCache;
use cave_auth::middleware::{CaveAuthLayer, auth_middleware};
use cave_core::types::CaveIdentity;
use serde_json::{Value, json};

use crate::{FAR_FUTURE, bearer, fixtures, send};

const ISSUER: &str = "https://idp.example.com/oauth2/default";
const AUDIENCE: &str = "cave-runtime-fixture";

fn rsa_key(kid: &str, modulus: &str) -> Value {
    json!({"kty": "RSA", "kid": kid, "use": "sig", "alg": "RS256", "n": modulus, "e": "AQAB"})
}

fn key_a() -> Value {
    rsa_key("fixture-rsa-a", fixtures::RSA_A_N)
}

fn key_b() -> Value {
    rsa_key("fixture-rsa-b", fixtures::RSA_B_N)
}

fn document(keys: Vec<Value>) -> Value {
    json!({ "keys": keys })
}

/// Serves `document` at `/jwks` on a loopback port and returns its URL.
async fn serve(document: Value) -> String {
    let app = Router::new().route(
        "/jwks",
        get(move || {
            let document = document.clone();
            async move { Json(document) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let address = listener.local_addr().expect("the bound address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("the server runs");
    });
    format!("http://{address}/jwks")
}

/// The URL of a loopback port that nothing listens on.
async fn unreachable() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let address = listener.local_addr().expect("the bound address");
    drop(listener);
    format!("http://{address}/jwks")
}

async fn identity(Extension(identity): Extension<CaveIdentity>) -> Json<Value> {
    Json(json!({
        "cave_uid": identity.cave_uid,
        "tenant_id": identity.tenant_id,
        "env": identity.env,
        "roles": identity.roles,
        "groups": identity.groups,
        "email": identity.email,
        "exp": identity.exp.timestamp(),
    }))
}

async fn context(AuthCtx(context): AuthCtx) -> Json<Value> {
    Json(json!({
        "cave_uid": context.cave_uid,
        "roles": context.roles,
        "groups": context.groups,
        "email": context.email,
        "permissions": context.permissions,
        "sub": context.okta_claims["sub"],
    }))
}

/// `token` through `middleware::auth_middleware`, with the JWKS at
/// `jwks_uri`.
async fn through_function(jwks_uri: String, token: &str) -> (StatusCode, Value) {
    let layer = Arc::new(CaveAuthLayer::new(
        Arc::new(JwksCache::new(jwks_uri)),
        AUDIENCE.to_string(),
        ISSUER.to_string(),
    ));
    let app = Router::new()
        .route("/identity", get(identity))
        .layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: Next| {
                let layer = layer.clone();
                async move { auth_middleware(layer, request, next).await }
            },
        ));
    send(app, bearer("/identity", token)).await
}

/// `token` through `auth_middleware::AuthLayer`, with the JWKS at
/// `jwks_uri`.
async fn through_tower_layer(jwks_uri: String, token: &str) -> (StatusCode, Value) {
    crate::environment();
    let layer = AuthLayer::new(AuthLayerConfig {
        jwks_uri,
        audience: AUDIENCE.to_string(),
        issuer: ISSUER.to_string(),
    });
    let app = Router::new().route("/context", get(context)).layer(layer);
    send(app, bearer("/context", token)).await
}

/// Both layers accept `token` with the keys of `jwks` and attach the
/// identity of the stored claims.
async fn assert_accepted(jwks: Value, token: &str) {
    let (status, body) = through_function(serve(jwks.clone()).await, token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "cave_uid": "550e8400-e29b-41d4-a716-446655440000",
            "tenant_id": "tenant-a",
            "env": "test",
            "roles": ["platform_admin"],
            "groups": ["platform-admin"],
            "email": "fixture-user@example.com",
            "exp": FAR_FUTURE,
        })
    );

    let (status, body) = through_tower_layer(serve(jwks).await, token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "cave_uid": "550e8400-e29b-41d4-a716-446655440000",
            "roles": ["platform_admin"],
            "groups": ["platform-admin"],
            "email": "fixture-user@example.com",
            "permissions": ["*"],
            "sub": "00u-fixture-user",
        })
    );
}

/// Both layers answer `token` with 401 when the keys are those of `jwks`.
async fn assert_refused(jwks: Value, token: &str) {
    let expected = json!({ "error": "Invalid or expired token" });
    let (status, body) = through_function(serve(jwks.clone()).await, token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{token}");
    assert_eq!(body, expected, "{token}");
    let (status, body) = through_tower_layer(serve(jwks).await, token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{token}");
    assert_eq!(body, expected, "{token}");
}

#[tokio::test]
async fn stored_token_is_accepted_with_the_key_that_signed_it() {
    assert_accepted(document(vec![key_a()]), fixtures::PROVIDER).await;
    assert_accepted(document(vec![key_a()]), fixtures::PROVIDER_NO_KID).await;
}

#[tokio::test]
async fn every_key_of_the_document_is_tried() {
    let both = document(vec![key_b(), key_a()]);
    assert_accepted(both.clone(), fixtures::PROVIDER).await;
    assert_accepted(both, fixtures::PROVIDER_KEY_B).await;
}

#[tokio::test]
async fn keys_of_other_types_in_the_document_are_passed_over() {
    let mixed = document(vec![
        json!({"kty": "EC", "kid": "ec", "crv": "P-256", "x": fixtures::P256_A_X, "y": fixtures::P256_A_Y}),
        json!({"kty": "oct", "kid": "hmac", "alg": "HS256", "k": "Zml4dHVyZS1vY3Qta2V5LXRlc3Qtb25seQ"}),
        key_a(),
    ]);
    assert_accepted(mixed, fixtures::PROVIDER).await;
}

#[tokio::test]
async fn token_no_key_of_the_document_signed_is_refused() {
    assert_refused(document(vec![key_a()]), fixtures::PROVIDER_KEY_B).await;
    assert_refused(document(vec![key_a()]), fixtures::PROVIDER_CLAIMS_CHANGED).await;
    assert_refused(document(vec![]), fixtures::PROVIDER).await;
}

#[tokio::test]
async fn tokens_of_other_algorithms_are_refused() {
    let refused = [
        fixtures::PROVIDER_RS384,
        fixtures::PROVIDER_HS256,
        fixtures::PROVIDER_ALG_NONE,
        fixtures::SESSION,
    ];
    for token in refused {
        assert_refused(document(vec![key_a()]), token).await;
    }
}

#[tokio::test]
async fn expired_token_is_refused() {
    assert_refused(document(vec![key_a()]), fixtures::PROVIDER_EXPIRED).await;
    assert_refused(document(vec![key_a()]), fixtures::PROVIDER_EXP_TEXT).await;
}

#[tokio::test]
async fn token_for_another_audience_or_of_another_issuer_is_refused() {
    assert_refused(document(vec![key_a()]), fixtures::PROVIDER_OTHER_AUDIENCE).await;
    assert_refused(document(vec![key_a()]), fixtures::PROVIDER_OTHER_ISSUER).await;
}

#[tokio::test]
async fn text_that_is_not_a_token_is_refused() {
    assert_refused(document(vec![key_a()]), "not-a-token").await;
}

#[tokio::test]
async fn token_of_a_1024_bit_key_is_refused() {
    let short = document(vec![rsa_key("fixture-rsa-short", fixtures::RSA_SHORT_N)]);
    assert_refused(short, fixtures::PROVIDER_SHORT_KEY).await;
}

#[tokio::test]
async fn document_that_cannot_be_fetched_is_a_server_side_answer() {
    let expected = json!({ "error": "Authentication service unavailable" });
    let (status, body) = through_function(unreachable().await, fixtures::PROVIDER).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, expected);
    let (status, body) = through_tower_layer(unreachable().await, fixtures::PROVIDER).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body, expected);
}

/// A document is usable only if every key in it names an algorithm the
/// cache knows; one key with another `alg` makes the whole document
/// unreadable.
#[tokio::test]
async fn document_with_a_key_of_an_unknown_algorithm_is_not_read() {
    let jwks = document(vec![
        json!({"kty": "RSA", "kid": "enc", "use": "enc", "alg": "RSA-OAEP-384", "n": fixtures::RSA_B_N, "e": "AQAB"}),
        key_a(),
    ]);

    let error = JwksCache::new(serve(jwks.clone()).await)
        .get_keys()
        .await
        .expect_err("the document is not read");
    assert!(error.starts_with("JWKS parse failed: "), "{error}");

    let expected = json!({ "error": "Authentication service unavailable" });
    let (status, body) = through_function(serve(jwks.clone()).await, fixtures::PROVIDER).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, expected);
    let (status, body) = through_tower_layer(serve(jwks).await, fixtures::PROVIDER).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body, expected);
}

#[tokio::test]
async fn cache_returns_the_keys_of_the_document() {
    let jwks = document(vec![
        key_a(),
        key_b(),
        json!({"kty": "EC", "kid": "ec", "crv": "P-256", "x": fixtures::P256_A_X, "y": fixtures::P256_A_Y}),
    ]);
    let cache = JwksCache::new(serve(jwks).await);
    let keys = cache.get_keys().await.expect("the document is read").keys;
    let kids: Vec<_> = keys
        .iter()
        .map(|key| key.common.key_id.as_deref())
        .collect();
    assert_eq!(
        kids,
        [Some("fixture-rsa-a"), Some("fixture-rsa-b"), Some("ec")]
    );
    assert_eq!(cache.refresh().await.expect("a second fetch").keys, keys);
}

/// Header parameters the layers do not use are ignored, whatever their JSON
/// type.
#[tokio::test]
async fn unknown_header_parameters_are_ignored() {
    assert_accepted(
        document(vec![key_a()]),
        fixtures::PROVIDER_HEADER_EXTRA_NUMBER,
    )
    .await;
}
