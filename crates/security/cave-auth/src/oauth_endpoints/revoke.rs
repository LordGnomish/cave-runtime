// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@v22.0.0 services/.../oidc/endpoints/TokenRevocationEndpoint.java
//
//! RFC 7009 — OAuth 2.0 Token Revocation.
//!
//! `POST /realms/{realm}/protocol/openid-connect/revoke` accepts a token
//! and optional `token_type_hint`. Per §2.2 the answer is 200 for an unknown
//! token as well; a hint of another kind is answered with 400 and
//! `unsupported_token_type`.
//!
//! The client authenticates (§2.1), see `client_auth`. A token counts as given
//! back for the client that did it, so one of another client goes on, and the
//! answer does not say that. A refresh token takes its session with it. The
//! list is asked by `keycloak::token_endpoint`, if it has the same store.

use axum::{
    Json, Router,
    extract::{Form, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use serde::Deserialize;

use super::{OAuthEndpointsState, client_auth::authenticate};

#[derive(Debug, Deserialize)]
pub struct RevokeForm {
    pub token: String,
    pub token_type_hint: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

pub async fn revoke(
    State(state): State<OAuthEndpointsState>,
    Path(realm): Path<String>,
    headers: HeaderMap,
    Form(form): Form<RevokeForm>,
) -> impl IntoResponse {
    if !state.has_realm(&realm).await {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"invalid_request"})),
        )
            .into_response();
    }
    // Validate token_type_hint.
    if let Some(hint) = form.token_type_hint.as_deref() {
        if !matches!(hint, "access_token" | "refresh_token") {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"unsupported_token_type"})),
            )
                .into_response();
        }
    }
    let client_id = form.client_id.as_deref();
    let secret = form.client_secret.as_deref();
    let client = match authenticate(&state.clients, &realm, &headers, client_id, secret).await {
        Ok(client) => client,
        Err(refused) => return refused.into_response(),
    };

    // Add to revocation list. RFC 7009: 200 even on unknown token.
    let store = &state.revocations;
    store
        .revoke_for(&realm, &client.client_id, &form.token)
        .await;
    (StatusCode::OK, Json(serde_json::json!({}))).into_response()
}

pub fn router(state: OAuthEndpointsState) -> Router {
    Router::new()
        .route(
            "/realms/{realm}/protocol/openid-connect/revoke",
            post(revoke),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycloak::{
        client::{ClientStore, CreateClientRequest},
        realm::{RealmRequest, RealmStore},
        token_endpoint::KeycloakTokenService,
        user::UserStore,
    };
    use axum::{
        body::Body,
        http::{Request, header},
    };
    use base64::Engine as _;
    use tower::ServiceExt;

    async fn setup() -> (Router, OAuthEndpointsState) {
        let realms = RealmStore::new();
        realms
            .create(RealmRequest {
                id: "r".into(),
                display_name: None,
                enabled: None,
                ssl_required: None,
                registration_allowed: None,
                login_with_email_allowed: None,
                duplicate_emails_allowed: None,
                access_token_lifespan: None,
                sso_session_idle_timeout: None,
            })
            .await
            .unwrap();
        let users = UserStore::new();
        let clients = ClientStore::new();
        clients
            .create(
                "r",
                CreateClientRequest {
                    client_id: "conf".into(),
                    name: None,
                    description: None,
                    enabled: Some(true),
                    public_client: Some(false),
                    secret: Some("sec".into()),
                    redirect_uris: None,
                    web_origins: None,
                    protocol: None,
                },
            )
            .await
            .unwrap();
        clients
            .create(
                "r",
                CreateClientRequest {
                    client_id: "pub".into(),
                    name: None,
                    description: None,
                    enabled: Some(true),
                    public_client: Some(true),
                    secret: None,
                    redirect_uris: None,
                    web_origins: None,
                    protocol: None,
                },
            )
            .await
            .unwrap();
        let state = OAuthEndpointsState::new(realms, clients, users);
        let app = router(state.clone());
        (app, state)
    }

    /// The realm endpoints with the list of `state`, and a token of `conf`.
    async fn issued(state: &OAuthEndpointsState) -> (KeycloakTokenService, String) {
        crate::signing_key::for_unit_tests();
        let service = KeycloakTokenService::new(
            state.realms.clone(),
            state.users.clone(),
            state.clients.clone(),
        )
        .with_revocations(state.revocations.clone());
        let tokens = service.client_credentials_grant("r", "conf", "sec").await;
        (service, tokens.unwrap().access_token)
    }

    // upstream: keycloak/keycloak TokenRevocationTest.java:revokeKnownTokenReturns200
    #[tokio::test]
    async fn revoke_known_returns_200() {
        let (app, state) = setup().await;
        let (service, token) = issued(&state).await;
        assert!(service.introspect("r", &token).await.active);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/r/protocol/openid-connect/revoke")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "token={token}&client_id=conf&client_secret=sec"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!service.introspect("r", &token).await.active);
    }

    // upstream: keycloak/keycloak TokenRevocationTest.java:revokeUnknownToken200Anyway
    #[tokio::test]
    async fn revoke_unknown_returns_200_per_rfc7009() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/r/protocol/openid-connect/revoke")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from("token=nope&client_id=pub"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // upstream: keycloak/keycloak TokenRevocationTest.java:unsupportedTokenTypeRejected
    #[tokio::test]
    async fn unsupported_token_type_rejected() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/r/protocol/openid-connect/revoke")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from("token=t&token_type_hint=jwt&client_id=pub"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // upstream: keycloak/keycloak TokenRevocationTest.java:basicAuthAccepted
    #[tokio::test]
    async fn basic_auth_accepted() {
        let (app, state) = setup().await;
        let (service, token) = issued(&state).await;
        let basic = base64::engine::general_purpose::STANDARD.encode("conf:sec");
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/r/protocol/openid-connect/revoke")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("authorization", format!("Basic {}", basic))
                    .body(Body::from(format!("token={token}")))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!service.introspect("r", &token).await.active);
    }

    // upstream: keycloak/keycloak TokenRevocationTest.java:wrongClientSecretRejected
    #[tokio::test]
    async fn wrong_client_secret_rejected() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/r/protocol/openid-connect/revoke")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from("token=t&client_id=conf&client_secret=wrong"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak TokenRevocationTest.java:missingClientRejected
    #[tokio::test]
    async fn missing_client_rejected() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/r/protocol/openid-connect/revoke")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from("token=t"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}
