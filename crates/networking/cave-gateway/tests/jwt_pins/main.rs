// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The JWT plugin of the gateway: `verify_jwt_hs256`, `verify_jwt_rs256`,
//! `verify_jwt_es256` and the access phase of `JwtPlugin`, with literal
//! tokens.
//!
//! The tokens in `jwt_pins/fixtures.rs` were signed once and are never
//! regenerated, so each test states what the plugin does with one fixed
//! input: which tokens the three functions verify, which they refuse, and
//! which the access phase lets through to the service, and why not the others. A change in any of these, for example
//! after an update of the `jsonwebtoken` dependency, shows up as a failing
//! test.

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use cave_gateway::models::{Consumer, JwtAlgorithm, JwtCredential};
use cave_gateway::plugins::jwt::{JwtPlugin, verify_jwt_es256, verify_jwt_hs256, verify_jwt_rs256};
use cave_gateway::plugins::{GatewayPlugin, PluginCtx, PluginResult};
use cave_gateway::store::{GatewayStore, SharedStore};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

mod fixtures;

use fixtures::{HS256_SECRET, P256_A_SPKI_PEM, P384_A_SPKI_PEM, RSA_A_SPKI_PEM};

// ── verify_jwt_hs256 ─────────────────────────────────────────────────────────

#[test]
fn hs256_stored_token_verifies() {
    assert!(verify_jwt_hs256(fixtures::HS256, HS256_SECRET, true));
    assert!(verify_jwt_hs256(fixtures::HS256, HS256_SECRET, false));
}

#[test]
fn hs256_refuses_what_the_secret_did_not_sign() {
    let refused = [
        fixtures::HS256_OTHER_SECRET,
        fixtures::HS256_CLAIMS_CHANGED,
        fixtures::HS256_SIGNATURE_NOT_BASE64,
        fixtures::HS256_TWO_PARTS,
        fixtures::HS256_HEADER_NOT_JSON,
        fixtures::HS256_CLAIMS_NOT_JSON,
        "",
        "not-a-token",
    ];
    for token in refused {
        assert!(!verify_jwt_hs256(token, HS256_SECRET, true), "{token}");
        assert!(!verify_jwt_hs256(token, HS256_SECRET, false), "{token}");
    }
    assert!(!verify_jwt_hs256(
        fixtures::HS256,
        "another-fixture-secret",
        true
    ));
}

#[test]
fn hs256_refuses_tokens_of_other_algorithms() {
    let refused = [
        fixtures::HS384,
        fixtures::ALG_NONE,
        fixtures::RS256,
        fixtures::ES256,
        fixtures::EDDSA,
    ];
    for token in refused {
        assert!(!verify_jwt_hs256(token, HS256_SECRET, true), "{token}");
        assert!(!verify_jwt_hs256(token, HS256_SECRET, false), "{token}");
    }
}

#[test]
fn hs256_compares_exp_with_the_clock_only_on_request() {
    assert!(!verify_jwt_hs256(
        fixtures::HS256_EXPIRED,
        HS256_SECRET,
        true
    ));
    assert!(verify_jwt_hs256(
        fixtures::HS256_EXPIRED,
        HS256_SECRET,
        false
    ));
}

/// Whether or not `exp` is compared with the clock, the token has to carry
/// one, as a number.
#[test]
fn hs256_requires_a_numeric_exp() {
    for token in [fixtures::HS256_NO_EXP, fixtures::HS256_EXP_TEXT] {
        assert!(!verify_jwt_hs256(token, HS256_SECRET, true), "{token}");
        assert!(!verify_jwt_hs256(token, HS256_SECRET, false), "{token}");
    }
}

/// `exp`, `nbf`, `sub`, `iss` and `aud` are the registered claims the
/// functions read. A token in which one of them occurs twice, or in which
/// `exp`, `nbf` or `sub` holds a list or an object, is refused.
#[test]
fn hs256_refuses_registered_claims_it_cannot_read() {
    let refused = [
        fixtures::HS256_EXP_LIST,
        fixtures::HS256_NBF_OBJECT,
        fixtures::HS256_SUB_LIST,
        fixtures::HS256_EXP_TWICE,
        fixtures::HS256_ISS_TWICE,
    ];
    for token in refused {
        assert!(!verify_jwt_hs256(token, HS256_SECRET, true), "{token}");
        assert!(!verify_jwt_hs256(token, HS256_SECRET, false), "{token}");
    }
}

