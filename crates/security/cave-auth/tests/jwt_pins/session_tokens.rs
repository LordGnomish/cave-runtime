// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! HS256 session tokens: issued by `auth_routes::create_token`, read by the
//! middleware of `jwt_middleware`.
//!
//! The router under test is `auth_routes::router()` with
//! `for_developers()` behind the middleware,
//! with the token route and `/open/` among the paths that need no token. A
//! refusal is the middleware's 401 with `Authentication failed: <reason>`.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use axum::{Json, Router};
use cave_auth::auth_routes;
use cave_auth::jwt_middleware::{AuthState, JwtClaims, make_auth_middleware};
use serde_json::{Value, json};

use crate::{FAR_FUTURE, HS256_HEADER, bearer, fixtures, send};

fn app() -> Router {
    let state = Arc::new(AuthState {
        jwt_secret: fixtures::SESSION_SECRET.to_string(),
        bypass_paths: vec!["/api/auth/token".to_string(), "/open/".to_string()],
    });
    auth_routes::router()
        .merge(auth_routes::for_developers())
        .route("/open/subject", get(open_subject))
        .layer(axum::middleware::from_fn(make_auth_middleware(state)))
}

/// Under `/open/`: the subject the middleware attached, if any.
async fn open_subject(claims: Option<Extension<JwtClaims>>) -> Json<Value> {
    Json(json!({ "sub": claims.map(|Extension(claims)| claims.sub) }))
}

/// The claims `/api/auth/me` reports for `fixtures::SESSION`.
fn stored_claims() -> Value {
    json!({
        "sub": "fixture-user",
        "email": "fixture-user@example.com",
        "roles": ["platform_admin", "dev"],
        "exp": FAR_FUTURE,
    })
}

/// The reason in the middleware's 401 for `token`.
async fn refusal(token: &str) -> String {
    let (status, body) = send(app(), bearer("/api/auth/me", token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let message = body["error"].as_str().expect("error is text");
    message
        .strip_prefix("Authentication failed: ")
        .unwrap_or_else(|| panic!("unexpected error text: {message}"))
        .to_string()
}

#[tokio::test]
async fn stored_token_is_accepted_with_its_claims() {
    let (status, body) = send(app(), bearer("/api/auth/me", fixtures::SESSION)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, stored_claims());
}

#[tokio::test]
async fn stored_token_is_accepted_from_the_session_cookie() {
    let request = Request::builder()
        .uri("/api/auth/me")
        .header(
            header::COOKIE,
            format!("theme=dark; cave_session={}", fixtures::SESSION),
        )
        .body(Body::empty())
        .expect("request");
    let (status, body) = send(app(), request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, stored_claims());
}

#[tokio::test]
async fn issued_token_is_accepted_by_the_middleware() {
    crate::environment();
    let request = Request::builder()
        .method("POST")
        .uri("/api/auth/token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "sub": "issued-user",
                "email": "issued-user@example.com",
                "roles": ["dev"],
            })
            .to_string(),
        ))
        .expect("request");
    let before = chrono::Utc::now().timestamp();
    let (status, body) = send(app(), request).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["expires_in"], json!(3600));
    let token = body["token"].as_str().expect("token is text");
    assert_eq!(token.split('.').next(), Some(HS256_HEADER));

    let (status, claims) = send(app(), bearer("/api/auth/me", token)).await;
    assert_eq!(status, StatusCode::OK, "{claims}");
    assert_eq!(claims["sub"], json!("issued-user"));
    assert_eq!(claims["email"], json!("issued-user@example.com"));
    assert_eq!(claims["roles"], json!(["dev"]));
    let exp = claims["exp"].as_i64().expect("exp is an integer");
    assert!((before + 3600..=before + 3605).contains(&exp), "{exp}");
}

#[tokio::test]
async fn token_the_secret_did_not_sign_is_refused() {
    assert_eq!(
        refusal(fixtures::SESSION_OTHER_SECRET).await,
        "InvalidSignature"
    );
    assert_eq!(
        refusal(fixtures::SESSION_CLAIMS_CHANGED).await,
        "InvalidSignature"
    );
    assert_eq!(
        refusal(fixtures::SESSION_SIGNATURE_EMPTY).await,
        "InvalidSignature"
    );
}

