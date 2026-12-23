// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Logins with something that another party vouches for: a token of an
//! identity provider or of a Kubernetes cluster, an LDAP password, a client
//! certificate. A login succeeds only if that has been checked, and where the
//! server has nothing to check it with it says so.

use axum::Json;
use axum::extract::{Path, State};
use cave_vault::VaultState;
use cave_vault::auth::{cert, kubernetes, ldap, oidc};
use cave_vault::error::VaultError;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rcgen::KeyPair;
use serde_json::{Value, json};
use std::sync::Arc;

const NOW_AND_LATER: i64 = 4_102_444_800;
const LONG_AGO: i64 = 1_000_000_000;

fn signed_by(pair: &KeyPair, claims: &Value) -> String {
    let key = EncodingKey::from_ec_pem(pair.serialize_pem().as_bytes()).unwrap();
    encode(&Header::new(Algorithm::ES256), claims, &key).unwrap()
}

fn status(result: Result<cave_vault::response::VaultResponse, VaultError>) -> u16 {
    match result {
        Ok(_) => 200,
        Err(reason) => reason.status().as_u16(),
    }
}

// ── jwt and oidc ─────────────────────────────────────────────────────────────

async fn with_provider(keys: &[&KeyPair], issuer: &str, role: oidc::OidcRole) -> Arc<VaultState> {
    let state = VaultState::new();
    let mut store = state.oidc_store.write().await;
    store.config.jwt_validation_pubkeys = keys.iter().map(|key| key.public_key_pem()).collect();
    store.config.bound_issuer = issuer.into();
    store.roles.insert("dev".into(), role);
    drop(store);
    state
}

async fn jwt_login(state: &Arc<VaultState>, jwt: &str) -> u16 {
    let request = json!({"role": "dev", "jwt": jwt});
    let request = Json(serde_json::from_value(request).unwrap());
    status(oidc::jwt_login(State(state.clone()), request).await)
}

fn claims() -> Value {
    json!({"iss": "https://id.example.com", "sub": "alice", "exp": NOW_AND_LATER})
}

#[tokio::test]
async fn a_jwt_login_needs_a_signature_by_a_configured_key() {
    let (ours, second, theirs) = (
        KeyPair::generate().unwrap(),
        KeyPair::generate().unwrap(),
        KeyPair::generate().unwrap(),
    );
    let state = with_provider(&[&ours, &second], "", oidc::OidcRole::default()).await;
    assert_eq!(jwt_login(&state, &signed_by(&ours, &claims())).await, 200);
    assert_eq!(jwt_login(&state, &signed_by(&second, &claims())).await, 200);

    assert_eq!(jwt_login(&state, &signed_by(&theirs, &claims())).await, 403);
    let good = signed_by(&ours, &claims());
    let (signed, _) = good.rsplit_once('.').unwrap();
    for bad in [signed.to_owned(), format!("{signed}."), "a.b.c".into()] {
        assert_eq!(jwt_login(&state, &bad).await, 403, "{bad}");
    }
    // The text of the public key is not a secret.
    let secret = EncodingKey::from_secret(ours.public_key_pem().as_bytes());
    let hmac = encode(&Header::default(), &claims(), &secret).unwrap();
    assert_eq!(jwt_login(&state, &hmac).await, 403);
}

#[tokio::test]
async fn without_a_configured_key_there_is_no_jwt_login() {
    let ours = KeyPair::generate().unwrap();
    let state = with_provider(&[], "", oidc::OidcRole::default()).await;
    let token = signed_by(&ours, &claims());
    let request = json!({"role": "dev", "jwt": token});
    let request = Json(serde_json::from_value(request).unwrap());
    let Err(reason) = oidc::jwt_login(State(state), request).await else {
        panic!("a token that nobody has checked is taken");
    };
    assert_eq!(reason.status().as_u16(), 400);
    let reason = reason.to_string();
    assert!(reason.contains("jwt_validation_pubkeys"), "{reason}");
}

