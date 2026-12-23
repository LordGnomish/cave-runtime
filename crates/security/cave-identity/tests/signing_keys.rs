// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The keys a server signs with are its own: what another server with the same
//! names has signed is not accepted, and the public half that is published is
//! enough to check a token and not enough to make one.

use cave_identity::models::{Bundle, RegistrationEntry, SpiffeId, TrustDomain};
use cave_identity::server_ca::{RotationParams, ServerCa};
use cave_identity::{bundle, jwt_svid, oidc, x509_svid};
use chrono::Utc;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde_json::Value;

fn server() -> ServerCa {
    let ca = ServerCa::new(TrustDomain::new("example.org"), RotationParams::default());
    ca.bootstrap(Utc::now()).unwrap();
    ca
}

fn entry() -> RegistrationEntry {
    RegistrationEntry {
        id: "e1".into(),
        spiffe_id: SpiffeId::new("spiffe://example.org/svc"),
        parent_id: SpiffeId::new("spiffe://example.org/spire/agent/k8s_psat/n"),
        ..Default::default()
    }
}

fn token(ca: &ServerCa) -> String {
    let audience = vec!["api.example.com".to_owned()];
    jwt_svid::issue(ca, &entry(), audience).unwrap().token
}

fn is_accepted(token: &str, bundle: &Bundle) -> bool {
    jwt_svid::verify(token, "api.example.com", bundle).is_ok()
}

#[test]
fn a_server_accepts_its_own_tokens_and_not_those_of_another() {
    let (one, two) = (server(), server());
    let kid = |ca: &ServerCa| decode_header(token(ca)).unwrap().kid.unwrap();
    assert_eq!(kid(&one), kid(&two), "the names alone make no difference");
    assert!(is_accepted(&token(&one), &one.trust_bundle()));
    assert!(!is_accepted(&token(&two), &one.trust_bundle()));
}

#[test]
fn a_token_stays_good_when_the_next_key_comes() {
    let ca = server();
    let before = token(&ca);
    ca.rotate_jwt_key(Utc::now()).unwrap();
    let after = token(&ca);
    assert!(is_accepted(&before, &ca.trust_bundle()));
    assert!(is_accepted(&after, &ca.trust_bundle()));
    let key = |i: usize| ca.trust_bundle().jwt_authorities[i].public_key_der.clone();
    assert_ne!(key(0), key(1));
}

/// Tokens are ES256 as RFC 7518 has it: a library that knows nothing of this
/// crate checks them with the published key set.
#[test]
fn the_published_key_checks_a_token() {
    let ca = server();
    let set: JwkSet = serde_json::from_str(&oidc::jwks_json(&ca.trust_bundle()).unwrap()).unwrap();
    let token = token(&ca);
    let kid = decode_header(&token).unwrap().kid.unwrap();
    let key = DecodingKey::from_jwk(set.find(&kid).unwrap()).unwrap();
    let mut validation = Validation::new(Algorithm::ES256);
    validation.set_audience(&["api.example.com"]);
    let claims = decode::<Value>(&token, &key, &validation).unwrap().claims;
    assert_eq!(claims["sub"], "spiffe://example.org/svc");
}

#[test]
fn a_bundle_that_was_sent_as_json_checks_a_token() {
    let ca = server();
    let sent = bundle::to_json(&ca.trust_bundle()).unwrap();
    let received = bundle::from_json(&TrustDomain::new("example.org"), &sent).unwrap();
    assert!(is_accepted(&token(&ca), &received));
    assert!(!is_accepted(&token(&server()), &received));
}

#[test]
fn a_changed_token_is_refused() {
    let ca = server();
    let token = token(&ca);
    let parts: Vec<&str> = token.split('.').collect();
    let mut other = entry();
    other.spiffe_id = SpiffeId::new("spiffe://example.org/another");
    let another = jwt_svid::issue(&ca, &other, vec!["api.example.com".into()]).unwrap();
    let claims = another.token.split('.').nth(1).unwrap().to_owned();
    let changed = format!("{}.{claims}.{}", parts[0], parts[2]);
    assert!(!is_accepted(&changed, &ca.trust_bundle()));
}

#[test]
fn every_leaf_has_a_key_pair_of_its_own() {
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let ca = server();
    let public_key = || {
        let private = x509_svid::issue(&ca, &entry()).unwrap().private_key_der;
        let random = ring::rand::SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &private, &random);
        pair.expect("PKCS#8, P-256").public_key().as_ref().to_vec()
    };
    assert_ne!(public_key(), public_key());
}
