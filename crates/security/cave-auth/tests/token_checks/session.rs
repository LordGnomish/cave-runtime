// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The HS256 session token of `jwt_middleware`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cave_auth::jwt_middleware::{AuthState, make_auth_middleware};
use hmac::{Hmac, KeyInit, Mac};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;

use crate::{now, with};

async fn answer(secret: &str, header: &Header, changed: Value) -> StatusCode {
    let claims = json!({
        "sub": "user-1", "email": "user@example.com", "roles": [], "exp": now() + 300,
    });
    let claims = with(claims, changed);
    let token = match EncodingKey::from_secret(secret.as_bytes()) {
        Ok(key) => encode(header, &claims, &key).expect("a token"),
        // The library does not sign with an empty key. Others do.
        Err(_) => {
            let part = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
            let text = format!("{}.{}", part(json!(header)), part(claims));
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any length");
            mac.update(text.as_bytes());
            let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
            format!("{text}.{signature}")
        }
    };
    let state = Arc::new(AuthState {
        jwt_secret: secret.to_owned(),
        bypass_paths: vec![],
    });
    let app = Router::new()
        .route("/", get(|| async { "in" }))
        .layer(axum::middleware::from_fn(make_auth_middleware(state)));
    let request = Request::builder()
        .uri("/")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("a request");
    app.oneshot(request).await.expect("an answer").status()
}

#[tokio::test]
async fn a_session_token_is_not_accepted_before_nbf() {
    let hs256 = Header::new(Algorithm::HS256);
    let secret = "test-only";
    assert_eq!(answer(secret, &hs256, json!({})).await, StatusCode::OK);
    let past = json!({"nbf": now() - 5});
    assert_eq!(answer(secret, &hs256, past).await, StatusCode::OK);
    for nbf in [json!(now() + 600), json!("soon")] {
        assert_eq!(
            answer(secret, &hs256, json!({"nbf": nbf})).await,
            StatusCode::UNAUTHORIZED,
            "{nbf}"
        );
    }
}

#[tokio::test]
async fn a_session_token_with_any_audience_is_refused() {
    let hs256 = Header::new(Algorithm::HS256);
    for aud in [json!("another"), json!(["another"]), json!(5), json!({})] {
        assert_eq!(
            answer("test-only", &hs256, json!({"aud": aud})).await,
            StatusCode::UNAUTHORIZED,
            "{aud}"
        );
    }
}

#[tokio::test]
async fn a_critical_header_parameter_is_refused() {
    let mut critical = Header::new(Algorithm::HS256);
    critical.crit = Some(vec!["exp".into()]);
    assert_eq!(
        answer("test-only", &critical, json!({})).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_empty_secret_verifies_nothing() {
    let hs256 = Header::new(Algorithm::HS256);
    assert_eq!(
        answer("", &hs256, json!({})).await,
        StatusCode::UNAUTHORIZED
    );
}
