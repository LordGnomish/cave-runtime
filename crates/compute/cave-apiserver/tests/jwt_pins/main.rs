// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Service account tokens through `TokenIssuer::issue` and
//! `TokenIssuer::verify`, with literal tokens.
//!
//! The tokens in `jwt_pins/fixtures.rs` were signed once and are never
//! regenerated, so each test states what `verify` does with one fixed
//! input: which tokens it accepts and with which claims, which it refuses,
//! and which [`TokenError`] a refusal is. A change in any of these, for
//! example after an update of the `jsonwebtoken` dependency, shows up as a
//! failing test.

use cave_apiserver::service_account_token::{
    KubernetesClaim, NamedRef, ServiceAccount, TokenClaims, TokenError, TokenIssuer,
    TokenRequestSpec,
};

mod fixtures;

const ISSUER: &str = "https://issuer.example.com";
const AUDIENCE: &str = "https://api.example.com";
const TENANT: &str = "acme";
/// 2100-01-01T00:00:00Z.
const FAR_FUTURE: i64 = 4_102_444_800;
/// 2026-01-01T00:00:00Z.
const ISSUED: i64 = 1_767_225_600;

fn issuer() -> TokenIssuer {
    TokenIssuer::with_secret(ISSUER, fixtures::SECRET.to_vec())
}

/// The claims of `fixtures::VALID`.
fn stored_claims() -> TokenClaims {
    TokenClaims {
        iss: ISSUER.to_string(),
        sub: "system:serviceaccount:default:fixture-sa".to_string(),
        aud: vec![AUDIENCE.to_string()],
        exp: FAR_FUTURE,
        nbf: ISSUED,
        iat: ISSUED,
        jti: "6a1f0c3e-2b4d-4e5f-8a7b-9c0d1e2f3a4b".to_string(),
        kubernetes_io: KubernetesClaim {
            namespace: "default".to_string(),
            serviceaccount: NamedRef {
                name: "fixture-sa".to_string(),
                uid: "uid-default-fixture-sa".to_string(),
            },
            pod: None,
            secret: None,
            tenant_id: TENANT.to_string(),
        },
    }
}

/// The message of the `TokenError::Jwt` that `verify` returns for `token`.
fn jwt_error(token: &str) -> String {
    match issuer().verify(token, AUDIENCE, TENANT) {
        Err(TokenError::Jwt(message)) => message,
        Err(other) => panic!("expected TokenError::Jwt, got {other:?}"),
        Ok(claims) => panic!("expected a refusal, got the claims {claims:?}"),
    }
}

#[test]
fn stored_token_verifies_with_its_claims() {
    let claims = issuer()
        .verify(fixtures::VALID, AUDIENCE, TENANT)
        .expect("the stored token verifies");
    assert_eq!(claims, stored_claims());
}

#[test]
fn issued_token_verifies_in_a_second_issuer_with_the_same_secret() {
    let account = ServiceAccount {
        tenant_id: TENANT.to_string(),
        namespace: "default".to_string(),
        name: "fixture-sa".to_string(),
        uid: "uid-default-fixture-sa".to_string(),
    };
    let spec = TokenRequestSpec {
        audiences: vec![AUDIENCE.to_string()],
        expiration_seconds: 600,
        bound_object: None,
    };
    let status = issuer().issue(&account, &spec).expect("issue");

    // `{"typ":"JWT","alg":"HS256"}`, as in every stored token.
    let header = status.token.split('.').next().expect("three parts");
    assert_eq!(header, "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9");

    let claims = issuer()
        .verify(&status.token, AUDIENCE, TENANT)
        .expect("a second issuer with the same secret verifies the token");
    assert_eq!(claims.iss, ISSUER);
    assert_eq!(claims.sub, "system:serviceaccount:default:fixture-sa");
    assert_eq!(claims.aud, vec![AUDIENCE.to_string()]);
    assert_eq!(claims.exp, status.expiration_timestamp.timestamp());
    assert_eq!(claims.exp - claims.iat, 600);
    assert_eq!(claims.nbf, claims.iat);
    assert_eq!(claims.kubernetes_io.tenant_id, TENANT);

    let other = TokenIssuer::with_secret(ISSUER, b"another-fixture-secret-test-only".to_vec());
    assert!(matches!(
        other.verify(&status.token, AUDIENCE, TENANT),
        Err(TokenError::Jwt(message)) if message == "InvalidSignature"
    ));
}

#[test]
fn token_signed_with_another_secret_is_refused() {
    assert_eq!(jwt_error(fixtures::OTHER_SECRET), "InvalidSignature");
}

#[test]
fn token_whose_claims_were_replaced_is_refused() {
    assert_eq!(jwt_error(fixtures::CLAIMS_CHANGED), "InvalidSignature");
}

