// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The HS256 access and refresh tokens of `keycloak::token_endpoint`.
//!
//! `decode_access_token` answers with the claims or with `None`;
//! `introspect` and the userinfo route add the comparison with the realm
//! of the request. `refresh_grant` answers `invalid_refresh_token` for a
//! token it does not accept and `session_not_found` for one it accepts but
//! whose session it does not hold, which is the case for every refresh
//! token of the fixtures.
//!
//! They are signed with the key of the process, as the session tokens are
//! (`fixtures::realm_access()` and the other `realm_*` functions put some
//! together), and neither is taken for the other.

use axum::http::StatusCode;
use cave_auth::keycloak::client::{ClientStore, CreateClientRequest};
use cave_auth::keycloak::realm::{RealmRequest, RealmStore};
use cave_auth::keycloak::token_endpoint::{self, KeycloakTokenService};
use cave_auth::keycloak::user::{CreateUserRequest, KeycloakUser, UserStore};
use cave_auth::passwords::Passwords;
use serde_json::json;

use crate::{FAR_FUTURE, HS256_HEADER, bearer, fixtures, send};

const REALM: &str = "myrealm";
const REALM_ISSUER: &str = "http://localhost:8080/realms/myrealm";
const USERINFO: &str = "/realms/myrealm/protocol/openid-connect/userinfo";

