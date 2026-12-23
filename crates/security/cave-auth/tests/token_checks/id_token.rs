// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The ID token and the authorization code flow of `oidc::OidcClient`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::Form;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine as _;
use cave_auth::jwks::JwksCache;
use cave_auth::oidc::OidcClient;
use jsonwebtoken::Algorithm;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ISSUER, KeySetServer, header, key, now, serve, with};

const CLIENT: &str = "cave-client";
const NONCE: &str = "nonce-of-the-request";
const ACCESS: &str = "opaque-access-token";

fn id_claims() -> Value {
    json!({
        "iss": ISSUER, "aud": CLIENT, "sub": "user-1", "nonce": NONCE,
        "iat": now(), "exp": now() + 300,
    })
}

fn at_hash(token: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&Sha256::digest(token)[..16])
}

async fn client() -> OidcClient {
    let keys = KeySetServer::start(vec![key(0).jwk(json!({"kid": "a"}))]).await;
    OidcClient::new(
        ISSUER.into(),
        CLIENT.into(),
        None,
        "https://app.example.com/callback".into(),
    )
    .with_key_set(Arc::new(JwksCache::new(keys.uri)))
}

/// Whether an ID token with `changed` in its claims is accepted.
async fn accepted(changed: Value) -> bool {
    let token = key(0).token(&header(Some("a")), &with(id_claims(), changed));
    client()
        .await
        .verify_id_token(&token, Some(NONCE), Some(ACCESS))
        .await
        .is_ok()
}

#[tokio::test]
async fn the_claims_of_an_id_token_are_checked() {
    assert!(accepted(json!({})).await);
    for changed in [
        json!({"iss": "https://idp.example.org"}),
        json!({"iss": null}),
        json!({"aud": "another"}),
        json!({"aud": null}),
        json!({"aud": 5}),
        json!({"aud": ["another"]}),
        json!({"exp": now() - 600}),
        json!({"exp": null}),
        json!({"iat": null}),
        json!({"iat": now() + 600}),
        json!({"nbf": now() + 600}),
        json!({"nonce": "another"}),
        json!({"nonce": null}),
        json!({"sub": null}),
        json!({"sub": ""}),
    ] {
        assert!(!accepted(changed.clone()).await, "{changed}");
    }
}

#[tokio::test]
async fn several_audiences_need_the_authorized_party() {
    let both = json!([CLIENT, "another"]);
    assert!(accepted(json!({"aud": both, "azp": CLIENT})).await);
    assert!(!accepted(json!({"aud": both})).await);
    assert!(!accepted(json!({"aud": both, "azp": "another"})).await);
    assert!(!accepted(json!({"azp": "another"})).await);
}

#[tokio::test]
async fn at_hash_belongs_to_the_access_token() {
    assert!(accepted(json!({"at_hash": at_hash(ACCESS)})).await);
    assert!(!accepted(json!({"at_hash": at_hash("another")})).await);
    assert!(!accepted(json!({"at_hash": ""})).await);
}

