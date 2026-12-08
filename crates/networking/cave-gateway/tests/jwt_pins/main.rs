// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The JWT plugin of the gateway: `verify_jwt_hs256`, `verify_jwt_rs256`,
//! `verify_jwt_es256` and the access phase of `JwtPlugin`, with literal
//! tokens.
//!
//! The tokens in `jwt_pins/fixtures.rs` were signed once and are never
//! regenerated, so each test states what the plugin does with one fixed
//! input: which tokens the three functions verify, which they refuse, and
//! how the access phase answers. A change in any of these, for example
//! after an update of the `jsonwebtoken` dependency, shows up as a failing
//! test.

use std::collections::HashMap;

use bytes::Bytes;
use cave_gateway::plugins::jwt::{JwtPlugin, verify_jwt_es256, verify_jwt_hs256, verify_jwt_rs256};
use cave_gateway::plugins::{GatewayPlugin, PluginCtx, PluginResult};
use serde_json::{Value, json};

mod fixtures;

use fixtures::{HS256_SECRET, P256_A_SPKI_PEM, RSA_A_SPKI_PEM};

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

/// Runs the access phase for a request that presents `token` as a bearer
/// token and renders the outcome as one line: `continue iss=… alg=…` with
/// what the plugin stored for the next phase, or `halt <status> <message>`.
async fn access_phase(token: &str, config: Value) -> String {
    let mut headers = HashMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {token}"));
    let mut ctx = PluginCtx::new(
        "GET".to_string(),
        "/".to_string(),
        headers,
        Bytes::new(),
        "192.0.2.1".to_string(),
    );
    match JwtPlugin.access(&mut ctx, &config).await {
        PluginResult::Continue => {
            assert_eq!(ctx.ctx["jwt_token"], json!(token));
            format!(
                "continue iss={} alg={}",
                ctx.ctx["jwt_iss"].as_str().expect("jwt_iss is text"),
                ctx.ctx["jwt_alg"].as_str().expect("jwt_alg is text"),
            )
        }
        PluginResult::Modified => "modified".to_string(),
        PluginResult::Halt(response) => {
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("the body is in memory");
            let body: Value = serde_json::from_slice(&body).expect("the body is JSON");
            format!(
                "halt {status} {}",
                body["message"].as_str().expect("message is text")
            )
        }
    }
}

#[tokio::test]
async fn access_phase_stores_key_claim_and_algorithm_of_a_stored_token() {
    let cases = [
        (fixtures::HS256, "continue iss=fixture-key alg=HS256"),
        (fixtures::HS384, "continue iss=fixture-key alg=HS384"),
        (fixtures::RS256, "continue iss=fixture-key alg=RS256"),
        (fixtures::RS256_KID, "continue iss=fixture-key alg=RS256"),
        (fixtures::RS384, "continue iss=fixture-key alg=RS384"),
        (fixtures::PS256, "continue iss=fixture-key alg=PS256"),
        (fixtures::ES256, "continue iss=fixture-key alg=ES256"),
        (fixtures::ES384, "continue iss=fixture-key alg=ES384"),
        (fixtures::EDDSA, "continue iss=fixture-key alg=EdDSA"),
    ];
    for (token, expected) in cases {
        assert_eq!(access_phase(token, json!({})).await, expected);
    }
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

/// The access phase finds the credential a token belongs to. Whether the
/// signature is the credential's and whether the token has expired is
/// decided afterwards, with the credential's key, by the three functions
/// above.
#[tokio::test]
async fn access_phase_leaves_signature_and_exp_to_the_credential_check() {
    let cases = [
        fixtures::HS256_OTHER_SECRET,
        fixtures::HS256_SIGNATURE_NOT_BASE64,
        fixtures::HS256_EXPIRED,
        fixtures::HS256_NO_EXP,
        fixtures::HS256_EXP_TEXT,
    ];
    for token in cases {
        assert_eq!(
            access_phase(token, json!({})).await,
            "continue iss=fixture-key alg=HS256"
        );
    }
}

/// Of the registered claims the access phase looks at `aud` and at the key
/// claim. The tokens whose other registered claims the three functions
/// above cannot read (`hs256_refuses_registered_claims_it_cannot_read`) pass
/// it and are left to the credential check. Of a key claim that occurs
/// twice, the second value is the one it stores.
#[tokio::test]
async fn access_phase_leaves_the_other_registered_claims_to_the_credential_check() {
    let cases = [
        (
            fixtures::HS256_EXP_LIST,
            "continue iss=fixture-key alg=HS256",
        ),
        (
            fixtures::HS256_NBF_OBJECT,
            "continue iss=fixture-key alg=HS256",
        ),
        (
            fixtures::HS256_SUB_LIST,
            "continue iss=fixture-key alg=HS256",
        ),
        (
            fixtures::HS256_EXP_TWICE,
            "continue iss=fixture-key alg=HS256",
        ),
        (
            fixtures::HS256_ISS_TWICE,
            "continue iss=second-key alg=HS256",
        ),
    ];
    for (token, expected) in cases {
        assert_eq!(access_phase(token, json!({})).await, expected);
    }
}

/// A token that is addressed to an audience is answered with 401; an `aud`
/// that is neither text nor a list of text is not read as an audience.
#[tokio::test]
async fn access_phase_halts_on_a_token_that_carries_an_audience() {
    let halted = [
        fixtures::HS256_AUD_TEXT,
        fixtures::HS256_AUD_LIST,
        fixtures::HS256_AUD_EMPTY_LIST,
        fixtures::RS256_AUD_TEXT,
    ];
    for token in halted {
        assert_eq!(access_phase(token, json!({})).await, "halt 401 Invalid JWT");
    }
    assert_eq!(
        access_phase(fixtures::HS256_AUD_NUMBER, json!({})).await,
        "continue iss=fixture-key alg=HS256"
    );
}

#[tokio::test]
async fn access_phase_halts_on_a_header_it_cannot_read() {
    let halted = [
        "",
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