/// The functions take no audience, so a token that is addressed to one is
/// not for them.
#[test]
fn hs256_refuses_a_token_that_carries_an_audience() {
    let refused = [
        fixtures::HS256_AUD_TEXT,
        fixtures::HS256_AUD_LIST,
        fixtures::HS256_AUD_EMPTY_LIST,
    ];
    for token in refused {
        assert!(!verify_jwt_hs256(token, HS256_SECRET, true), "{token}");
    }
}

/// A header parameter outside RFC 7515 is accepted when its value is text.
/// With a value of any other JSON type the header is not read.
#[test]
fn hs256_unknown_header_parameters_have_to_be_text() {
    assert!(verify_jwt_hs256(
        fixtures::HS256_HEADER_EXTRA_TEXT,
        HS256_SECRET,
        true
    ));
    assert!(!verify_jwt_hs256(
        fixtures::HS256_HEADER_EXTRA_NUMBER,
        HS256_SECRET,
        true
    ));
}

// ── verify_jwt_rs256 ─────────────────────────────────────────────────────────

#[test]
fn rs256_stored_token_verifies_with_either_pem_form_of_the_key() {
    assert!(verify_jwt_rs256(fixtures::RS256, RSA_A_SPKI_PEM, true));
    assert!(verify_jwt_rs256(
        fixtures::RS256,
        fixtures::RSA_A_PKCS1_PEM,
        true
    ));
    assert!(verify_jwt_rs256(fixtures::RS256_KID, RSA_A_SPKI_PEM, true));
}

#[test]
fn rs256_refuses_what_the_key_did_not_sign() {
    assert!(!verify_jwt_rs256(
        fixtures::RS256,
        fixtures::RSA_B_SPKI_PEM,
        true
    ));
    assert!(!verify_jwt_rs256(
        fixtures::RS256_CLAIMS_CHANGED,
        RSA_A_SPKI_PEM,
        true
    ));
}

#[test]
fn rs256_refuses_tokens_of_other_algorithms() {
    let refused = [
        fixtures::RS384,
        fixtures::PS256,
        fixtures::HS256,
        fixtures::ES256,
        fixtures::ALG_NONE,
    ];
    for token in refused {
        assert!(!verify_jwt_rs256(token, RSA_A_SPKI_PEM, true), "{token}");
        assert!(!verify_jwt_rs256(token, RSA_A_SPKI_PEM, false), "{token}");
    }
}

#[test]
fn rs256_compares_exp_with_the_clock_only_on_request() {
    assert!(!verify_jwt_rs256(
        fixtures::RS256_EXPIRED,
        RSA_A_SPKI_PEM,
        true
    ));
    assert!(verify_jwt_rs256(
        fixtures::RS256_EXPIRED,
        RSA_A_SPKI_PEM,
        false
    ));
}

#[test]
fn rs256_refuses_a_token_that_carries_an_audience() {
    assert!(!verify_jwt_rs256(
        fixtures::RS256_AUD_TEXT,
        RSA_A_SPKI_PEM,
        true
    ));
}

#[test]
fn rs256_refuses_key_text_that_is_not_an_rsa_public_key() {
    assert!(!verify_jwt_rs256(fixtures::RS256, "not a pem", true));
    assert!(!verify_jwt_rs256(fixtures::RS256, P256_A_SPKI_PEM, true));
}

#[test]
fn rs256_refuses_a_token_of_a_1024_bit_key() {
    assert!(!verify_jwt_rs256(
        fixtures::RS256_SHORT_KEY,
        fixtures::RSA_SHORT_SPKI_PEM,
        true
    ));
}

// ── verify_jwt_es256 ─────────────────────────────────────────────────────────