/// The key is the same, and they are for the realm that has given them out.
#[tokio::test]
async fn realm_tokens_are_refused() {
    let access = refusal(fixtures::realm_access()).await;
    assert_eq!(access, "InvalidAudience");
    let refresh = refusal(fixtures::realm_refresh()).await;
    assert!(refresh.contains("missing field `email`"), "{refresh}");
}

#[tokio::test]
async fn tokens_of_other_algorithms_are_refused() {
    assert_eq!(refusal(fixtures::SESSION_HS384).await, "InvalidAlgorithm");
    assert_eq!(refusal(fixtures::PROVIDER).await, "InvalidAlgorithm");
    let reason = refusal(fixtures::SESSION_ALG_NONE).await;
    assert!(
        reason.starts_with("JSON error: unknown variant `none`"),
        "{reason}"
    );
}

#[tokio::test]
async fn expired_token_is_refused() {
    assert_eq!(refusal(fixtures::SESSION_EXPIRED).await, "ExpiredSignature");
}

/// The claim set of a session has a required integer `exp`.
#[tokio::test]
async fn token_without_an_integer_exp_is_refused() {
    let reason = refusal(fixtures::SESSION_NO_EXP).await;
    assert!(
        reason.starts_with("JSON error: missing field `exp`"),
        "{reason}"
    );
    let reason = refusal(fixtures::SESSION_EXP_TEXT).await;
    assert!(
        reason.starts_with("JSON error: invalid type: string"),
        "{reason}"
    );
}

/// The middleware is configured with no audience of its own, so a token
/// that is addressed to an audience is not for it.
#[tokio::test]
async fn token_that_carries_an_audience_is_refused() {
    assert_eq!(refusal(fixtures::SESSION_AUD_TEXT).await, "InvalidAudience");
    assert_eq!(
        refusal(fixtures::SESSION_AUD_EMPTY_LIST).await,
        "InvalidAudience"
    );
}

#[tokio::test]
async fn text_that_is_not_a_token_is_refused() {
    assert_eq!(refusal("not-a-token").await, "InvalidToken");
    assert_eq!(refusal(fixtures::SESSION_TWO_PARTS).await, "InvalidToken");
    let reason = refusal(fixtures::SESSION_HEADER_NOT_JSON).await;
    assert!(reason.starts_with("JSON error: "), "{reason}");
    let reason = refusal(fixtures::SESSION_CLAIMS_NOT_JSON).await;
    assert!(reason.starts_with("JSON error: "), "{reason}");
}

/// The signature part is decoded before it is compared: text that is not
/// base64url is reported as that, not as a signature mismatch.
#[tokio::test]
async fn signature_part_that_is_not_base64url_is_refused() {
    let reason = refusal(fixtures::SESSION_SIGNATURE_NOT_BASE64).await;
    assert!(reason.starts_with("Base64 error: "), "{reason}");
}

/// A header parameter outside RFC 7515 is accepted when its value is text.
/// With a value of any other JSON type the header is not read.
#[tokio::test]
async fn unknown_header_parameters_have_to_be_text() {
    let (status, body) = send(
        app(),
        bearer("/api/auth/me", fixtures::SESSION_HEADER_EXTRA_TEXT),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, stored_claims());

    let reason = refusal(fixtures::SESSION_HEADER_EXTRA_NUMBER).await;
    assert!(
        reason.starts_with("JSON error: invalid type: integer `1`, expected a string"),
        "{reason}"
    );
}

/// RFC 7519 section 4.1.5: a token is not accepted before its `nbf`.
#[tokio::test]
async fn token_whose_nbf_is_in_the_future_is_refused() {
    assert_eq!(
        refusal(fixtures::SESSION_NBF_FUTURE).await,
        "ImmatureSignature"
    );
}

/// On a path that needs no token the handler runs in any case; it sees the
/// claims of a token the middleware would accept and nothing otherwise.
#[tokio::test]
async fn path_that_needs_no_token_gets_the_claims_of_an_acceptable_token_only() {
    let (status, body) = send(app(), bearer("/open/subject", fixtures::SESSION)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "sub": "fixture-user" }));

    for token in [fixtures::SESSION_EXPIRED, fixtures::SESSION_OTHER_SECRET] {
        let (status, body) = send(app(), bearer("/open/subject", token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "sub": null }));
    }
}
