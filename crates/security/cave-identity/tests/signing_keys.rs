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
use serde_json::{Value, json};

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
    assert!(is_accepted(&token(&one), &one.trust_bundle()));
    assert!(!is_accepted(&token(&two), &one.trust_bundle()));
    // Nor under the name of a key that is known.
    let mut renamed = one.trust_bundle();
    renamed.jwt_authorities[0].key_id = decode_header(token(&two)).unwrap().kid.unwrap();
    assert!(!is_accepted(&token(&two), &renamed));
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

/// RFC 7638: the name of a key is made of the key, so no two have the same.
#[test]
fn a_key_has_its_thumbprint_for_a_name() {
    let (one, two) = (server(), server());
    let name = |ca: &ServerCa| ca.trust_bundle().jwt_authorities[0].key_id.clone();
    assert_ne!(name(&one), name(&two));
    let set: JwkSet = serde_json::from_str(&oidc::jwks_json(&one.trust_bundle()).unwrap()).unwrap();
    let thumbprint = set.keys[0]
        .thumbprint(jsonwebtoken::jwk::ThumbprintHash::SHA256)
        .unwrap();
    assert_eq!(name(&one), thumbprint);
}

/// RFC 7517 and RFC 7518: the coordinates are in base64url without padding, so
/// that any library reads the keys of a bundle.
#[test]
fn the_keys_of_a_bundle_are_jwks() {
    for _ in 0..8 {
        let ca = server();
        let sent: Value = serde_json::to_value(bundle::marshal(&ca.trust_bundle())).unwrap();
        let keys = sent["keys"].as_array().unwrap();
        let jwk = keys.iter().find(|key| key["use"] == "jwt-svid").unwrap();
        let jwk = json!({"kty": jwk["kty"], "crv": jwk["crv"], "x": jwk["x"], "y": jwk["y"]});
        let key = DecodingKey::from_jwk(&serde_json::from_value(jwk).unwrap()).unwrap();
        let mut validation = Validation::new(Algorithm::ES256);
        validation.set_audience(&["api.example.com"]);
        decode::<Value>(token(&ca), &key, &validation).unwrap();
    }
}

/// Another server may have keys that this crate has no use for.
#[test]
fn keys_of_other_types_are_left_out_of_a_bundle() {
    let ca = server();
    let mut sent = serde_json::to_value(bundle::marshal(&ca.trust_bundle())).unwrap();
    let keys = sent["keys"].as_array_mut().unwrap();
    for other in [
        json!({"kty": "RSA", "use": "jwt-svid", "kid": "r", "n": "AQAB", "e": "AQAB"}),
        json!({"kty": "EC", "use": "jwt-svid", "kid": "p", "crv": "P-384", "x": "AA", "y": "AA"}),
        json!({"kty": "OKP", "use": "jwt-svid", "crv": "Ed25519", "x": "AA"}),
    ] {
        keys.insert(0, other);
    }
    // A certificate does not need a name (SPIFFE Trust Domain and Bundle, 4.2).
    for key in keys.iter_mut().filter(|key| key["use"] == "x509-svid") {
        key.as_object_mut().unwrap().remove("kid");
    }
    let domain = TrustDomain::new("example.org");
    let received = bundle::from_json(&domain, &sent.to_string()).unwrap();
    assert_eq!(received.jwt_authorities.len(), 1);
    assert_eq!(received.x509_authorities.len(), 1);
    assert!(is_accepted(&token(&ca), &received));
}

#[test]
fn no_private_key_is_shown() {
    let ca = server();
    let key = ca.current_jwt_key().unwrap();
    let svid = x509_svid::issue(&ca, &entry()).unwrap();
    let private = key.key.private_key_der.clone().unwrap();
    for (shown, private) in [
        (format!("{key:?}"), &private),
        (format!("{svid:?}"), &svid.private_key_der),
    ] {
        let start = format!("{:?}", &private[..16]);
        assert!(!shown.contains(start.trim_matches(['[', ']'])), "{shown}");
    }
}

/// What is offered is what is issued.
#[test]
fn the_discovery_document_offers_es256() {
    let offered = oidc::OidcDiscovery::new("https://id.example.org");
    assert_eq!(offered.id_token_signing_alg_values_supported, ["ES256"]);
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
