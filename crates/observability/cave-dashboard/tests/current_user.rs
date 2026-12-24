// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `GET /api/user` is about whoever asks.

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use cave_auth::jwt_middleware::JwtClaims;
use cave_dashboard::{DashboardState, router};
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

async fn asked_by(role: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .uri("/api/user")
        .body(Body::empty())
        .unwrap();
    if let Some(role) = role {
        // The front door of the server puts them there.
        request.extensions_mut().insert(JwtClaims {
            sub: "somebody".into(),
            email: "somebody@example.com".into(),
            roles: vec![role.into()],
            tenant_id: None,
            exp: 0,
        });
    }
    let app = router(Arc::new(DashboardState::new()));
    let answer = app.oneshot(request).await.unwrap();
    let status = answer.status();
    let body = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

/// The names of the roles are those of an organization in Grafana.
#[tokio::test]
async fn it_says_who_asks_and_what_the_roles_give() {
    for (role, in_org, is_admin) in [
        ("platform_admin", "Admin", true),
        ("developer", "Editor", false),
        ("viewer", "Viewer", false),
        ("tenant_admin", "None", false),
        ("something", "None", false),
    ] {
        let (status, user) = asked_by(Some(role)).await;
        assert_eq!(status, 200, "{role}");
        assert_eq!(user["login"], "somebody", "{role}");
        assert_eq!(user["email"], "somebody@example.com", "{role}");
        assert_eq!(user["orgRole"], in_org, "{role}");
        assert_eq!(user["isGrafanaAdmin"], is_admin, "{role}");
    }
}

#[tokio::test]
async fn it_is_about_nobody_when_nobody_is_signed_in() {
    assert_eq!(asked_by(None).await.0, 401);
}
