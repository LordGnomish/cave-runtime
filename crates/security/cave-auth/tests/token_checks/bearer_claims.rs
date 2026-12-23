// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Claims of an access token, through both layers of the crate:
//! `middleware::auth_middleware` and `auth_middleware::AuthLayer`.

use std::sync::{Arc, Once};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::middleware::Next;
use axum::routing::get;
use cave_auth::auth_middleware::{AuthLayer, AuthLayerConfig};
use cave_auth::jwks::JwksCache;
use cave_auth::middleware::{CaveAuthLayer, auth_middleware};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{AUDIENCE, ISSUER, KeySetServer, claims, key, now, with};

async fn status(app: Router, token: &str) -> StatusCode {
    let request = Request::builder()
        .uri("/")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("a request");
    app.oneshot(request).await.expect("an answer").status()
}

fn function_layer(jwks_uri: &str, audience: &str, issuer: &str) -> Router {
    let layer = Arc::new(CaveAuthLayer::new(
        Arc::new(JwksCache::new(jwks_uri.to_owned())),
        audience.to_owned(),
        issuer.to_owned(),
    ));
    Router::new()
        .route("/", get(|| async { "in" }))
        .layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: Next| {
                let layer = layer.clone();
                async move { auth_middleware(layer, request, next).await }
            },
        ))
}

fn tower_layer(jwks_uri: &str) -> Router {
    tower_layer_for(jwks_uri, AUDIENCE, ISSUER)
}

fn tower_layer_for(jwks_uri: &str, audience: &str, issuer: &str) -> Router {
    static SET: Once = Once::new();
    SET.call_once(|| {
        // SAFETY: written once, to a fixed value, before anything in this
        // binary reads it.
        unsafe { std::env::set_var("CAVE_JWT_SECRET", "test-only") }
    });
    Router::new()
        .route("/", get(|| async { "in" }))
        .layer(AuthLayer::new(AuthLayerConfig {
            jwks_uri: jwks_uri.to_owned(),
            audience: audience.to_owned(),
            issuer: issuer.to_owned(),
        }))
}

/// What both layers answer to a token with `changed` in its claims.
async fn answers(changed: Value) -> [StatusCode; 2] {
    let server = KeySetServer::start(vec![key(0).jwk(json!({"kid": "a"}))]).await;
    let token = key(0).token(&crate::header(Some("a")), &with(claims(), changed));
    [
        status(function_layer(&server.uri, AUDIENCE, ISSUER), &token).await,
        status(tower_layer(&server.uri), &token).await,
    ]
}

const IN: [StatusCode; 2] = [StatusCode::OK; 2];
const REFUSED: [StatusCode; 2] = [StatusCode::UNAUTHORIZED; 2];

#[tokio::test]
async fn the_audience_is_a_text_or_a_list_of_texts_that_names_this_service() {
    for aud in [json!(AUDIENCE), json!(["another", AUDIENCE])] {
        assert_eq!(answers(json!({"aud": aud})).await, IN, "{aud}");
    }
    for aud in [
        json!("another"),
        json!([]),
        json!(["another"]),
        json!([AUDIENCE, 5]),
        json!(5),
        json!({"aud": AUDIENCE}),
        json!(true),
    ] {
        assert_eq!(answers(json!({"aud": aud})).await, REFUSED, "{aud}");
    }
}

#[tokio::test]
async fn an_audience_that_is_null_or_missing_is_refused() {
    assert_eq!(answers(json!({"aud": null})).await, REFUSED);

    let server = KeySetServer::start(vec![key(0).jwk(json!({"kid": "a"}))]).await;
    let mut null = claims();
    null["aud"] = Value::Null;
    let token = key(0).token(&crate::header(Some("a")), &null);
    let app = function_layer(&server.uri, AUDIENCE, ISSUER);
    assert_eq!(status(app, &token).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        status(tower_layer(&server.uri), &token).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_token_is_not_accepted_before_nbf() {
    assert_eq!(answers(json!({"nbf": now() - 10})).await, IN);
    // RFC 7519 section 4.1.5 allows some leeway; it is 60 seconds.
    assert_eq!(answers(json!({"nbf": now() + 20})).await, IN);
    assert_eq!(answers(json!({"nbf": now() + 600})).await, REFUSED);
    assert_eq!(answers(json!({"nbf": "soon"})).await, REFUSED);
}

#[tokio::test]
async fn a_keycloak_token_of_another_kind_is_not_an_access_token() {
    assert_eq!(answers(json!({"typ": "Bearer"})).await, IN);
    for typ in ["ID", "Refresh", "Offline", "Logout", "DPoP"] {
        assert_eq!(answers(json!({"typ": typ})).await, REFUSED, "{typ}");
    }
}

#[tokio::test]
async fn a_token_bound_to_a_key_is_not_a_bearer_token() {
    // RFC 9449 section 7.2: no proof of the key comes with the request.
    let bound = json!({"cnf": {"jkt": "A".repeat(43)}});
    assert_eq!(answers(bound).await, REFUSED);
}

#[tokio::test]
async fn a_layer_without_issuer_or_audience_refuses_every_token() {
    let server = KeySetServer::start(vec![key(0).jwk(json!({"kid": "a"}))]).await;
    for (audience, issuer) in [("", ISSUER), (AUDIENCE, ""), ("", "")] {
        let own = with(claims(), json!({"aud": audience, "iss": issuer}));
        let token = key(0).token(&crate::header(Some("a")), &own);
        for app in [
            function_layer(&server.uri, audience, issuer),
            tower_layer_for(&server.uri, audience, issuer),
        ] {
            assert_eq!(status(app, &token).await, StatusCode::UNAUTHORIZED);
        }
    }
}

#[tokio::test]
async fn both_layers_choose_the_key_in_the_same_way() {
    let mut critical = crate::header(Some("a"));
    critical.crit = Some(vec!["b64".into()]);
    let good = || crate::header(Some("a"));
    for (key_has, header, expected) in [
        (json!({"kid": "a"}), good(), IN),
        (json!({}), good(), IN),
        (json!({"kid": "a"}), critical, REFUSED),
        (json!({"kid": "b"}), good(), REFUSED),
        (json!({"kid": "a", "use": "enc"}), good(), REFUSED),
        (json!({"kid": "a", "key_ops": ["encrypt"]}), good(), REFUSED),
        (json!({"kid": "a", "alg": "PS256"}), good(), REFUSED),
    ] {
        let server = KeySetServer::start(vec![key(0).jwk(key_has.clone())]).await;
        let token = key(0).token(&header, &claims());
        let answers = [
            status(function_layer(&server.uri, AUDIENCE, ISSUER), &token).await,
            status(tower_layer(&server.uri), &token).await,
        ];
        assert_eq!(answers, expected, "{key_has} {header:?}");
    }
}