#[test]
fn es256_stored_token_verifies() {
    assert!(verify_jwt_es256(fixtures::ES256, P256_A_SPKI_PEM, true));
    assert!(verify_jwt_es256(fixtures::ES256, P256_A_SPKI_PEM, false));
}

#[test]
fn es256_refuses_what_the_key_did_not_sign() {
    assert!(!verify_jwt_es256(
        fixtures::ES256,
        fixtures::P256_B_SPKI_PEM,
        true
    ));
    assert!(!verify_jwt_es256(
        fixtures::ES256,
        fixtures::P384_A_SPKI_PEM,
        true
    ));
    assert!(!verify_jwt_es256(
        fixtures::ES256_CLAIMS_CHANGED,
        P256_A_SPKI_PEM,
        true
    ));
}

#[test]
fn es256_refuses_tokens_of_other_algorithms() {
    for token in [fixtures::RS256, fixtures::HS256, fixtures::EDDSA] {
        assert!(!verify_jwt_es256(token, P256_A_SPKI_PEM, true), "{token}");
    }
    // An ES384 token, with the key that signed it and with a P-256 key.
    assert!(!verify_jwt_es256(
        fixtures::ES384,
        fixtures::P384_A_SPKI_PEM,
        true
    ));
    assert!(!verify_jwt_es256(fixtures::ES384, P256_A_SPKI_PEM, true));
}

#[test]
fn es256_compares_exp_with_the_clock_only_on_request() {
    assert!(!verify_jwt_es256(
        fixtures::ES256_EXPIRED,
        P256_A_SPKI_PEM,
        true
    ));
    assert!(verify_jwt_es256(
        fixtures::ES256_EXPIRED,
        P256_A_SPKI_PEM,
        false
    ));
}

#[test]
fn es256_refuses_key_text_that_is_not_an_ec_public_key() {
    assert!(!verify_jwt_es256(fixtures::ES256, "not a pem", true));
    assert!(!verify_jwt_es256(fixtures::ES256, RSA_A_SPKI_PEM, true));
}

// ── JwtPlugin: access phase ──────────────────────────────────────────────────

/// A store with one consumer, who has a credential for each of `keys`.
/// `material` is the secret or the public key, as `algorithm` needs it.
fn store_with(keys: &[&str], algorithm: JwtAlgorithm, material: &str) -> SharedStore {
    let store = GatewayStore::new();
    let consumer = Consumer::new(Some("someone".to_string()), None);
    for key in keys {
        let mut credential = JwtCredential {
            id: uuid::Uuid::new_v4(),
            consumer_id: consumer.id,
            algorithm: algorithm.clone(),
            key: key.to_string(),
            rsa_public_key: None,
            secret: None,
            tags: Vec::new(),
            created_at: chrono::Utc::now(),
        };
        if material.starts_with("-----BEGIN") {
            credential.rsa_public_key = Some(material.to_string());
        } else {
            credential.secret = Some(material.to_string());
        }
        store.jwt_key_idx.insert(key.to_string(), credential.id);
        store.jwt_creds.insert(credential.id, credential);
    }
    store.insert_consumer(consumer);
    store
}

/// The access phase with a credential for every value of a key claim that the
/// tokens below have, all with [`HS256_SECRET`].
async fn access_phase(token: &str, config: Value) -> String {
    let keys = ["fixture-key", "fixture-consumer", "second-tenant"];
    let store = store_with(&keys, JwtAlgorithm::HS256, HS256_SECRET);
    access_phase_with(store, token, config).await
}

