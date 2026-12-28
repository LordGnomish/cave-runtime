// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Logins with something that another party vouches for: a token of an
//! identity provider or of a Kubernetes cluster, an LDAP password, a client
//! certificate. A login succeeds only if that has been checked, and where the
//! server has nothing to check it with it says so.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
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
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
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
    let secret = EncodingKey::from_secret(ours.public_key_pem().as_bytes()).unwrap();
    let hmac = encode(&Header::default(), &claims(), &secret).unwrap();
    assert_eq!(jwt_login(&state, &hmac).await, 403);
}

#[tokio::test]
async fn without_a_configured_key_there_is_no_jwt_login() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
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
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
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
    let (ours, theirs) = (
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap(),
    );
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

// ── what a role and a configuration say ──────────────────────────────────────

fn anyone() -> HeaderMap {
    [(
        HeaderName::from_static("x-vault-token"),
        HeaderValue::from_static("t"),
    )]
    .into_iter()
    .collect()
}

/// Writes the role `dev` as a client does, and returns the status.
async fn write_jwt_role(state: &Arc<VaultState>, role: Value) -> u16 {
    let Ok(role) = serde_json::from_value(role) else {
        return 422;
    };
    let (state, name) = (State(state.clone()), Path("dev".into()));
    status(oidc::create_role(state, anyone(), name, Json(role)).await)
}

async fn write_kubernetes_role(state: &Arc<VaultState>, role: Value) -> u16 {
    let Ok(role) = serde_json::from_value(role) else {
        return 422;
    };
    let (state, name) = (State(state.clone()), Path("dev".into()));
    status(kubernetes::create_role(state, anyone(), name, Json(role)).await)
}

async fn with_key(ours: &KeyPair) -> Arc<VaultState> {
    let state = VaultState::new();
    let keys = vec![ours.public_key_pem()];
    let mut store = state.oidc_store.write().await;
    store.config.jwt_validation_pubkeys = keys.clone();
    drop(store);
    state.kubernetes_store.write().await.config.pem_keys = keys;
    state
}

#[tokio::test]
async fn a_jwt_role_keeps_the_claims_it_is_written_with() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let state = with_key(&ours).await;
    let role = json!({"role_type": "jwt", "user_claim": "sub", "bound_claims": {"team": "ops"}});
    assert_eq!(write_jwt_role(&state, role).await, 200);
    let mut token = claims();
    assert_eq!(jwt_login(&state, &signed_by(&ours, &token)).await, 403);
    token["team"] = json!("ops");
    assert_eq!(jwt_login(&state, &signed_by(&ours, &token)).await, 200);
}

#[tokio::test]
async fn a_jwt_role_is_bound_to_something() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let state = with_key(&ours).await;
    for role in [
        json!({}),
        json!({"role_type": "jwt", "token_policies": ["ops"]}),
        json!({"bound_audiences": [], "bound_subject": "", "bound_claims": {}}),
        json!({"role_type": "another", "bound_subject": "alice"}),
    ] {
        assert_eq!(write_jwt_role(&state, role.clone()).await, 400, "{role}");
        assert!(state.oidc_store.read().await.roles.is_empty(), "{role}");
    }
    let bound = json!({"bound_subject": "alice"});
    assert_eq!(write_jwt_role(&state, bound).await, 200);
    // Nor does a change take the last one away.
    let unbound = json!({"bound_subject": ""});
    assert_eq!(write_jwt_role(&state, unbound).await, 400);
    let store = state.oidc_store.read().await;
    assert_eq!(store.roles["dev"].bound_subject, "alice");
}

#[tokio::test]
async fn what_a_role_does_not_know_is_refused() {
    let state = VaultState::new();
    let role = json!({"bound_subject": "alice", "bound_cidrs": ["192.0.2.0/24"]});
    assert_eq!(write_jwt_role(&state, role).await, 422);
    let role = json!({
        "bound_service_account_names": ["build"],
        "bound_service_account_namespaces": ["ci"],
        "bound_cidrs": ["192.0.2.0/24"],
    });
    assert_eq!(write_kubernetes_role(&state, role).await, 422);
}