#[tokio::test]
async fn a_jwt_login_needs_the_claims_that_are_configured() {
    let ours = KeyPair::generate().unwrap();
    let role = oidc::OidcRole {
        bound_audiences: vec!["vault".into()],
        bound_claims: [("team".to_owned(), "ops".to_owned())].into(),
        ..oidc::OidcRole::default()
    };
    let state = with_provider(&[&ours], "https://id.example.com", role).await;
    let mut good = claims();
    good["aud"] = json!(["vault"]);
    good["team"] = json!("ops");
    assert_eq!(jwt_login(&state, &signed_by(&ours, &good)).await, 200);
    for (name, value) in [
        ("iss", json!("https://id.example.net")),
        ("aud", json!("another")),
        ("team", json!("dev")),
        ("exp", json!(LONG_AGO)),
        ("nbf", json!(NOW_AND_LATER)),
    ] {
        let mut bad = good.clone();
        bad[name] = value;
        assert_ne!(
            jwt_login(&state, &signed_by(&ours, &bad)).await,
            200,
            "{name}"
        );
        if name != "nbf" {
            bad.as_object_mut().unwrap().remove(name);
            let status = jwt_login(&state, &signed_by(&ours, &bad)).await;
            assert_ne!(status, 200, "without {name}");
        }
    }
    // A role that is bound to no audience takes no token that has one.
    let state = with_provider(&[&ours], "", oidc::OidcRole::default()).await;
    assert_ne!(jwt_login(&state, &signed_by(&ours, &good)).await, 200);
}

// ── kubernetes ───────────────────────────────────────────────────────────────

async fn kubernetes_login(state: &Arc<VaultState>, jwt: &str) -> u16 {
    let request = json!({"role": "dev", "jwt": jwt});
    let request = Json(serde_json::from_value(request).unwrap());
    status(kubernetes::login(State(state.clone()), request).await)
}

#[tokio::test]
async fn a_kubernetes_login_needs_a_signature_by_a_configured_key() {
    let (ours, theirs) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
    let state = VaultState::new();
    let role = json!({
        "name": "dev",
        "bound_service_account_names": ["build"],
        "bound_service_account_namespaces": ["*"],
        "token_ttl": 60,
        "token_max_ttl": 0,
        "token_policies": ["default"],
    });
    let role = serde_json::from_value(role).unwrap();
    let mut store = state.kubernetes_store.write().await;
    store.roles.insert("dev".into(), role);
    drop(store);
    let account = |name: &str, exp: i64| json!({"sub": format!("system:serviceaccount:ci:{name}"), "exp": exp});
    let good = signed_by(&ours, &account("build", NOW_AND_LATER));

    // Nothing to check it with.
    assert_eq!(kubernetes_login(&state, &good).await, 400);

    state.kubernetes_store.write().await.config.pem_keys = vec![ours.public_key_pem()];
    assert_eq!(kubernetes_login(&state, &good).await, 200);
    let foreign = signed_by(&theirs, &account("build", NOW_AND_LATER));
    assert_eq!(kubernetes_login(&state, &foreign).await, 403);
    let old = signed_by(&ours, &account("build", LONG_AGO));
    assert_eq!(kubernetes_login(&state, &old).await, 403);
    let other = signed_by(&ours, &account("deploy", NOW_AND_LATER));
    assert_ne!(kubernetes_login(&state, &other).await, 200);
}

// ── ldap and cert ────────────────────────────────────────────────────────────

/// The server has no connection to a directory.
#[tokio::test]
async fn an_ldap_login_is_refused() {
    let state = VaultState::new();
    let request = Json(serde_json::from_value(json!({"password": "any"})).unwrap());
    let Err(reason) = ldap::login(State(state), Path("alice".into()), request).await else {
        panic!("a password that nobody has checked is taken");
    };
    assert_eq!(reason.status().as_u16(), 400);
    assert!(reason.to_string().contains("LDAP"), "{reason}");
}

/// The server does not see the certificate of the client.
#[tokio::test]
async fn a_cert_login_is_refused() {
    let state = VaultState::new();
    let role = json!({
        "name": "web", "certificate": "", "allowed_names": [], "allowed_dns_sans": [],
        "allowed_email_sans": [], "allowed_uri_sans": [], "required_extensions": [],
        "token_ttl": 60, "token_max_ttl": 0, "token_policies": ["default"],
        "display_name": "web",
    });
    let role = serde_json::from_value(role).unwrap();
    state
        .cert_store
        .write()
        .await
        .roles
        .insert("web".into(), role);
    for request in [json!({"name": "web"}), json!({})] {
        let request = Json(serde_json::from_value(request).unwrap());
        let Err(reason) = cert::login(State(state.clone()), request).await else {
            panic!("a login without a certificate succeeds");
        };
        assert_eq!(reason.status().as_u16(), 400);
        assert!(reason.to_string().contains("certificate"), "{reason}");
    }
}