/// Runs the access phase for a request that presents `token` as a bearer
/// token and renders the outcome as one line: `continue iss=… alg=…` with
/// what the plugin stored for the next phase, or `halt <status> <reason>`.
/// The reason is for the log: the answer has the same text for all of them.
async fn access_phase_with(store: SharedStore, token: &str, config: Value) -> String {
    let mut headers = HashMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    let mut ctx = PluginCtx::new(
        "GET".to_string(),
        "/".to_string(),
        headers,
        Bytes::new(),
        "192.0.2.1".to_string(),
    );
    let plugin = JwtPlugin::new(store);
    let decision = plugin.authenticate(&ctx, &config);
    match plugin.access(&mut ctx, &config).await {
        PluginResult::Continue => {
            decision.expect("what continues has a credential");
            assert_eq!(ctx.ctx["jwt_token"], json!(token));
            assert_eq!(ctx.consumer_username.as_deref(), Some("someone"));
            format!(
                "continue iss={} alg={}",
                ctx.ctx["jwt_iss"].as_str().expect("jwt_iss is text"),
                ctx.ctx["jwt_alg"].as_str().expect("jwt_alg is text"),
            )
        }
        PluginResult::Modified => "modified".to_string(),
        PluginResult::Halt(response) => {
            assert!(ctx.ctx.is_empty(), "nothing of a refused token is stored");
            assert_eq!(ctx.consumer_id, None);
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("the body is in memory");
            let body: Value = serde_json::from_slice(&body).expect("the body is JSON");
            assert_eq!(body, json!({"message": "Unauthorized"}));
            let reason = decision.err().expect("what halts has a reason");
            format!("halt {status} {reason}")
        }
    }
}

#[tokio::test]
async fn access_phase_stores_key_claim_and_algorithm_of_a_stored_token() {
    use JwtAlgorithm::{ES256, ES384, HS256, HS384, PS256, RS256, RS384};
    let cases = [
        (fixtures::HS256, HS256, HS256_SECRET, "HS256"),
        (fixtures::HS384, HS384, HS256_SECRET, "HS384"),
        (fixtures::RS256, RS256, RSA_A_SPKI_PEM, "RS256"),
        (fixtures::RS256_KID, RS256, RSA_A_SPKI_PEM, "RS256"),
        (fixtures::RS384, RS384, RSA_A_SPKI_PEM, "RS384"),
        (fixtures::PS256, PS256, RSA_A_SPKI_PEM, "PS256"),
        (fixtures::ES256, ES256, P256_A_SPKI_PEM, "ES256"),
        (fixtures::ES384, ES384, P384_A_SPKI_PEM, "ES384"),
    ];
    for (token, algorithm, material, name) in cases {
        let store = store_with(&["fixture-key"], algorithm, material);
        assert_eq!(
            access_phase_with(store, token, json!({})).await,
            format!("continue iss=fixture-key alg={name}")
        );
    }
}

/// The algorithm is the one of the credential. What the header of the token
/// says has to be the same and chooses nothing.
#[tokio::test]
async fn access_phase_halts_on_another_algorithm_than_the_credential_has() {
    for token in [
        fixtures::HS384,
        fixtures::RS256,
        fixtures::ES256,
        fixtures::EDDSA,
    ] {
        assert_eq!(
            access_phase(token, json!({})).await,
            "halt 401 another algorithm than the credential has"
        );
    }
    // The text of a public key is not a secret.
    let mut store = store_with(&["fixture-key"], JwtAlgorithm::RS256, RSA_A_SPKI_PEM);
    assert_eq!(
        access_phase_with(store, fixtures::HS256, json!({})).await,
        "halt 401 another algorithm than the credential has"
    );
    // Nor is a secret a public key.
    store = store_with(&["fixture-key"], JwtAlgorithm::RS256, HS256_SECRET);
    assert_eq!(
        access_phase_with(store, fixtures::RS256, json!({})).await,
        "halt 401 the credential has no key for its algorithm"
    );
}

#[tokio::test]
async fn access_phase_reads_the_claim_named_in_the_configuration() {
    assert_eq!(
        access_phase(fixtures::HS256, json!({"key_claim_name": "sub"})).await,
        "continue iss=fixture-consumer alg=HS256"
    );
    assert_eq!(
        access_phase(fixtures::HS256, json!({"key_claim_name": "tenant"})).await,
        "halt 401 Invalid JWT: missing key claim"
    );
}