/// A service with the realm `myrealm`, one user and one confidential
/// client.
async fn service() -> KeycloakTokenService {
    crate::environment();
    let realms = RealmStore::new();
    realms
        .create(RealmRequest {
            id: REALM.to_string(),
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
        .expect("realm");
    let passwords = Passwords::in_memory();
    let users = UserStore::with_passwords(passwords.clone());
    let request: CreateUserRequest = serde_json::from_value(json!({
        "username": "fixture-user",
        "email": "fixture-user@example.com",
        "password": "fixture-password",
    }))
    .expect("a request");
    let made = users.create("elsewhere", request).await.expect("user");
    // The one the stored tokens are about.
    let user = KeycloakUser {
        id: "0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11"
            .parse()
            .expect("an ID"),
        realm_id: REALM.to_string(),
        ..made
    };
    let set = passwords.set(REALM, user.id, "fixture-password").await;
    set.expect("a password");
    users.put(user).await.expect("user");
    let clients = ClientStore::new();
    clients
        .create(
            REALM,
            CreateClientRequest {
                client_id: "fixture-client".to_string(),
                name: None,
                description: None,
                enabled: Some(true),
                public_client: Some(false),
                secret: Some("fixture-client-secret".to_string()),
                redirect_uris: None,
                web_origins: None,
                protocol: None,
            },
        )
        .await
        .expect("client");
    KeycloakTokenService::new(realms, users, clients)
}

#[test]
fn stored_access_token_is_read_with_its_claims() {
    let claims = KeycloakTokenService::decode_access_token(fixtures::realm_access())
        .expect("the stored access token is read");
    assert_eq!(claims.sub, "0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11");
    assert_eq!(claims.iss, REALM_ISSUER);
    assert_eq!(claims.aud, "account");
    assert_eq!(claims.exp, FAR_FUTURE);
    assert_eq!(claims.iat, 1_767_225_600);
    assert_eq!(claims.email.as_deref(), Some("fixture-user@example.com"));
    assert_eq!(claims.preferred_username, "fixture-user");
    assert_eq!(claims.typ, "Bearer");
    assert_eq!(claims.client_id.as_deref(), Some("fixture-client"));
    assert_eq!(claims.scope, "openid profile email");
    assert_eq!(claims.session_state, "3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b");
}

#[tokio::test]
async fn stored_access_token_is_active_in_its_realm() {
    let service = service().await;
    let answer = service.introspect(REALM, fixtures::realm_access()).await;
    assert!(answer.active);
    assert_eq!(
        answer.sub.as_deref(),
        Some("0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11")
    );
    assert_eq!(answer.exp, Some(FAR_FUTURE));
    assert_eq!(answer.username.as_deref(), Some("fixture-user"));
    assert_eq!(answer.client_id.as_deref(), Some("fixture-client"));
    assert_eq!(answer.scope.as_deref(), Some("openid profile email"));

    let (status, body) = send(
        token_endpoint::router(service),
        bearer(USERINFO, fixtures::realm_access()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "sub": "0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11",
            "preferred_username": "fixture-user",
            "email": "fixture-user@example.com",
            "scope": "openid profile email",
        })
    );
}

#[tokio::test]
async fn access_tokens_that_are_not_read() {
    let refused = [
        fixtures::REALM_ACCESS_OTHER_SECRET,
        fixtures::realm_access_claims_changed(),
        fixtures::realm_access_hs384(),
        fixtures::REALM_ACCESS_ALG_NONE,
        fixtures::realm_access_expired(),
        fixtures::realm_access_other_audience(),
        // A refresh token has no `aud` and is not an access token.
        fixtures::realm_refresh(),
        // Neither is a session token, which has the same key.
        fixtures::SESSION,
        "not-a-token",
    ];
    let service = service().await;
    for token in refused {
        assert!(
            KeycloakTokenService::decode_access_token(token).is_none(),
            "{token}"
        );
        let answer = service.introspect(REALM, token).await;
        assert_eq!(
            serde_json::to_value(&answer).expect("serialisable"),
            json!({ "active": false }),
            "{token}"
        );
        let (status, body) = send(
            token_endpoint::router(service.clone()),
            bearer(USERINFO, token),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token}");
        assert_eq!(body, json!({ "error": "invalid token" }), "{token}");
    }
}

/// The issuer is compared by the callers of `decode_access_token`, with the
/// realm of the request.
#[tokio::test]
async fn access_token_of_another_issuer_is_read_but_not_active() {
    let claims = KeycloakTokenService::decode_access_token(fixtures::realm_access_other_issuer())
        .expect("signature, audience and exp are those of an access token");
    assert_eq!(claims.iss, "https://other-issuer.example.net");

    let service = service().await;
    let answer = service
        .introspect(REALM, fixtures::realm_access_other_issuer())
        .await;
    assert!(!answer.active);
    let answer = service
        .introspect("otherrealm", fixtures::realm_access())
        .await;
    assert!(!answer.active);
}

#[tokio::test]
async fn stored_refresh_token_is_accepted_up_to_the_session_lookup() {
    let service = service().await;
    assert_eq!(
        service
            .refresh_grant(REALM, "fixture-client", fixtures::realm_refresh())
            .await
            .expect_err("the session of the stored token is not in this service"),
        "session_not_found"
    );
}

#[tokio::test]
async fn refresh_tokens_that_are_not_accepted() {
    let refused = [
        fixtures::REALM_REFRESH_OTHER_SECRET,
        fixtures::realm_refresh_expired(),
        // An access token carries an audience and is not a refresh token.
        fixtures::realm_access(),
        fixtures::SESSION,
        "not-a-token",
    ];
    let service = service().await;
    for token in refused {
        assert_eq!(
            service
                .refresh_grant(REALM, "fixture-client", token)
                .await
                .expect_err("not a refresh token of this service"),
            "invalid_refresh_token",
            "{token}"
        );
    }
}

#[tokio::test]
async fn issued_tokens_are_read_back_and_refreshed() {
    let service = service().await;
    let issued = service
        .password_grant(REALM, "fixture-user", "fixture-password", "fixture-client")
        .await
        .expect("password grant");
    assert_eq!(issued.access_token.split('.').next(), Some(HS256_HEADER));
    let refresh = issued.refresh_token.expect("a refresh token is issued");
    assert_eq!(refresh.split('.').next(), Some(HS256_HEADER));

    let claims = KeycloakTokenService::decode_access_token(&issued.access_token)
        .expect("the issued access token is read back");
    assert_eq!(claims.iss, REALM_ISSUER);
    assert_eq!(claims.aud, "account");
    assert_eq!(claims.preferred_username, "fixture-user");
    assert_eq!(claims.client_id.as_deref(), Some("fixture-client"));
    assert_eq!(claims.exp - claims.iat, 300);
    assert_eq!(
        issued.session_state.as_deref(),
        Some(claims.session_state.as_str())
    );
    assert!(service.introspect(REALM, &issued.access_token).await.active);

    let renewed = service
        .refresh_grant(REALM, "fixture-client", &refresh)
        .await
        .expect("the issued refresh token is accepted");
    let renewed_claims = KeycloakTokenService::decode_access_token(&renewed.access_token)
        .expect("the renewed access token is read back");
    assert_eq!(renewed_claims.sub, claims.sub);
    assert_ne!(renewed_claims.session_state, claims.session_state);

    // The session moved on with the renewal.
    assert_eq!(
        service
            .refresh_grant(REALM, "fixture-client", &refresh)
            .await
            .expect_err("the first refresh token was used"),
        "session_not_found"
    );
}

/// A header parameter that is not known is passed over, whatever its type is
/// (RFC 7515 section 4), for access and for refresh tokens.
#[tokio::test]
async fn unknown_header_parameters_are_passed_over() {
    assert!(
        KeycloakTokenService::decode_access_token(fixtures::realm_access_header_extra_number())
            .is_some()
    );

    // It is read, and its session is none of this service.
    let service = service().await;
    assert_eq!(
        service
            .refresh_grant(
                REALM,
                "fixture-client",
                fixtures::realm_refresh_header_extra_number()
            )
            .await
            .expect_err("a session that is not there"),
        "session_not_found"
    );
}
