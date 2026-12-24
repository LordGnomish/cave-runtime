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
use cave_auth::tokens::{LONGEST_DAYS, PATScope, TokenStore, TokensError};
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
    let token = store
        .create_pat(ALICE, "t", vec![role], scope, 1)
        .await
        .expect("a token");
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
    let token = store
        .create_pat(ALICE, "t", roles, PATScope::Full, 1)
        .await
        .expect("a token");
    let other = Uuid::from_u128(2);
    store
        .set_roles(other, vec![CaveRole::PlatformAdmin])
        .await
        .expect("kept");
    assert_eq!(may(&store, &token, &[READ, WRITE]).await, [true, true]);
    store
        .set_roles(ALICE, vec![CaveRole::TenantViewer])
        .await
        .expect("kept");
    assert_eq!(may(&store, &token, &[READ, WRITE]).await, [true, false]);
}

#[tokio::test]
async fn a_token_ends_with_its_time() {
    let store = TokenStore::new(b"");
    let roles = || vec![CaveRole::Developer];
    let ended = store
        .create_pat(ALICE, "t", roles(), PATScope::Full, 0)
        .await
        .expect("a token");
    assert!(store.validate_pat(&ended).await.is_none());
    let ended = store
        .create_service_token("s", vec![], 0)
        .await
        .expect("a token");
    assert!(store.validate_service_token(&ended).await.is_none());
}

#[tokio::test]
async fn a_service_token_has_the_role_it_is_made_with() {
    let store = TokenStore::new(b"");
    let all = [READ, WRITE, MANAGE, OTHER];
    // Without a role it has its scopes alone.
    let token = store
        .create_service_token("s", vec![WRITE.into()], 1)
        .await
        .expect("a token");
    let claims = store.validate_service_token(&token).await.expect("claims");
    assert_eq!(claims.role, None);
    assert_eq!(may(&store, &token, &all).await, [false, true, false, false]);

    let token = store
        .create_service_token_with_role("s", CaveRole::PlatformViewer, vec![], 1)
        .await
        .expect("a token");
    let claims = store.validate_service_token(&token).await.expect("claims");
    assert_eq!(claims.role, Some(CaveRole::PlatformViewer));
    assert_eq!(may(&store, &token, &all).await, [true, false, false, true]);
}

#[tokio::test]
async fn an_entry_says_nothing_about_its_token() {
    let store = TokenStore::new(b"");
    let roles = vec![CaveRole::Developer];
    let token = store
        .create_pat(ALICE, "t", roles, PATScope::Full, 1)
        .await
        .expect("a token");
    let [entry] = &store.list_pats(ALICE).await.expect("entries")[..] else {
        panic!("one entry");
    };
    let entry = serde_json::to_string(entry).expect("JSON").replace('-', "");
    let secret = token.strip_prefix("cave_pat_").expect("the prefix");
    // 32 random bytes in base64url.
    assert_eq!(secret.len(), 43);
    for start in 0..=secret.len() - 8 {
        assert!(!entry.contains(&secret[start..start + 8]), "{start}");
    }
    let service = store
        .create_service_token("s", vec![], 1)
        .await
        .expect("a token");
    let secret = service.strip_prefix("cave_svc_").expect("the prefix");
    assert_eq!(secret.len(), 43);
    let claims = store.validate_service_token(&service).await.expect("good");
    assert!(!service.contains(&claims.token_id.simple().to_string()));
}