#[tokio::test]
async fn access_phase_checks_signature_and_times_with_the_credential() {
    let cases = [
        (
            fixtures::HS256_OTHER_SECRET,
            json!({}),
            "halt 401 invalid signature",
        ),
        (
            fixtures::HS256_CLAIMS_CHANGED,
            json!({}),
            "halt 401 invalid signature",
        ),
        (
            fixtures::HS256_SIGNATURE_NOT_BASE64,
            json!({}),
            "halt 401 invalid signature",
        ),
        (
            fixtures::HS256_EXPIRED,
            json!({}),
            "halt 401 `exp` has passed",
        ),
        // A token without `exp` does not expire, unless the claim is asked for.
        (
            fixtures::HS256_NO_EXP,
            json!({}),
            "continue iss=fixture-key alg=HS256",
        ),
        (
            fixtures::HS256_NO_EXP,
            json!({"claims_to_verify": ["exp"]}),
            "halt 401 `exp` is missing",
        ),
    ];
    for (token, config, expected) in cases {
        assert_eq!(access_phase(token, config).await, expected);
    }
}

#[tokio::test]
async fn access_phase_halts_on_a_key_claim_nobody_has_a_credential_for() {
    let store = store_with(&["another-key"], JwtAlgorithm::HS256, HS256_SECRET);
    assert_eq!(
        access_phase_with(store, fixtures::HS256, json!({})).await,
        "halt 401 no credential for the key claim"
    );
    assert_eq!(
        access_phase_with(GatewayStore::new(), fixtures::HS256, json!({})).await,
        "halt 401 no credential for the key claim"
    );
}

/// The access phase answers 401 to the tokens whose registered claims the
/// three functions above cannot read
/// (`hs256_refuses_registered_claims_it_cannot_read`): a registered claim
/// that holds a list or an object, and one that occurs twice.
#[tokio::test]
async fn access_phase_halts_on_registered_claims_it_cannot_read() {
    let halted = [
        fixtures::HS256_EXP_LIST,
        fixtures::HS256_NBF_OBJECT,
        fixtures::HS256_SUB_LIST,
        fixtures::HS256_EXP_TWICE,
        fixtures::HS256_ISS_TWICE,
    ];
    for token in halted {
        assert_eq!(access_phase(token, json!({})).await, "halt 401 Invalid JWT");
    }
}

/// A token with an `aud` claim is answered with 401, whatever the claim
/// holds: the plugin has no audience of its own to compare it with.
#[tokio::test]
async fn access_phase_halts_on_a_token_that_carries_an_audience() {
    let halted = [
        fixtures::HS256_AUD_TEXT,
        fixtures::HS256_AUD_LIST,
        fixtures::HS256_AUD_EMPTY_LIST,
        fixtures::HS256_AUD_NUMBER,
        fixtures::RS256_AUD_TEXT,
    ];
    for token in halted {
        assert_eq!(access_phase(token, json!({})).await, "halt 401 Invalid JWT");
    }
}

#[tokio::test]
async fn access_phase_halts_on_a_header_it_cannot_read() {
    let halted = [
        "not-a-token",
        fixtures::HS256_TWO_PARTS,
        fixtures::HS256_HEADER_NOT_JSON,
        fixtures::ALG_NONE,
    ];
    for token in halted {
        assert_eq!(
            access_phase(token, json!({})).await,
            "halt 401 Bad token; invalid JWT"
        );
    }
    assert_eq!(access_phase("", json!({})).await, "halt 401 no token");
}

#[tokio::test]
async fn access_phase_halts_on_claims_it_cannot_read() {
    // Claims are a JSON object; text and lists of any length are not.
    let halted = [
        fixtures::HS256_CLAIMS_NOT_JSON,
        fixtures::HS256_CLAIMS_TEXT,
        fixtures::HS256_CLAIMS_LIST_OF_THREE,
        fixtures::HS256_CLAIMS_LIST_OF_FIVE,
    ];
    for token in halted {
        assert_eq!(access_phase(token, json!({})).await, "halt 401 Invalid JWT");
    }
}

