// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Token validation in [`AuthEngine`] and key handling in
//! [`cave_mesh::jwks`], driven through the crate's public functions with
//! literal tokens.
//!
//! The tokens in `jwt_pins/fixtures.rs` were signed once and are never
//! regenerated, so each test states what the crate does with one fixed
//! input: which tokens it accepts and with which claims, which it refuses,
//! and which [`MeshError`] message a refusal carries. A change in any of
//! these, for example after an update of the `jsonwebtoken` dependency,
//! shows up as a failing test.
//!
//! `jwks` builds keys and a `Validation` but has no function that decodes
//! a token with them; the tests of that half pass both to
//! `jsonwebtoken::decode` themselves.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use cave_mesh::jwks::{IssuerValidation, JwkSet, JwksCache, StubTransport};
use cave_mesh::{AuthEngine, MeshError, RequestAuthentication, RequestContext};
use chrono::Utc;
use jsonwebtoken::Algorithm;
use serde_json::{Value, json};

mod fixtures;

/// 2100-01-01T00:00:00Z, the `exp` of every token that is not expired.
const FAR_FUTURE: i64 = 4_102_444_800;

// ── AuthEngine ───────────────────────────────────────────────────────────────

const SUBJECT: &str = "spiffe://example.org/ns/default/sa/fixture";
const ISSUER: &str = "https://issuer.example.org";

fn engine() -> AuthEngine {
    AuthEngine::new(fixtures::HS256_SECRET)
}

/// The message of the `MeshError::Jwt` that `validate_jwt` returns for
/// `token`.
fn refusal(token: &str) -> String {
    match engine().validate_jwt(token) {
        Err(MeshError::Jwt(message)) => message,
        Err(other) => panic!("expected MeshError::Jwt, got {other:?}"),
        Ok(claims) => panic!("expected a refusal, got the claims {claims:?}"),
    }
}

#[test]
fn stored_hs256_token_is_accepted_with_its_claims() {
    let claims = engine()
        .validate_jwt(fixtures::VALID)
        .expect("the stored token verifies");
    assert_eq!(claims["sub"], json!(SUBJECT));
    assert_eq!(claims["iss"], json!(ISSUER));
    assert_eq!(claims["exp"], json!(FAR_FUTURE));
    assert_eq!(claims["groups"], json!(["dev"]));
    assert_eq!(claims.len(), 4);
}