#[tokio::test]
async fn an_id_token_has_the_algorithm_that_is_set() {
    let token = key(0).token(&header(Some("a")), &id_claims());
    let other = client().await.with_id_token_algorithm(Algorithm::PS256);
    assert!(
        other
            .verify_id_token(&token, Some(NONCE), None)
            .await
            .is_err()
    );

    let mut ps256 = header(Some("a"));
    ps256.alg = Algorithm::PS256;
    let token = key(0).token(&ps256, &id_claims());
    assert!(
        other
            .verify_id_token(&token, Some(NONCE), None)
            .await
            .is_ok()
    );
    let rs256 = client().await;
    assert!(
        rs256
            .verify_id_token(&token, Some(NONCE), None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn without_a_key_set_no_id_token_is_accepted() {
    let client = OidcClient::new(ISSUER.into(), CLIENT.into(), None, String::new());
    let token = key(0).token(&header(Some("a")), &id_claims());
    assert!(
        client
            .verify_id_token(&token, Some(NONCE), None)
            .await
            .is_err()
    );
}

/// A token endpoint that gives `response`, with the claims of `changed` in
/// an ID token for `nonce` if there is one.
async fn token_endpoint(response: Value) -> (String, Arc<Mutex<Vec<HashMap<String, String>>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let app = Router::new().route(
        "/token",
        post(move |Form(form): Form<HashMap<String, String>>| {
            seen.lock().expect("requests").push(form);
            let response = response.clone();
            async move { Json(response) }
        }),
    );
    (format!("{}/token", serve(app).await), requests)
}

fn answer(id_token: Option<String>) -> Value {
    let mut answer = json!({
        "access_token": ACCESS, "token_type": "Bearer", "expires_in": 300, "scope": "openid",
    });
    if let Some(token) = id_token {
        answer["id_token"] = json!(token);
    }
    answer
}

#[tokio::test]
async fn the_code_flow_ends_with_a_verified_id_token() {
    let client = client().await;
    let (request, verifier) = client.begin_auth("openid email").await;
    let nonce = request.nonce.clone().expect("a nonce is sent");
    let id_token = key(0).token(
        &header(Some("a")),
        &with(id_claims(), json!({"nonce": nonce})),
    );
    let (endpoint, requests) = token_endpoint(answer(Some(id_token))).await;
    client
        .complete_auth("code", &request.state, &verifier.0, &endpoint)
        .await
        .expect("the flow ends well");
    assert_eq!(
        requests.lock().expect("requests")[0]["code_verifier"],
        verifier.0
    );

    // A state is good for one answer.
    let again = client
        .complete_auth("code", &request.state, &verifier.0, &endpoint)
        .await;
    let error = again.expect_err("the state is used up");
    assert!(!error.contains(&request.state), "{error}");
}

#[tokio::test]
async fn the_code_flow_refuses_another_id_token_or_none() {
    let foreign = key(1).token(&header(Some("a")), &id_claims());
    let other_nonce = key(0).token(&header(Some("a")), &id_claims());
    let mut not_bearer = answer(None);
    not_bearer["token_type"] = json!("mac");
    for (scope, response) in [
        ("openid", answer(Some(foreign))),
        ("openid", answer(Some(other_nonce))),
        ("openid", answer(None)),
        ("email", not_bearer),
    ] {
        let client = client().await;
        let (request, verifier) = client.begin_auth(scope).await;
        let (endpoint, _) = token_endpoint(response.clone()).await;
        let result = client
            .complete_auth("code", &request.state, &verifier.0, &endpoint)
            .await;
        assert!(result.is_err(), "{response}");
    }
}

#[tokio::test]
async fn the_verifier_is_the_one_of_the_request() {
    let client = client().await;
    let (endpoint, requests) = token_endpoint(answer(None)).await;
    let (request, _) = client.begin_auth("email").await;
    let other = "a".repeat(43);
    assert!(
        client
            .complete_auth("code", &request.state, &other, &endpoint)
            .await
            .is_err()
    );
    assert!(requests.lock().expect("requests").is_empty());
}

#[tokio::test]
async fn an_answer_of_the_provider_is_not_part_of_the_error() {
    let app = Router::new().route(
        "/token",
        post(|| async { (axum::http::StatusCode::BAD_REQUEST, "internal detail") }),
    );
    let endpoint = format!("{}/token", serve(app).await);
    let client = client().await;
    let (request, verifier) = client.begin_auth("email").await;
    let error = client
        .complete_auth("code", &request.state, &verifier.0, &endpoint)
        .await
        .expect_err("the provider says no");
    assert!(!error.contains("internal detail"), "{error}");
    let error = client
        .refresh_tokens("refresh", &endpoint)
        .await
        .expect_err("the provider says no");
    assert!(!error.contains("internal detail"), "{error}");
}

#[tokio::test]
async fn a_refreshed_id_token_is_verified() {
    let client = client().await;
    let good = key(0).token(
        &header(Some("a")),
        &with(id_claims(), json!({"nonce": null})),
    );
    let (endpoint, _) = token_endpoint(answer(Some(good))).await;
    assert!(client.refresh_tokens("refresh", &endpoint).await.is_ok());
    let foreign = key(1).token(&header(Some("a")), &id_claims());
    let (endpoint, _) = token_endpoint(answer(Some(foreign))).await;
    assert!(client.refresh_tokens("refresh", &endpoint).await.is_err());
}