/// A header parameter outside RFC 7515 is accepted when its value is text.
/// With a value of any other JSON type the header is not read.
#[tokio::test]
async fn access_phase_unknown_header_parameters_have_to_be_text() {
    assert_eq!(
        access_phase(fixtures::HS256_HEADER_EXTRA_TEXT, json!({})).await,
        "continue iss=fixture-key alg=HS256"
    );
    assert_eq!(
        access_phase(fixtures::HS256_HEADER_EXTRA_NUMBER, json!({})).await,
        "halt 401 Bad token; invalid JWT"
    );
}

// ── JwtPlugin: access phase, shape of the registered claims ──────────────────
//
// Before it looks up the key claim, the access phase requires of the claims
// object what RFC 7519 says about the registered claims the plugin knows:
// `exp` and `nbf` are numbers (NumericDate, sections 4.1.4 and 4.1.5), `iss`
// and `sub` are text (StringOrURI, sections 4.1.1 and 4.1.2), and none of
// these names occurs twice (section 4: claim names are unique). The plugin
// has no audience of its own, so a claims object with an `aud` member
// (section 4.1.3) is answered the same way, whatever the member holds and
// however often it occurs. The answer is 401 "Invalid JWT", the one for
// claims that are not a JSON object.
//
// What the values are (whether `exp` has passed, whose `iss` it is) is
// checked after that, with the credential, and members other than these five
// are not looked at here.