#[test]
fn authenticate_request_takes_the_principal_from_a_stored_token() {
    let engine = engine();
    engine.upsert_request_auth(RequestAuthentication {
        name: "require-jwt".to_string(),
        namespace: "default".to_string(),
        selector: None,
        jwt_rules: Vec::new(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    });

    let mut ctx = RequestContext::default();
    engine
        .authenticate_request("default", &HashMap::new(), Some(fixtures::VALID), &mut ctx)
        .expect("the stored token authenticates the request");
    assert_eq!(ctx.request_principal.as_deref(), Some(SUBJECT));
    let claims = ctx.jwt_claims.expect("the claims are attached");
    assert_eq!(claims["iss"], json!(ISSUER));

    let mut ctx = RequestContext::default();
    let err = engine
        .authenticate_request(
            "default",
            &HashMap::new(),
            Some(fixtures::EXPIRED),
            &mut ctx,
        )
        .expect_err("an expired token does not authenticate the request");
    assert!(
        matches!(&err, MeshError::Jwt(message) if message == "ExpiredSignature"),
        "{err:?}"
    );
    assert!(ctx.request_principal.is_none());
    assert!(ctx.jwt_claims.is_none());
}

#[test]
fn token_signed_with_another_secret_is_refused() {
    assert_eq!(refusal(fixtures::OTHER_SECRET), "InvalidSignature");
}

#[test]
fn token_whose_claims_were_replaced_is_refused() {
    assert_eq!(refusal(fixtures::CLAIMS_CHANGED), "InvalidSignature");
}

#[test]
fn token_with_an_empty_signature_part_is_refused() {
    assert_eq!(refusal(fixtures::SIGNATURE_EMPTY), "InvalidSignature");
}

#[test]
fn tokens_of_other_hmac_algorithms_are_refused() {
    assert_eq!(refusal(fixtures::HS384), "InvalidAlgorithm");
    assert_eq!(refusal(fixtures::HS512), "InvalidAlgorithm");
}

#[test]
fn token_that_names_no_signature_algorithm_is_refused() {
    let message = refusal(fixtures::ALG_NONE);
    assert!(
        message.starts_with("JSON error: unknown variant `none`"),
        "{message}"
    );
}

#[test]
fn expired_token_is_refused() {
    assert_eq!(refusal(fixtures::EXPIRED), "ExpiredSignature");
}

#[test]
fn token_without_a_text_sub_is_refused() {
    assert_eq!(refusal(fixtures::NO_SUB), "Missing required claim: sub");
    assert_eq!(refusal(fixtures::SUB_NUMBER), "Missing required claim: sub");
}

/// The engine is configured with no audience of its own, so a token that is
/// addressed to an audience is not for it.
#[test]
fn token_that_carries_an_audience_is_refused() {
    assert_eq!(refusal(fixtures::AUD_TEXT), "InvalidAudience");
    assert_eq!(refusal(fixtures::AUD_LIST), "InvalidAudience");
    assert_eq!(refusal(fixtures::AUD_EMPTY_LIST), "InvalidAudience");
}

#[test]
fn text_that_is_not_three_parts_is_refused() {
    assert_eq!(refusal(""), "InvalidToken");
    assert_eq!(refusal("not-a-token"), "InvalidToken");
    assert_eq!(refusal(fixtures::TWO_PARTS), "InvalidToken");
    // The first two of four parts are taken for the header.
    let message = refusal(fixtures::FOUR_PARTS);
    assert!(message.starts_with("Base64 error: "), "{message}");
}

#[test]
fn header_that_cannot_be_read_is_refused() {
    let message = refusal(fixtures::HEADER_NOT_BASE64);
    assert!(message.starts_with("Base64 error: "), "{message}");
    let message = refusal(fixtures::HEADER_NOT_JSON);
    assert!(message.starts_with("JSON error: "), "{message}");
}

#[test]
fn signed_claims_that_cannot_be_read_are_refused() {
    let message = refusal(fixtures::CLAIMS_NOT_BASE64);
    assert!(message.starts_with("Base64 error: "), "{message}");
    let message = refusal(fixtures::CLAIMS_NOT_JSON);
    assert!(message.starts_with("JSON error: "), "{message}");
    let message = refusal(fixtures::CLAIMS_LIST);
    assert!(message.starts_with("JSON error: "), "{message}");
}

/// The signature part is decoded before it is compared: text that is not
/// base64url is reported as that, not as a signature mismatch.
#[test]
fn signature_part_that_is_not_base64url_is_refused() {
    for token in [
        fixtures::SIGNATURE_NOT_BASE64,
        fixtures::SIGNATURE_SHORTENED,
        fixtures::TRAILING_NEWLINE,
    ] {
        let message = refusal(token);
        assert!(message.starts_with("Base64 error: "), "{message}");
    }
}

/// A header parameter outside RFC 7515 is accepted when its value is text.
/// With a value of any other JSON type the header is not read.
#[test]
fn unknown_header_parameters_have_to_be_text() {
    let claims = engine()
        .validate_jwt(fixtures::HEADER_EXTRA_TEXT)
        .expect("a text parameter is accepted");
    assert_eq!(claims["sub"], json!(SUBJECT));
    let message = refusal(fixtures::HEADER_EXTRA_NUMBER);
    assert!(
        message.starts_with("JSON error: invalid type: integer `1`, expected a string"),
        "{message}"
    );
}

/// `exp` is evaluated when the token has one; the engine does not require
/// it.
#[test]
fn token_without_exp_is_accepted() {
    let claims = engine()
        .validate_jwt(fixtures::NO_EXP)
        .expect("exp is optional");
    assert!(!claims.contains_key("exp"));
    assert_eq!(claims["sub"], json!(SUBJECT));
}

/// An `exp` with a fraction is a number and is compared like one.
#[test]
fn exp_with_a_fraction_is_read_as_a_time() {
    let claims = engine()
        .validate_jwt(fixtures::EXP_FRACTION)
        .expect("a fractional exp in the future is accepted");
    assert_eq!(claims["exp"], json!(4_102_444_800.5_f64));
}

/// An `exp` that is present has to be a time the engine can compare with
/// the clock: a JSON number that is not negative.
#[test]
fn exp_that_is_not_a_non_negative_number_is_refused() {
    let outcome = |token| match engine().validate_jwt(token) {
        Ok(claims) => format!("accepted with exp {}", claims["exp"]),
        Err(err) => err.to_string(),
    };
    assert_eq!(
        [
            outcome(fixtures::EXP_TEXT),
            outcome(fixtures::EXP_NULL),
            outcome(fixtures::EXP_NEGATIVE),
        ],
        [
            "JWT error: Invalid format for claim: exp",
            "JWT error: Invalid format for claim: exp",
            "JWT error: Invalid format for claim: exp",
        ]
    );
}

#[test]
fn nbf_is_not_evaluated() {
    let claims = engine()
        .validate_jwt(fixtures::NBF_FUTURE)
        .expect("nbf plays no part in the decision");
    assert_eq!(claims["nbf"], json!(FAR_FUTURE - 86_400));
}

// ── jwks ─────────────────────────────────────────────────────────────────────

const JWKS_URI: &str = "https://issuer.example.org/.well-known/jwks.json";
const JWKS_AUDIENCE: &str = "mesh-fixture-audience";

fn jwks_document() -> String {
    json!({
        "keys": [
            {"kty": "oct", "kid": "hmac", "k": fixtures::OCT_K},
            {"kty": "oct", "kid": "hmac-384", "alg": "HS384", "k": fixtures::OCT_K},
            {"kty": "oct", "kid": "hmac-512", "alg": "HS512", "k": fixtures::OCT_K},
            {"kty": "RSA", "kid": "rsa-a", "use": "sig", "alg": "RS256", "n": fixtures::RSA_A_N, "e": "AQAB"},
            {"kty": "RSA", "kid": "rsa-a-384", "alg": "RS384", "n": fixtures::RSA_A_N, "e": "AQAB"},
            {"kty": "RSA", "kid": "rsa-a-512", "alg": "RS512", "n": fixtures::RSA_A_N, "e": "AQAB"},
            {"kty": "RSA", "kid": "rsa-b", "n": fixtures::RSA_B_N, "e": "AQAB"},
            {"kty": "RSA", "kid": "rsa-short", "n": fixtures::RSA_SHORT_N, "e": "AQAB"},
            {"kty": "EC", "kid": "p256-a", "crv": "P-256", "x": fixtures::P256_A_X, "y": fixtures::P256_A_Y},
            {"kty": "EC", "kid": "p256-b", "crv": "P-256", "x": fixtures::P256_B_X, "y": fixtures::P256_B_Y},
            {"kty": "EC", "kid": "p384-a", "alg": "ES384", "crv": "P-384", "x": fixtures::P384_A_X, "y": fixtures::P384_A_Y},
        ]
    })
    .to_string()
}

/// The key set as the cache returns it for the issuer.
fn key_set() -> JwkSet {
    let transport = Arc::new(StubTransport::new());
    transport.set(JWKS_URI, jwks_document());
    let cache = JwksCache::new(transport, Duration::from_secs(60));
    cache.register_issuer(ISSUER, JWKS_URI);
    cache.fetch(ISSUER).expect("the stub document parses")
}

fn issuer_validation(audiences: &[&str]) -> IssuerValidation {
    IssuerValidation {
        issuer: ISSUER.to_string(),
        audiences: audiences.iter().map(|a| a.to_string()).collect(),
        jwks_uri: JWKS_URI.to_string(),
        allowed_algs: vec![Algorithm::RS256],
        leeway_seconds: 30,
    }
}

/// Decodes `token` with the key `kid` of the set and with the validation
/// the crate derives for that key's algorithm. A refusal is returned as the
/// text of the `jsonwebtoken` error.
fn decode_with(kid: &str, audiences: &[&str], token: &str) -> Result<Value, String> {
    let set = key_set();
    let jwk = set.find(Some(kid)).expect("the kid is in the set");
    let key = jwk.decoding_key().expect("the key builds");
    let algorithm = jwk.algorithm().expect("the algorithm is supported");
    let validation = issuer_validation(audiences).to_validation(algorithm);
    jsonwebtoken::decode::<Value>(token, &key, &validation)
        .map(|data| data.claims)
        .map_err(|e| e.to_string())
}

#[test]
fn keys_built_from_jwk_members_verify_a_stored_token_per_algorithm() {
    let cases = [
        ("hmac", Algorithm::HS256, fixtures::JWKS_HS256),
        ("hmac-384", Algorithm::HS384, fixtures::JWKS_HS384),
        ("hmac-512", Algorithm::HS512, fixtures::JWKS_HS512),
        ("rsa-a", Algorithm::RS256, fixtures::JWKS_RS256),
        ("rsa-a-384", Algorithm::RS384, fixtures::JWKS_RS384),
        ("rsa-a-512", Algorithm::RS512, fixtures::JWKS_RS512),
        ("p256-a", Algorithm::ES256, fixtures::JWKS_ES256),
        ("p384-a", Algorithm::ES384, fixtures::JWKS_ES384),
    ];
    let set = key_set();
    for (kid, algorithm, token) in cases {
        let jwk = set.find(Some(kid)).expect("the kid is in the set");
        assert_eq!(jwk.algorithm().expect("supported"), algorithm, "{kid}");
        let claims = decode_with(kid, &[JWKS_AUDIENCE], token)
            .unwrap_or_else(|e| panic!("{kid} does not verify its stored token: {e}"));
        assert_eq!(
            claims,
            json!({
                "sub": "fixture-workload",
                "iss": ISSUER,
                "aud": JWKS_AUDIENCE,
                "exp": FAR_FUTURE,
            }),
            "{kid}"
        );
    }
}

#[test]
fn key_that_did_not_sign_the_token_is_refused() {
    assert_eq!(
        decode_with("rsa-b", &[JWKS_AUDIENCE], fixtures::JWKS_RS256).unwrap_err(),
        "InvalidSignature"
    );
    assert_eq!(
        decode_with("p256-b", &[JWKS_AUDIENCE], fixtures::JWKS_ES256).unwrap_err(),
        "InvalidSignature"
    );
}

#[test]
fn token_of_another_algorithm_than_the_key_is_refused() {
    let cases = [
        ("rsa-a", fixtures::JWKS_RS384),
        ("rsa-a", fixtures::JWKS_HS256),
        ("hmac", fixtures::JWKS_HS384),
        ("hmac", fixtures::JWKS_RS256),
        ("p256-a", fixtures::JWKS_ES384),
        ("p256-a", fixtures::JWKS_RS256),
        ("p384-a", fixtures::JWKS_ES256),
    ];
    for (kid, token) in cases {
        assert_eq!(
            decode_with(kid, &[JWKS_AUDIENCE], token).unwrap_err(),
            "InvalidAlgorithm",
            "{kid}"
        );
    }
}

#[test]
fn rs256_token_of_a_1024_bit_key_is_refused() {
    assert_eq!(
        decode_with(
            "rsa-short",
            &[JWKS_AUDIENCE],
            fixtures::JWKS_RS256_SHORT_KEY
        )
        .unwrap_err(),
        "InvalidSignature"
    );
}

#[test]
fn derived_validation_compares_exp_issuer_and_audience() {
    assert_eq!(
        decode_with("rsa-a", &[JWKS_AUDIENCE], fixtures::JWKS_RS256_EXPIRED).unwrap_err(),
        "ExpiredSignature"
    );
    assert_eq!(
        decode_with("rsa-a", &[JWKS_AUDIENCE], fixtures::JWKS_RS256_OTHER_ISSUER).unwrap_err(),
        "InvalidIssuer"
    );
    assert_eq!(
        decode_with(
            "rsa-a",
            &[JWKS_AUDIENCE],
            fixtures::JWKS_RS256_OTHER_AUDIENCE
        )
        .unwrap_err(),
        "InvalidAudience"
    );
    // Two configured audiences: one of them is enough.
    decode_with("rsa-a", &["another", JWKS_AUDIENCE], fixtures::JWKS_RS256)
        .expect("the token names one of the configured audiences");
}

#[test]
fn audience_is_not_compared_when_none_is_configured() {
    let claims = decode_with("rsa-a", &[], fixtures::JWKS_RS256_OTHER_AUDIENCE)
        .expect("no audience restriction is configured");
    assert_eq!(claims["aud"], json!("someone-else"));
}

#[test]
fn derived_validation_keeps_the_library_defaults_for_everything_else() {
    let v = issuer_validation(&[JWKS_AUDIENCE]).to_validation(Algorithm::ES256);
    assert_eq!(v.algorithms, vec![Algorithm::ES256]);
    assert_eq!(v.leeway, 30);
    assert_eq!(v.reject_tokens_expiring_in_less_than, 0);
    assert!(v.validate_exp);
    assert!(!v.validate_nbf);
    assert!(v.validate_aud);
    assert_eq!(v.required_spec_claims, HashSet::from(["exp".to_string()]));
    assert_eq!(v.iss, Some(HashSet::from([ISSUER.to_string()])));
    assert_eq!(v.aud, Some(HashSet::from([JWKS_AUDIENCE.to_string()])));
    assert_eq!(v.sub, None);
}

#[test]
fn jwk_members_that_cannot_be_decoded_are_jwt_errors() {
    let set = JwkSet::parse(
        r#"{"keys":[
            {"kty":"RSA","kid":"rsa","n":"!!","e":"AQAB"},
            {"kty":"EC","kid":"ec","x":"!!","y":"AA"},
            {"kty":"oct","kid":"url-safe-alphabet","k":"c2Vj-cmV0"},
            {"kty":"oct","kid":"no-padding","k":"c2VjcmV0cw"}
        ]}"#,
    )
    .expect("the document is JSON of the right shape");
    let cases = [
        ("rsa", "RSA JWK invalid: Base64 error: "),
        ("ec", "EC JWK invalid: Base64 error: "),
        ("url-safe-alphabet", "oct JWK invalid: Base64 error: "),
        ("no-padding", "oct JWK invalid: Base64 error: "),
    ];
    for (kid, prefix) in cases {
        let jwk = set.find(Some(kid)).expect("the kid is in the set");
        match jwk.decoding_key() {
            Err(MeshError::Jwt(message)) => {
                assert!(message.starts_with(prefix), "{kid}: {message}")
            }
            Err(other) => panic!("{kid}: expected MeshError::Jwt, got {other:?}"),
            Ok(_) => panic!("{kid}: expected an error"),
        }
    }
}