#[test]
fn token_with_an_empty_signature_part_is_refused() {
    assert_eq!(jwt_error(fixtures::SIGNATURE_EMPTY), "InvalidSignature");
}

#[test]
fn tokens_of_other_hmac_algorithms_are_refused() {
    assert_eq!(jwt_error(fixtures::HS384), "InvalidAlgorithm");
    assert_eq!(jwt_error(fixtures::HS512), "InvalidAlgorithm");
}

#[test]
fn token_that_names_no_signature_algorithm_is_refused() {
    let message = jwt_error(fixtures::ALG_NONE);
    assert!(
        message.starts_with("JSON error: unknown variant `none`"),
        "{message}"
    );
}

#[test]
fn expired_token_is_refused() {
    assert_eq!(jwt_error(fixtures::EXPIRED), "ExpiredSignature");
}

#[test]
fn token_that_is_not_valid_yet_is_refused() {
    assert_eq!(jwt_error(fixtures::NBF_FUTURE), "ImmatureSignature");
}

#[test]
fn token_of_another_issuer_is_refused() {
    assert_eq!(jwt_error(fixtures::OTHER_ISSUER), "InvalidIssuer");
}

#[test]
fn token_for_other_audiences_is_refused() {
    assert_eq!(jwt_error(fixtures::OTHER_AUDIENCES), "InvalidAudience");
    assert_eq!(jwt_error(fixtures::NO_AUDIENCES), "InvalidAudience");
    assert!(matches!(
        issuer().verify(fixtures::VALID, "https://other.example.com", TENANT),
        Err(TokenError::Jwt(message)) if message == "InvalidAudience"
    ));
}

#[test]
fn token_of_another_tenant_is_refused() {
    match issuer().verify(fixtures::VALID, AUDIENCE, "globex") {
        Err(TokenError::TenantMismatch { token, expected }) => {
            assert_eq!(token, TENANT);
            assert_eq!(expected, "globex");
        }
        other => panic!("expected TokenError::TenantMismatch, got {other:?}"),
    }
}

/// `exp` and `nbf` are required members of the claim set and are read as
/// integers.
#[test]
fn claims_that_do_not_fit_the_claim_set_are_refused() {
    let message = jwt_error(fixtures::NO_EXP);
    assert!(
        message.starts_with("JSON error: missing field `exp`"),
        "{message}"
    );
    let message = jwt_error(fixtures::EXP_TEXT);
    assert!(
        message.starts_with("JSON error: invalid type: string"),
        "{message}"
    );
    let message = jwt_error(fixtures::NBF_TEXT);
    assert!(
        message.starts_with("JSON error: invalid type: string"),
        "{message}"
    );
}

#[test]
fn negative_exp_is_refused() {
    assert_eq!(
        jwt_error(fixtures::EXP_NEGATIVE),
        "Missing required claim: exp"
    );
}

/// `nbf` is compared with the clock as a time since 1970; a negative number
/// is not one.
#[test]
fn negative_nbf_is_refused() {
    assert_eq!(
        jwt_error(fixtures::NBF_NEGATIVE),
        "Invalid format for claim: nbf"
    );
}

#[test]
fn text_that_is_not_a_token_is_refused() {
    assert_eq!(jwt_error(""), "InvalidToken");
    assert_eq!(jwt_error("not-a-token"), "InvalidToken");
    assert_eq!(jwt_error(fixtures::TWO_PARTS), "InvalidToken");
    let message = jwt_error(fixtures::HEADER_NOT_JSON);
    assert!(message.starts_with("JSON error: "), "{message}");
    let message = jwt_error(fixtures::CLAIMS_NOT_JSON);
    assert!(message.starts_with("JSON error: "), "{message}");
}

/// The signature part is decoded before it is compared: text that is not
/// base64url is reported as that, not as a signature mismatch.
#[test]
fn signature_part_that_is_not_base64url_is_refused() {
    for token in [
        fixtures::SIGNATURE_NOT_BASE64,
        fixtures::SIGNATURE_SHORTENED,
    ] {
        let message = jwt_error(token);
        assert!(message.starts_with("Base64 error: "), "{message}");
    }
}

/// A header parameter outside RFC 7515 is accepted when its value is text.
/// With a value of any other JSON type the header is not read.
#[test]
fn unknown_header_parameters_have_to_be_text() {
    let claims = issuer()
        .verify(fixtures::HEADER_EXTRA_TEXT, AUDIENCE, TENANT)
        .expect("a text parameter is accepted");
    assert_eq!(claims, stored_claims());
    let message = jwt_error(fixtures::HEADER_EXTRA_NUMBER);
    assert!(
        message.starts_with("JSON error: invalid type: integer `1`, expected a string"),
        "{message}"
    );
}