/// A token made of the header `{"typ":"JWT","alg":"HS256"}` and the given
/// claims text, signed with [`HS256_SECRET`]: if it is refused, then for its
/// claims.
fn token_with_claims(claims: &str) -> String {
    let part = |text: &str| URL_SAFE_NO_PAD.encode(text);
    let signed = format!(
        "{}.{}",
        part(r#"{"typ":"JWT","alg":"HS256"}"#),
        part(claims)
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(HS256_SECRET.as_bytes()).unwrap();
    mac.update(signed.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{signed}.{signature}")
}

#[tokio::test]
async fn access_phase_halts_on_an_aud_member_of_any_shape() {
    let shapes = [
        r#""api.example.com""#,
        r#""""#,
        r#"["api.example.com"]"#,
        r#"["api.example.com","other.example.com"]"#,
        "[]",
        "5",
        "null",
        "true",
        "{}",
        r#"{"name":"api.example.com"}"#,
        r#"["api.example.com",5]"#,
        r#"[["api.example.com"]]"#,
    ];
    for aud in shapes {
        let token = token_with_claims(&format!(
            r#"{{"aud":{aud},"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}}"#
        ));
        // The same answer whichever claim is the key claim.
        for config in [json!({}), json!({"key_claim_name": "sub"})] {
            assert_eq!(
                access_phase(&token, config).await,
                "halt 401 Invalid JWT",
                "aud: {aud}"
            );
        }
    }
}

#[tokio::test]
async fn access_phase_halts_on_exp_or_nbf_that_is_not_a_number() {
    assert_eq!(
        access_phase(fixtures::HS256_EXP_TEXT, json!({})).await,
        "halt 401 Invalid JWT"
    );
    let shapes = [
        r#""4102444800""#,
        r#""""#,
        "null",
        "true",
        "[]",
        "[4102444800]",
        "{}",
        r#"{"value":4102444800}"#,
    ];
    for claim in ["exp", "nbf"] {
        for value in shapes {
            let token = token_with_claims(&format!(
                r#"{{"iss":"fixture-key","sub":"fixture-consumer","{claim}":{value}}}"#
            ));
            assert_eq!(
                access_phase(&token, json!({})).await,
                "halt 401 Invalid JWT",
                "{claim}: {value}"
            );
        }
    }
}

#[tokio::test]
async fn access_phase_halts_on_iss_or_sub_that_is_not_text() {
    let shapes = [
        "5",
        "null",
        "true",
        "[]",
        r#"["fixture-key"]"#,
        "{}",
        r#"{"name":"fixture-key"}"#,
    ];
    for value in shapes {
        // `iss` is the key claim unless the configuration names another
        // one. Either way the answer is the one for claims that cannot be
        // read, not the one for a missing key claim.
        let token = token_with_claims(&format!(
            r#"{{"exp":4102444800,"iss":{value},"sub":"fixture-consumer","tenant":"tenant-a"}}"#
        ));
        for config in [json!({}), json!({"key_claim_name": "tenant"})] {
            assert_eq!(
                access_phase(&token, config).await,
                "halt 401 Invalid JWT",
                "iss: {value}"
            );
        }
        let token = token_with_claims(&format!(
            r#"{{"exp":4102444800,"iss":"fixture-key","sub":{value}}}"#
        ));
        for config in [json!({}), json!({"key_claim_name": "sub"})] {
            assert_eq!(
                access_phase(&token, config).await,
                "halt 401 Invalid JWT",
                "sub: {value}"
            );
        }
    }
}

#[tokio::test]
async fn access_phase_halts_on_a_registered_claim_that_occurs_twice() {
    let claims = [
        // The same value twice.
        r#"{"exp":4102444800,"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","nbf":0,"nbf":0,"sub":"fixture-consumer"}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","iss":"fixture-key","sub":"fixture-consumer"}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer","sub":"fixture-consumer"}"#,
        r#"{"aud":"api.example.com","aud":"api.example.com","exp":4102444800,"iss":"fixture-key"}"#,
        // Two different values, in either order.
        r#"{"exp":1000000000,"iss":"fixture-key","sub":"fixture-consumer","exp":4102444800}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer","exp":1000000000}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","nbf":0,"sub":"fixture-consumer","nbf":4102444800}"#,
        r#"{"iss":"first-key","exp":4102444800,"sub":"fixture-consumer","iss":"second-key"}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","sub":"first-consumer","sub":"second-consumer"}"#,
        r#"{"aud":5,"exp":4102444800,"iss":"fixture-key","aud":null}"#,
    ];
    for text in claims {
        let token = token_with_claims(text);
        for config in [json!({}), json!({"key_claim_name": "sub"})] {
            assert_eq!(
                access_phase(&token, config).await,
                "halt 401 Invalid JWT",
                "{text}"
            );
        }
    }
}

/// Registered claims of the expected shape pass, whatever their values:
/// an `exp` that is an integer or a fractional number, in the future or
/// not, with or without `nbf` and `sub`. An empty `claims_to_verify` asks
/// for no more than the shape.
#[tokio::test]
async fn access_phase_continues_with_registered_claims_of_the_expected_shape() {
    let claims = [
        r#"{"iss":"fixture-key"}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","sub":"fixture-consumer"}"#,
        r#"{"exp":4102444800,"iss":"fixture-key","nbf":0,"sub":"fixture-consumer"}"#,
        r#"{"exp":4102444800.5,"iss":"fixture-key","nbf":1767225600.25,"sub":"fixture-consumer"}"#,
        r#"{"exp":4.1024448e9,"iss":"fixture-key","sub":""}"#,
        r#"{"exp":1000000000,"iss":"fixture-key","nbf":4102444800,"sub":"fixture-consumer"}"#,
        r#"{"exp":0,"iss":"fixture-key","nbf":-1,"sub":"fixture-consumer"}"#,
        // `iat` and `jti` are not among the claims this read looks at.
        r#"{"exp":4102444800,"iat":"2026-01-01","iss":"fixture-key","jti":7}"#,
    ];
    for text in claims {
        assert_eq!(
            access_phase(&token_with_claims(text), json!({"claims_to_verify": []})).await,
            "continue iss=fixture-key alg=HS256",
            "{text}"
        );
    }
}

/// A member that is not one of the five may occur more than once; the
/// last value is the one that counts.
#[tokio::test]
async fn access_phase_keeps_the_last_value_of_a_repeated_member_that_is_not_registered() {
    let token = token_with_claims(
        r#"{"exp":4102444800,"iss":"fixture-key","tenant":"first-tenant","tenant":"second-tenant"}"#,
    );
    assert_eq!(
        access_phase(&token, json!({})).await,
        "continue iss=fixture-key alg=HS256"
    );
    assert_eq!(
        access_phase(&token, json!({"key_claim_name": "tenant"})).await,
        "continue iss=second-tenant alg=HS256"
    );
}