#[tokio::test]
async fn a_login_needs_the_subject_and_the_user_claim_of_the_role() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let state = with_key(&ours).await;
    let role = json!({"bound_subject": "alice", "user_claim": "email"});
    assert_eq!(write_jwt_role(&state, role).await, 200);
    let mut token = claims();
    assert_eq!(jwt_login(&state, &signed_by(&ours, &token)).await, 403);
    for no_user in [json!(""), json!(7), json!(null)] {
        token["email"] = no_user;
        assert_eq!(jwt_login(&state, &signed_by(&ours, &token)).await, 403);
    }
    token["email"] = json!("alice@example.com");
    assert_eq!(jwt_login(&state, &signed_by(&ours, &token)).await, 200);
    token["sub"] = json!("bob");
    assert_eq!(jwt_login(&state, &signed_by(&ours, &token)).await, 403);
}

/// Such a role is for a login in the browser, which starts at the provider.
#[tokio::test]
async fn a_role_for_the_browser_takes_no_bare_token() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let state = with_key(&ours).await;
    let role = json!({"role_type": "oidc", "bound_subject": "alice"});
    assert_eq!(write_jwt_role(&state, role).await, 200);
    assert_eq!(jwt_login(&state, &signed_by(&ours, &claims())).await, 400);
}

#[tokio::test]
async fn only_the_configured_algorithms_are_taken() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let state = with_key(&ours).await;
    let role = json!({"bound_subject": "alice"});
    assert_eq!(write_jwt_role(&state, role).await, 200);
    for (algorithms, expected) in [(["ES256"], 200), (["RS256"], 403)] {
        let algorithms = algorithms.map(str::to_owned).to_vec();
        state.oidc_store.write().await.config.jwt_supported_algs = algorithms;
        let answer = jwt_login(&state, &signed_by(&ours, &claims())).await;
        assert_eq!(answer, expected);
    }
}

#[tokio::test]
async fn a_kubernetes_role_has_a_namespace_and_may_have_an_audience() {
    let ours = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let state = with_key(&ours).await;
    let role = json!({
        "bound_service_account_names": ["build"],
        "bound_service_account_namespaces": ["ci"],
        "audience": "vault",
    });
    assert_eq!(write_kubernetes_role(&state, role).await, 200);
    let token = |namespace: &str, audience: Value| {
        let subject = format!("system:serviceaccount:{namespace}:build");
        let claims = json!({"sub": subject, "aud": audience, "exp": NOW_AND_LATER});
        signed_by(&ours, &claims)
    };
    for (namespace, audience, expected) in [
        ("ci", json!(["vault"]), 200),
        ("ci", json!("vault"), 200),
        ("ci", json!(["another"]), 403),
        ("ci", json!(null), 403),
        ("web", json!(["vault"]), 403),
    ] {
        let answer = kubernetes_login(&state, &token(namespace, audience)).await;
        assert_eq!(answer, expected, "{namespace}");
    }
}

/// The setting that a refused login names can be set alone, and what is no key
/// is refused when it is set.
#[tokio::test]
async fn keys_are_configured_alone_and_are_keys() {
    let state = VaultState::new();
    let good = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .unwrap()
        .public_key_pem();
    for (keys, expected) in [
        (vec![good.clone()], 200),
        (vec![good.clone(), "not a key".into()], 400),
        (vec![String::new()], 400),
    ] {
        let body = serde_json::from_value(json!({"jwt_validation_pubkeys": keys})).unwrap();
        let answer = oidc::configure(State(state.clone()), anyone(), Json(body)).await;
        assert_eq!(status(answer), expected);
        let body = serde_json::from_value(json!({"pem_keys": keys})).unwrap();
        let answer = kubernetes::configure(State(state.clone()), anyone(), Json(body)).await;
        assert_eq!(status(answer), expected);
    }
    assert_eq!(state.kubernetes_store.read().await.config.pem_keys, [good]);
}

#[tokio::test]
async fn the_configuration_shows_no_secret() {
    let state = VaultState::new();
    let body = json!({"token_reviewer_jwt": "not-to-be-seen"});
    let body = Json(serde_json::from_value(body).unwrap());
    kubernetes::configure(State(state.clone()), anyone(), body)
        .await
        .unwrap();
    let shown = kubernetes::read_config(State(state), anyone()).await;
    let shown = serde_json::to_value(shown.unwrap()).unwrap();
    assert!(!shown.to_string().contains("not-to-be-seen"), "{shown}");
    assert_eq!(shown["data"]["token_reviewer_jwt_set"], true);
}