#[tokio::test]
async fn a_token_that_is_over_is_not_renewed() {
    let store = TokenStore::new(b"");
    let create = |days| {
        let store = store.clone();
        async move {
            let roles = vec![CaveRole::Developer];
            store
                .create_pat(ALICE, "t", roles, PATScope::Full, days)
                .await
                .expect("a token");
            let ids = store.list_pats(ALICE).await.expect("entries");
            ids.iter().map(|entry| entry.token_id).next().expect("one")
        }
    };
    let ended = create(0).await;
    assert_eq!(store.rotate_pat(ended, ALICE).await.expect("kept"), None);
    store.revoke_all_for_user(ALICE).await.expect("kept");

    let good = create(1).await;
    assert_eq!(
        store
            .rotate_pat(good, Uuid::from_u128(2))
            .await
            .expect("kept"),
        None
    );
    let renewed = store
        .rotate_pat(good, ALICE)
        .await
        .expect("kept")
        .expect("renewed");
    assert!(store.validate_pat(&renewed).await.is_some());
    // It was revoked by that.
    assert_eq!(store.rotate_pat(good, ALICE).await.expect("kept"), None);
    let [entry] = &store.list_pats(ALICE).await.expect("entries")[..] else {
        panic!("one entry");
    };
    store.revoke_all_for_user(ALICE).await.expect("kept");
    assert_eq!(
        store.rotate_pat(entry.token_id, ALICE).await.expect("kept"),
        None
    );
}

#[tokio::test]
async fn what_is_on_a_token_is_the_limit_for_bindings_too() {
    use cave_auth::auth_middleware::AuthContext;
    use cave_auth::rbac::{BindingScope, RbacEngine, ResourceBinding, ResourcePolicy, RoleBinding};
    use cave_core::types::TokenType;

    let engine = RbacEngine::new();
    engine
        .add_binding(RoleBinding {
            binding_id: Uuid::from_u128(9),
            cave_uid: ALICE,
            role: "platform-admin".into(),
            scope: BindingScope::Platform,
        })
        .await;
    let context = |limits: Option<&[&str]>| AuthContext {
        cave_uid: ALICE,
        email: None,
        roles: vec![],
        permissions: vec![],
        groups: vec![],
        okta_claims: serde_json::json!({}),
        token_type: TokenType::PersonalAccessToken,
        limits: limits.map(|limits| limits.iter().map(|&one| one.to_owned()).collect()),
    };
    for (limits, expected) in [
        (None, [true, true]),
        (Some(&["cave-flags:read"][..]), [true, false]),
        (Some(&["cave-flags:*"]), [true, true]),
        (Some(&[]), [false, false]),
    ] {
        let context = context(limits);
        let mut may = Vec::new();
        for action in ["read", "write"] {
            let scope = BindingScope::Platform;
            may.push(
                engine
                    .is_allowed_for(&context, "cave-flags", action, &scope)
                    .await,
            );
        }
        assert_eq!(may, expected, "{limits:?}");
    }

    // The same for the list of one resource.
    engine
        .add_resource_policy(ResourcePolicy {
            resource_type: "project".into(),
            resource_id: "p".into(),
            bindings: vec![ResourceBinding {
                cave_uid: ALICE,
                permissions: vec!["*".into()],
            }],
        })
        .await;
    for (limits, expected) in [
        (None, true),
        (Some(&["cave-flags:write"][..]), true),
        (Some(&["cave-flags:read"]), false),
    ] {
        let context = context(limits);
        let may = engine
            .is_allowed_on_resource_for(&context, "project", "p", "cave-flags:write")
            .await;
        assert_eq!(may, expected, "{limits:?}");
    }
}

#[tokio::test]
async fn a_token_has_a_longest_time() {
    let store = TokenStore::new(b"");
    let days = |days| {
        let store = &store;
        async move {
            let roles = vec![CaveRole::Developer];
            store
                .create_pat(ALICE, "t", roles, PATScope::Full, days)
                .await
        }
    };
    let hours = |hours| {
        let store = &store;
        async move { store.create_service_token("s", vec![], hours).await }
    };
    for good in [0, 1, LONGEST_DAYS] {
        assert!(
            days(good).await.is_ok() && hours(good * 24).await.is_ok(),
            "{good}"
        );
    }
    for bad in [-1, LONGEST_DAYS + 1, 100_000_000, i64::MAX, i64::MIN] {
        assert!(matches!(days(bad).await, Err(TokensError::Time)), "{bad}");
        let bad = bad.saturating_mul(24);
        assert!(matches!(hours(bad).await, Err(TokensError::Time)), "{bad}");
    }
}
