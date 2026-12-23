// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a personal token and a service token may do: no more than whoever has
//! made it, and what is written on it.

use std::sync::{Arc, Once};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use cave_auth::auth_middleware::{AuthCtx, AuthLayer, AuthLayerConfig};
use cave_auth::tokens::{PATScope, TokenStore};
use cave_core::types::CaveRole;
use tower::ServiceExt;
use uuid::Uuid;

const ALICE: Uuid = Uuid::from_u128(1);

fn limited(scopes: &[&str]) -> PATScope {
    PATScope::Limited(scopes.iter().map(|&scope| scope.to_owned()).collect())
}

/// Whether the layer lets `token` do each of `permissions`.
async fn may(store: &TokenStore, token: &str, permissions: &[&str]) -> Vec<bool> {
    static SET: Once = Once::new();
    SET.call_once(|| {
        // SAFETY: written once, to a fixed value, before anything in this
        // binary reads it.
        unsafe { std::env::set_var("CAVE_JWT_SECRET", "test-only") }
    });
    let wanted: Vec<_> = permissions.iter().map(|&name| name.to_owned()).collect();
    let layer = AuthLayer::new(AuthLayerConfig {
        jwks_uri: "http://127.0.0.1:9/jwks".into(),
        audience: "cave".into(),
        issuer: "https://idp.example.com".into(),
    })
    .with_token_store(Arc::new(store.clone()));
    let answer = move |AuthCtx(context): AuthCtx| {
        let may: Vec<_> = wanted
            .iter()
            .map(|one| context.has_permission(one))
            .collect();
        async move { serde_json::to_string(&may).expect("JSON") }
    };
    let app = Router::new().route("/", get(answer)).layer(layer);
    let request = Request::builder()
        .uri("/")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("a request");
    let response = app.oneshot(request).await.expect("an answer");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1000).await;
    serde_json::from_slice(&body.expect("the body")).expect("JSON")
}

const READ: &str = "cave-flags:read";
const WRITE: &str = "cave-flags:write";
const MANAGE: &str = "cave-flags:manage";
const OTHER: &str = "cave-logs:read";

async fn personal(role: CaveRole, scope: PATScope) -> Vec<bool> {
    let store = TokenStore::new(b"");
    let token = store.create_pat(ALICE, "t", vec![role], scope, 1).await;
    may(&store, &token, &[READ, WRITE, MANAGE, OTHER]).await
}

#[tokio::test]
async fn a_full_token_has_what_the_roles_of_its_owner_have() {
    for (role, expected) in [
        (CaveRole::PlatformAdmin, [true, true, true, true]),
        (CaveRole::TenantAdmin, [true, true, true, true]),
        (CaveRole::Developer, [true, true, false, true]),
        (CaveRole::TenantViewer, [true, false, false, true]),
        (CaveRole::Auditor, [false, false, false, true]),
    ] {
        let may = personal(role.clone(), PATScope::Full).await;
        assert_eq!(may, expected, "{role:?}");
    }
}

#[tokio::test]
async fn a_limited_token_has_what_is_on_it_and_no_more_than_its_owner() {
    for (role, scopes, expected) in [
        // Less than the owner, also for the administrator.
        (
            CaveRole::PlatformAdmin,
            &[READ][..],
            [true, false, false, false],
        ),
        (CaveRole::Developer, &[READ], [true, false, false, false]),
        // Not more than the owner.
        (
            CaveRole::TenantViewer,
            &[READ, WRITE],
            [true, false, false, false],
        ),
        (
            CaveRole::TenantViewer,
            &["cave-flags:*"],
            [true, false, false, false],
        ),
        (CaveRole::TenantViewer, &["*"], [true, false, false, true]),
        (
            CaveRole::Developer,
            &["cave-flags:*"],
            [true, true, false, false],
        ),
        (
            CaveRole::PlatformAdmin,
            &["cave-flags:*"],
            [true, true, true, false],
        ),
        (CaveRole::PlatformAdmin, &["*"], [true, true, true, true]),
        (CaveRole::PlatformAdmin, &[], [false, false, false, false]),
    ] {
        let may = personal(role.clone(), limited(scopes)).await;
        assert_eq!(may, expected, "{role:?} {scopes:?}");
    }
}

#[tokio::test]
async fn a_token_follows_the_roles_of_its_owner() {
    let store = TokenStore::new(b"");
    let roles = vec![CaveRole::Developer];
    let token = store.create_pat(ALICE, "t", roles, PATScope::Full, 1).await;
    let other = Uuid::from_u128(2);
    store.set_roles(other, vec![CaveRole::PlatformAdmin]).await;
    assert_eq!(may(&store, &token, &[READ, WRITE]).await, [true, true]);
    store.set_roles(ALICE, vec![CaveRole::TenantViewer]).await;
    assert_eq!(may(&store, &token, &[READ, WRITE]).await, [true, false]);
}

#[tokio::test]
async fn a_token_ends_with_its_time() {
    let store = TokenStore::new(b"");
    let roles = || vec![CaveRole::Developer];
    let ended = store
        .create_pat(ALICE, "t", roles(), PATScope::Full, 0)
        .await;
    assert!(store.validate_pat(&ended).await.is_none());
    let ended = store.create_service_token("s", vec![], 0).await;
    assert!(store.validate_service_token(&ended).await.is_none());
}

#[tokio::test]
async fn a_service_token_has_the_role_it_is_made_with() {
    let store = TokenStore::new(b"");
    let all = [READ, WRITE, MANAGE, OTHER];
    // Without a role it has its scopes alone.
    let token = store.create_service_token("s", vec![WRITE.into()], 1).await;
    let claims = store.validate_service_token(&token).await.expect("claims");
    assert_eq!(claims.role, None);
    assert_eq!(may(&store, &token, &all).await, [false, true, false, false]);

    let token = store
        .create_service_token_with_role("s", CaveRole::PlatformViewer, vec![], 1)
        .await;
    let claims = store.validate_service_token(&token).await.expect("claims");
    assert_eq!(claims.role, Some(CaveRole::PlatformViewer));
    assert_eq!(may(&store, &token, &all).await, [true, false, false, true]);
}
