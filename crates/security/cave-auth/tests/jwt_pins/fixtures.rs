// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Tokens and public key material for the tests in this directory.
//!
//! Everything here is test-only. The session secret and the key pairs were
//! generated for these tests and are used nowhere else; the private halves
//! of the key pairs were discarded after the tokens were signed. The stored
//! tokens were produced once, with `jsonwebtoken` 9.3.1, and are never
//! regenerated.
//!
//! The realm tokens under the signing secret that `keycloak::token_endpoint`
//! has in its source are not stored. The functions of the realm section put
//! them together when a test asks for them, always to the same text, which
//! is the text `jsonwebtoken` 9.3.1 produced for these claims.
//!
//! Times are fixed: `exp` 4102444800 is 2100-01-01T00:00:00Z, `iat`
//! 1767225600 is 2026-01-01T00:00:00Z and 1000000000 is
//! 2001-09-09T01:46:40Z.

use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::{Sha256, Sha384};

// ── Session tokens: HS256, read by `jwt_middleware` ──────────────────────────

// Shared secret of the middleware under test.
pub const SESSION_SECRET: &str = "cave-auth-fixture-hs256-secret-test-only";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"email":"fixture-user@example.com","exp":4102444800,"roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.hAzjpdgrbFeRZ39UShg6dxzQ4meZuQxerj8zMlEjTAs";

// The claims of `SESSION`, signed with a different secret.
pub const SESSION_OTHER_SECRET: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.2Plj0EpLj2cLPnOVxT2zgmy6hA2G_32v6hGnzU8M-A4";

// The claims of `SESSION`, signed with HS384 and `SESSION_SECRET`.
pub const SESSION_HS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzM4NCJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.Of_NCA7_PRlVdmZwJhLFJ7lvljcGAw9MRB3tt89Yb6woQtQUdh5MUrkfIGDhIuob";

// The claims of `SESSION` under the header {"typ":"JWT","alg":"none"}, with an
// empty signature part.
pub const SESSION_ALG_NONE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.";

// Header and signature of `SESSION` around different claims.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"email":"fixture-user@example.com","exp":4102444800,"roles":["platform_admin","dev"],"sub":"someone-else"}
pub const SESSION_CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoic29tZW9uZS1lbHNlIn0.hAzjpdgrbFeRZ39UShg6dxzQ4meZuQxerj8zMlEjTAs";

// From here on every session token is signed with `SESSION_SECRET`.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"email":"fixture-user@example.com","exp":1000000000,"roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION_EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6MTAwMDAwMDAwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.bVmkbEW6kqBsGIENWKt4zYWe-swGAsbCbOqQWX1iDOs";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"email":"fixture-user@example.com","roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION_NO_EXP: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsInJvbGVzIjpbInBsYXRmb3JtX2FkbWluIiwiZGV2Il0sInN1YiI6ImZpeHR1cmUtdXNlciJ9.W7uHX6LvcuI2eGhPovNjS01RM89-1YoxYcWmtZcXuh8";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"email":"fixture-user@example.com","exp":"4102444800","roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION_EXP_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6IjQxMDI0NDQ4MDAiLCJyb2xlcyI6WyJwbGF0Zm9ybV9hZG1pbiIsImRldiJdLCJzdWIiOiJmaXh0dXJlLXVzZXIifQ.bKJGpk1tXapIvU8njVgfLxuBrkJRCBsQCPxWpTcTqZ0";

// `nbf` 4102358400 is 2099-12-31T00:00:00Z.
// header: {"typ":"JWT","alg":"HS256"}
// claims: {"email":"fixture-user@example.com","exp":4102444800,"nbf":4102358400,"roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION_NBF_FUTURE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwibmJmIjo0MTAyMzU4NDAwLCJyb2xlcyI6WyJwbGF0Zm9ybV9hZG1pbiIsImRldiJdLCJzdWIiOiJmaXh0dXJlLXVzZXIifQ.W0_fjXevZh15OQw7nlFw--IvKM5cBFrx7gd_bMVOQ9k";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":"someone-else","email":"fixture-user@example.com","exp":4102444800,"roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION_AUD_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJzb21lb25lLWVsc2UiLCJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.wxPZVzyYOuSdsyhuvKUlmTOt8Ze07PCSjZXZi_76Vpo";

// header: {"typ":"JWT","alg":"HS256"}
// claims: {"aud":[],"email":"fixture-user@example.com","exp":4102444800,"roles":["platform_admin","dev"],"sub":"fixture-user"}
pub const SESSION_AUD_EMPTY_LIST: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOltdLCJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.9H9mRWHvJpVi4ITing_5RsBSvUVqzguSBbrU_q_VvEg";

// `SESSION` without its signature part and the dot before it.
pub const SESSION_TWO_PARTS: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0";

// `SESSION` with the base64url form of `not json` in place of the header.
pub const SESSION_HEADER_NOT_JSON: &str = "bm90IGpzb24.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.hAzjpdgrbFeRZ39UShg6dxzQ4meZuQxerj8zMlEjTAs";

// The signature is the one for exactly this text.
// header: {"typ":"JWT","alg":"HS256"}
// claims: not json
pub const SESSION_CLAIMS_NOT_JSON: &str =
    "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.bm90IGpzb24.UfPDdCIpBg0KiP6XX4kQBrPVn4g_-Kk9w6TDFwuFaIU";

// `SESSION` with nothing after the second dot.
pub const SESSION_SIGNATURE_EMPTY: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.";

// `SESSION` with `!!!` in place of the signature.
pub const SESSION_SIGNATURE_NOT_BASE64: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.!!!";

// The claims of `SESSION` under the header {"typ":"JWT","alg":"HS256","ver":1}.
pub const SESSION_HEADER_EXTRA_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6MX0.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.4EiQWHyvj5RlkZ_m8IKtwBPRfkO1PlXA9M9y5geFwBc";

// The claims of `SESSION` under the header {"typ":"JWT","alg":"HS256","ver":"1"}.
pub const SESSION_HEADER_EXTRA_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiIsInZlciI6IjEifQ.eyJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwicm9sZXMiOlsicGxhdGZvcm1fYWRtaW4iLCJkZXYiXSwic3ViIjoiZml4dHVyZS11c2VyIn0.wMhRedI8crFch603mp8tbkzlAWP9bSc2EjA5Ue5khSM";

// ── Realm tokens: HS256, issued and read by `keycloak::token_endpoint` ────────
//
// The module signs with a secret that it has in its source. No token under
// that secret is stored here: the ones the tests need are put together
// when a test asks for them, from the header and the claims as literal
// JSON text (exactly as `jsonwebtoken` 9.3.1 wrote them when these tokens
// were first produced, member order included) and an HMAC that the `hmac`
// crate computes. Each text is the same, character for character, as the
// stored token it replaces. The three realm tokens that are still stored
// carry no signature under that secret.

const HS256_JSON: &str = r#"{"typ":"JWT","alg":"HS256"}"#;
const HS384_JSON: &str = r#"{"typ":"JWT","alg":"HS384"}"#;
const HS256_VER_JSON: &str = r#"{"typ":"JWT","alg":"HS256","ver":1}"#;

const REALM_ACCESS_CLAIMS: &str = concat!(
    r#"{"aud":"account","client_id":"fixture-client","#,
    r#""email":"fixture-user@example.com","exp":4102444800,"iat":1767225600,"#,
    r#""iss":"http://localhost:8080/realms/myrealm","#,
    r#""preferred_username":"fixture-user","scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","typ":"Bearer"}"#,
);

const REALM_ACCESS_CLAIMS_CHANGED_CLAIMS: &str = concat!(
    r#"{"aud":"account","client_id":"fixture-client","#,
    r#""email":"fixture-user@example.com","exp":4102444800,"iat":1767225600,"#,
    r#""iss":"http://localhost:8080/realms/myrealm","#,
    r#""preferred_username":"fixture-user","scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"someone-else","typ":"Bearer"}"#,
);

const REALM_ACCESS_EXPIRED_CLAIMS: &str = concat!(
    r#"{"aud":"account","client_id":"fixture-client","#,
    r#""email":"fixture-user@example.com","exp":1000000000,"iat":1767225600,"#,
    r#""iss":"http://localhost:8080/realms/myrealm","#,
    r#""preferred_username":"fixture-user","scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","typ":"Bearer"}"#,
);

const REALM_ACCESS_OTHER_AUDIENCE_CLAIMS: &str = concat!(
    r#"{"aud":"someone-else","client_id":"fixture-client","#,
    r#""email":"fixture-user@example.com","exp":4102444800,"iat":1767225600,"#,
    r#""iss":"http://localhost:8080/realms/myrealm","#,
    r#""preferred_username":"fixture-user","scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","typ":"Bearer"}"#,
);

const REALM_ACCESS_OTHER_ISSUER_CLAIMS: &str = concat!(
    r#"{"aud":"account","client_id":"fixture-client","#,
    r#""email":"fixture-user@example.com","exp":4102444800,"iat":1767225600,"#,
    r#""iss":"https://other-issuer.example.net","#,
    r#""preferred_username":"fixture-user","scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","typ":"Bearer"}"#,
);

const REALM_REFRESH_CLAIMS: &str = concat!(
    r#"{"exp":4102444800,"iat":1767225600,"#,
    r#""iss":"http://localhost:8080/realms/myrealm","#,
    r#""scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","typ":"Refresh"}"#,
);

const REALM_REFRESH_EXPIRED_CLAIMS: &str = concat!(
    r#"{"exp":1000000000,"iat":1767225600,"#,
    r#""iss":"http://localhost:8080/realms/myrealm","#,
    r#""scope":"openid profile email","#,
    r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
    r#""sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","typ":"Refresh"}"#,
);

/// The signing secret of `keycloak::token_endpoint`. The constant is
/// private to that module and is not written out a second time here: it is
/// taken from the module's source text, which `include_str!` makes part of
/// this test binary.
fn realm_secret() -> &'static [u8] {
    const SOURCE: &str = include_str!("../../src/keycloak/token_endpoint.rs");
    let literal = SOURCE
        .lines()
        .find_map(|line| {
            line.strip_prefix("const SIGNING_SECRET: &[u8] = b\"")?
                .strip_suffix("\";")
        })
        .expect("the module declares its signing secret on one line");
    assert!(
        !literal.contains('\\'),
        "the secret is written without escapes"
    );
    literal.as_bytes()
}

/// `header` and `claims` in base64url, joined by a dot: the part of a token
/// that is signed.
fn message(header: &str, claims: &str) -> String {
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header),
        URL_SAFE_NO_PAD.encode(claims)
    )
}

/// The token with this header and these claims whose signature part is
/// their HMAC-SHA256 under the realm secret.
fn realm_hs256(header: &str, claims: &str) -> String {
    let message = message(header, claims);
    let mut mac =
        Hmac::<Sha256>::new_from_slice(realm_secret()).expect("HMAC takes a key of any length");
    mac.update(message.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{message}.{signature}")
}

/// The same with HMAC-SHA384.
fn realm_hs384(header: &str, claims: &str) -> String {
    let message = message(header, claims);
    let mut mac =
        Hmac::<Sha384>::new_from_slice(realm_secret()).expect("HMAC takes a key of any length");
    mac.update(message.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{message}.{signature}")
}

/// Puts a token together on first use and hands out the same text from
/// then on.
fn once(cell: &'static OnceLock<String>, build: impl FnOnce() -> String) -> &'static str {
    cell.get_or_init(build)
}

// header: {"typ":"JWT","alg":"HS256"}
// claims: `REALM_ACCESS_CLAIMS`
pub fn realm_access() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || realm_hs256(HS256_JSON, REALM_ACCESS_CLAIMS))
}

// The claims of `realm_access`, signed with a different secret.
pub const REALM_ACCESS_OTHER_SECRET: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJhY2NvdW50IiwiY2xpZW50X2lkIjoiZml4dHVyZS1jbGllbnQiLCJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwiaWF0IjoxNzY3MjI1NjAwLCJpc3MiOiJodHRwOi8vbG9jYWxob3N0OjgwODAvcmVhbG1zL215cmVhbG0iLCJwcmVmZXJyZWRfdXNlcm5hbWUiOiJmaXh0dXJlLXVzZXIiLCJzY29wZSI6Im9wZW5pZCBwcm9maWxlIGVtYWlsIiwic2Vzc2lvbl9zdGF0ZSI6IjNmMWEyYjRjLTVkNmUtNGY3MC04YTliLTBjMWQyZTNmNGE1YiIsInN1YiI6IjBiMGU3YTVjLTRjMWQtNGE3ZS05ZDQzLTVmNmYzYTBmMmIxMSIsInR5cCI6IkJlYXJlciJ9.wKzTkAiY1ScnenboEHqxC5JO7s9ZQ9XeUkuYo6xhDhw";

// The claims of `realm_access`, signed with HS384 and the realm secret.
pub fn realm_access_hs384() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || realm_hs384(HS384_JSON, REALM_ACCESS_CLAIMS))
}

// The claims of `realm_access` under the header {"typ":"JWT","alg":"none"}, with
// an empty signature part.
pub const REALM_ACCESS_ALG_NONE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.eyJhdWQiOiJhY2NvdW50IiwiY2xpZW50X2lkIjoiZml4dHVyZS1jbGllbnQiLCJlbWFpbCI6ImZpeHR1cmUtdXNlckBleGFtcGxlLmNvbSIsImV4cCI6NDEwMjQ0NDgwMCwiaWF0IjoxNzY3MjI1NjAwLCJpc3MiOiJodHRwOi8vbG9jYWxob3N0OjgwODAvcmVhbG1zL215cmVhbG0iLCJwcmVmZXJyZWRfdXNlcm5hbWUiOiJmaXh0dXJlLXVzZXIiLCJzY29wZSI6Im9wZW5pZCBwcm9maWxlIGVtYWlsIiwic2Vzc2lvbl9zdGF0ZSI6IjNmMWEyYjRjLTVkNmUtNGY3MC04YTliLTBjMWQyZTNmNGE1YiIsInN1YiI6IjBiMGU3YTVjLTRjMWQtNGE3ZS05ZDQzLTVmNmYzYTBmMmIxMSIsInR5cCI6IkJlYXJlciJ9.";

// Header and signature of `realm_access` around claims with another `sub`.
pub fn realm_access_claims_changed() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || {
        let signature = realm_access().rsplit('.').next().expect("a signature part");
        let message = message(HS256_JSON, REALM_ACCESS_CLAIMS_CHANGED_CLAIMS);
        format!("{message}.{signature}")
    })
}

// From here on every realm token is signed with the realm secret.
// `realm_access` with `exp` 1000000000.
pub fn realm_access_expired() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || {
        realm_hs256(HS256_JSON, REALM_ACCESS_EXPIRED_CLAIMS)
    })
}

// `realm_access` with "aud":"someone-else".
pub fn realm_access_other_audience() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || {
        realm_hs256(HS256_JSON, REALM_ACCESS_OTHER_AUDIENCE_CLAIMS)
    })
}

// `realm_access` with "iss":"https://other-issuer.example.net".
pub fn realm_access_other_issuer() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || {
        realm_hs256(HS256_JSON, REALM_ACCESS_OTHER_ISSUER_CLAIMS)
    })
}

// The claims of `realm_access` under the header {"typ":"JWT","alg":"HS256","ver":1}.
pub fn realm_access_header_extra_number() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || realm_hs256(HS256_VER_JSON, REALM_ACCESS_CLAIMS))
}

// header: {"typ":"JWT","alg":"HS256"}
// claims: `REALM_REFRESH_CLAIMS`
pub fn realm_refresh() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || realm_hs256(HS256_JSON, REALM_REFRESH_CLAIMS))
}

// The claims of `realm_refresh`, signed with a different secret.
pub const REALM_REFRESH_OTHER_SECRET: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDAsImlhdCI6MTc2NzIyNTYwMCwiaXNzIjoiaHR0cDovL2xvY2FsaG9zdDo4MDgwL3JlYWxtcy9teXJlYWxtIiwic2NvcGUiOiJvcGVuaWQgcHJvZmlsZSBlbWFpbCIsInNlc3Npb25fc3RhdGUiOiIzZjFhMmI0Yy01ZDZlLTRmNzAtOGE5Yi0wYzFkMmUzZjRhNWIiLCJzdWIiOiIwYjBlN2E1Yy00YzFkLTRhN2UtOWQ0My01ZjZmM2EwZjJiMTEiLCJ0eXAiOiJSZWZyZXNoIn0.IDSwRCBc8sl-BF-1AOK-_Ph8cJeDIoXCqVM9L_ZtxiQ";

// `realm_refresh` with `exp` 1000000000.
pub fn realm_refresh_expired() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || {
        realm_hs256(HS256_JSON, REALM_REFRESH_EXPIRED_CLAIMS)
    })
}

// The claims of `realm_refresh` under the header {"typ":"JWT","alg":"HS256","ver":1}.
pub fn realm_refresh_header_extra_number() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    once(&TOKEN, || realm_hs256(HS256_VER_JSON, REALM_REFRESH_CLAIMS))
}

// ── Provider tokens: RS256, verified with keys from a JWKS document ───────────

// Modulus of test key A (2048 bits); the exponent of every RSA test key is `AQAB`.
pub const RSA_A_N: &str = "zLmIfN9I_ay8TRZQ89lrnf8BccHXu8YfZ4lxZ4gqLiq1lnbs0iWU44_UcfS8Dl4zyp9pNs9OFK9TYH4uHGYFXP2JzLoObw_RDjlEpb82TP2JrTMXhtWuWYOXyx9fca-foSlDP3Y0Fy-xkK_k52oj0yCLDMghMMUVjYst2d40_Mh0E0Rm-O8X5rxkvnlnKm9PmvujJhBGpEJno62TAh8_qH4moxY5uloquqJNxHZ2JLjhohkzsf3Eu7DGL-02axsVMS4sQrO1M1_294AHXE8sKK6UCzoSa3BMnz6kXqxH4WdA8gmTaCoSjoVFYxtU0zr2URqOaj5iSLdYeVQ-78AJPQ";

// Modulus of test key B (2048 bits).
pub const RSA_B_N: &str = "qt20hdTbZzmnytFaekBDXg-_WdvHQGSf0ZQFOp2KOPj0hyeXsU8iIoEVaRIHGNxajA-m81mvGILtE7q1DOAB9qLny8-JOtbG7St41vYRTQbvTTEJzZECvj-ceUvuoEAH_5TJPnbUrPtZLNS3HMxaJawCMZuTe0IJt3We0W-WZZJB-boSbolgV9NuXrvpqbXNs4hxVfMcDWx_n-jp36FfXcfONGiALR0rAK3-LQv2zZsZ_HEeZ88d0PmNlwYEzAPYKwItoUTa4W-tw4pzHjPXocc4NPZEJRfmwgbnddbraHziMZq4XWZUv-gzrgUck9PPBgcr11XBUkwIHhyL22voLQ";

// Modulus of a 1024-bit test key.
pub const RSA_SHORT_N: &str = "s6jM7-dKB-EFIMJ1AfFdvf9MEGBy8Uxo4inNrdkazV2fN3fNc8Y6qUVkynazy0b8TrkpBDppqCV5y-iWqF_60I-Vbxn0m0MlhFIwN5YOtnD7_lURSCQB6LEPydAa0QGwfPDK8bWCRaqoMQt201SU1Bg6ruvfV4Cwru0OxjVZoOc";

// A P-256 test key, for documents that also list keys of other types.
pub const P256_A_X: &str = "pidUqAiFpZYpXjOrCT3v7sOBnryiX8QTIw2sRYVqYcg";

pub const P256_A_Y: &str = "rGZhjZS91JBkjGY2WrMp1sQ9uB4e88W_h-zFUrf3D4I";

// Signed with test key A.
// header: {"typ":"JWT","alg":"RS256","kid":"fixture-rsa-a"}
// claims: {"aud":"cave-runtime-fixture","cave_uid":"550e8400-e29b-41d4-a716-446655440000","email":"fixture-user@example.com","env":"test","exp":4102444800,"groups":["platform-admin"],"iss":"https://idp.example.com/oauth2/default","sub":"00u-fixture-user","tenant_id":"tenant-a"}
pub const PROVIDER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiIsImtpZCI6ImZpeHR1cmUtcnNhLWEifQ.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.mA0ryrdMhJLsgC4d6tQ5dWQ-c3wHw-rAPsy-xiP9tNpDKSuhOFekLVTZvc8HovrsX4_QwMAdpQcvfBxQzZpJV7Jx1_ylsedHjlnVuunaRZz5a2aBhCl55f88sXvrJjDG3O-Y6__SLeTQ2J8RAlGhl3JQ5ELDHgQcxTdV9HmsXgbP4u-u7FPE38MiGh_Megp61SuNTVQlSo_p_WAWdcUC_GpuJJX_yJZbhdY8DRBV4Jxx9ipPQ7_0VRZeZEoYPVOyBgiZbJzh2z-lkvEGGTynAROeTTbIQn2nMdkV_x2TFSGP41QdbR_VKvX1Hraku1agmxK0er_KDVkJAtsVuWFcNQ";

// The claims of `PROVIDER` under the header {"typ":"JWT","alg":"RS256"}, signed
// with test key A.
pub const PROVIDER_NO_KID: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.PubgG24pANEDffNk3U9M-02R6hEa70uCLT_DqFl4U6p-Wt46ztsTTYc_ahmcGJUVc3jwxD13DsGtFbcYWit2D-8c8SbDh3hJ6lDFqSBAPNbpvJX0MWdzkmk28PqxWg6Xf3cIa1QTTlWfOvJNaMUWaxudmuMAKmxcfKew2PPvBOrEPh1eVhOYMQDLE0S7668WnlAEBVuhPm0xvRUlQWjbJie7L1bQcNnd392vr1B3XM7AvMlfTfWZ87ZvaGON6LkM67mCmf9Nw98mVTwpqNUymQL6tAnfo8_TN58nEcz5T8_5E2nKwjqoAW-lG-pW28xVmTYpzXBl4sgVXAfy9vRPVg";

// The claims of `PROVIDER`, signed with test key B.
pub const PROVIDER_KEY_B: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.BcfKiB62MW7GhMPhFM4QVPnFafbbfZOb_urhs_ohlJ-tmFJo4Ny0sg39lt3dLBMJj0tmDR8QjNKdliikFVJHyEraAviwJ2rv7DGZoVakSwKXNs0nNo-LJt8qDvZzMpREGYzvvJBXDyhGDIRpu6rBySrdEDRpuCIaFCAYAj6AIdplaDhYWigbpA7ZkPyA0tIjU-BX1g_0ZhTdhnpaWCCeTG8yuLSj5wo1ttnNaXvpicr11sNY9RKmgeyZS3uh8tFuuGUzmVnXBj0YCXQeK5Dg2IMWlVP_BT01huSFt_a8LApIuqGALezWqf_OUD1EXtNt-2TP12hq7k1IqKQQkzum5w";

// The claims of `PROVIDER`, signed with the 1024-bit test key (with the openssl
// command line).
pub const PROVIDER_SHORT_KEY: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.CZaxEsBnAtJVhHzeIigUzp1Igw57mCZ3lkmpi-SZ15AJ18AmjHqg_J5eFIZ_bTruoXebj8XPAKnyZhk5Xb0PhkvyIkXL045jBtIyyi3dkAPR4pJGk6MApI3EhFOnKluKvuKvz_POTMCSBXfg4L70dDwyYIz4FURigz67LoHyKZU";

// The claims of `PROVIDER`, signed with test key A and RS384.
pub const PROVIDER_RS384: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzM4NCJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.yoW36kjeHW2yDi_6IjyYEME0CePpAndTTHCchrjuBirotTHErBLErbbAEt4krTfJ4mBoV-CAq0xmrPpirbj7j4NjnmaCfk7Nkky3FA2QzRft-Iee8hgbRAFM7WW0wfRi8Qy8ycJ-EYoTvP7Az1IFYM3zVT-IDOppnKj8t-KR_ghcNZzbvobBuOlgsPY-6lsc3_m61RESQswbtITT77g3GXYWVJgilGsRtcPEnO1BwgSxq1MfJZePTpHjV8pI1IKtNHI0zdPm121koAHE0_Ol1d5BCFsQyiV6RRb_HXT0xH75U30kcWr5auZFiA6qduMhhuv_2lg1RG0JpAuvKEfwwg";

// The claims of `PROVIDER`, signed with HS256 and a secret.
pub const PROVIDER_HS256: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.rEGRMKORyjz46WiysGGaDnRmDM2mXVTxyfaXuJ0ARfU";

// The claims of `PROVIDER` under the header {"typ":"JWT","alg":"none"}, with an
// empty signature part.
pub const PROVIDER_ALG_NONE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.";

// Header and signature of `PROVIDER_NO_KID` around claims with another `sub`.
pub const PROVIDER_CLAIMS_CHANGED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiJzb21lb25lLWVsc2UiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYSJ9.PubgG24pANEDffNk3U9M-02R6hEa70uCLT_DqFl4U6p-Wt46ztsTTYc_ahmcGJUVc3jwxD13DsGtFbcYWit2D-8c8SbDh3hJ6lDFqSBAPNbpvJX0MWdzkmk28PqxWg6Xf3cIa1QTTlWfOvJNaMUWaxudmuMAKmxcfKew2PPvBOrEPh1eVhOYMQDLE0S7668WnlAEBVuhPm0xvRUlQWjbJie7L1bQcNnd392vr1B3XM7AvMlfTfWZ87ZvaGON6LkM67mCmf9Nw98mVTwpqNUymQL6tAnfo8_TN58nEcz5T8_5E2nKwjqoAW-lG-pW28xVmTYpzXBl4sgVXAfy9vRPVg";

// From here on every provider token is signed with test key A.
// `PROVIDER_NO_KID` with `exp` 1000000000.
pub const PROVIDER_EXPIRED: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjoxMDAwMDAwMDAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.qNBDmmdyoujeGRDjAX3ivLM_GGqUdROjICw_qP-BcyJ58igwnKS_d34r-XjswHeIIKYEJjDEhaUAHOGYIVMcffJMjv7QxtogigaedcpCRi1-LwrTgOQrJLTJbrDcR6PGug6T2OuLCawQZfBXl3FZIiWoURzhUFhRXlNsWc8LPVLxl6teknEHi4InjLunpSA0br2fXkmUiUPUwT3C7kD7W7BI52orDFj-DGktSsJ173A6OceqxggMm3ARLAmbFq-r2-EUuyHNnsWVwwhRgQwOSTDH7ekSdHH6nrn5zRtYGY_xUeAf7LXB0y0eY6gNKuiMZr3MCG-aWG_byyX7Kc-dbg";

// `PROVIDER_NO_KID` with "exp":"4102444800".
pub const PROVIDER_EXP_TEXT: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjoiNDEwMjQ0NDgwMCIsImdyb3VwcyI6WyJwbGF0Zm9ybS1hZG1pbiJdLCJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlLmNvbS9vYXV0aDIvZGVmYXVsdCIsInN1YiI6IjAwdS1maXh0dXJlLXVzZXIiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYSJ9.Hx9bMuIF2ShHztE_RmUDHOcBNA3xpzsjJ8dVjGY-eAM1LMB-mk169dLvdSjUiGFECzT_E13SCzktEoM44ZvGcW-kDwjMi7hK8FIHmyUlwgvJMnoIdMsREBmwp1QdS-KRedTttYl2SO0ULWrzsx82dth19QXCp7uZfkjBoN3B1QBY_cgDf1n4owYj3oOfilNEBgJyt6AZTKAX9pT3eKOZ0DNlNY2_ghSsX_8eAHkJP0N9mRYJkybzX5J9wwI-8_ZPiU9ya9cX0o3RG7TmzLDthS0R2IFeyxu3ZOzjfcvKHblIagSG3cqFB9oxE5FHyoeRpvbEh8bmGETNTmv__eJjEQ";

// `PROVIDER_NO_KID` with "aud":"someone-else".
pub const PROVIDER_OTHER_AUDIENCE: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJzb21lb25lLWVsc2UiLCJjYXZlX3VpZCI6IjU1MGU4NDAwLWUyOWItNDFkNC1hNzE2LTQ0NjY1NTQ0MDAwMCIsImVtYWlsIjoiZml4dHVyZS11c2VyQGV4YW1wbGUuY29tIiwiZW52IjoidGVzdCIsImV4cCI6NDEwMjQ0NDgwMCwiZ3JvdXBzIjpbInBsYXRmb3JtLWFkbWluIl0sImlzcyI6Imh0dHBzOi8vaWRwLmV4YW1wbGUuY29tL29hdXRoMi9kZWZhdWx0Iiwic3ViIjoiMDB1LWZpeHR1cmUtdXNlciIsInRlbmFudF9pZCI6InRlbmFudC1hIn0.lBD-HOjmZLd3bHDvMVe7IFyMXSvmQLRIv0cKk7iJWIqNZKcrea9LklSsrMCYhK-vuDyDoEDPcr3jqv5T9DMsAu1_4n-DRw8q6TuEq7BR7Gu6eX4ZVOe8gYFXypQlrr8TEfp6U4ikelysfFGDZr5a8GGbubNWm-XEVU_ccXjr9NVGOT4Xv6NQo8X5R7YS3O-Xkmeynar0emmnGcoMQ1-JfMBLTHUS2yRWOzZRd5n1iohUuA3ALKpKMhWzSH6HH6__6hGTlfB9NNtPePSvIL8ts50bMTuCTTqFFQ3vMZGyVwOn61IxK_fR1F2Dk_P4ZQs46etV3bYdQa47wr_c9XbxlA";

// `PROVIDER_NO_KID` with "iss":"https://other-issuer.example.net".
pub const PROVIDER_OTHER_ISSUER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9vdGhlci1pc3N1ZXIuZXhhbXBsZS5uZXQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.ompxWqM0l3hBxwSZtDgIGPaquEA3PtN3FcI40spBYlIrQQdk87naSpDs5HTP4cLp8Yj9i9kuPdMynpmH1arWlZJ-SMlWUPCsdv0JMYEN9xAQ0DYGoZjiuonJLfdWDnPTwVEjxUrh91BfHF3fbss1UcPM5tem6xGQlzVKp8RNzO9Q-O-LCUURMBkM-35_zhgSm-Xgn2jfCpvJ-x3DBCPosnopuQfGElqoaJbsfY-yIvNBsOq2SIIdf0fPoF-fxcg_M_rcc4DZ32vmU9HOaiXAMvXwcoFeFqpoiJth1QY32o0EPTE8AjnSIIzuLmAYT42qvj3fE2rttw5l6ECi9trPww";

// The claims of `PROVIDER` under the header {"typ":"JWT","alg":"RS256","ver":1}.
pub const PROVIDER_HEADER_EXTRA_NUMBER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiIsInZlciI6MX0.eyJhdWQiOiJjYXZlLXJ1bnRpbWUtZml4dHVyZSIsImNhdmVfdWlkIjoiNTUwZTg0MDAtZTI5Yi00MWQ0LWE3MTYtNDQ2NjU1NDQwMDAwIiwiZW1haWwiOiJmaXh0dXJlLXVzZXJAZXhhbXBsZS5jb20iLCJlbnYiOiJ0ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwLCJncm91cHMiOlsicGxhdGZvcm0tYWRtaW4iXSwiaXNzIjoiaHR0cHM6Ly9pZHAuZXhhbXBsZS5jb20vb2F1dGgyL2RlZmF1bHQiLCJzdWIiOiIwMHUtZml4dHVyZS11c2VyIiwidGVuYW50X2lkIjoidGVuYW50LWEifQ.lpKJZf2yMP5W3fXsJ40a27emum0VbD2s9lUFtq9C4q5sg24uDlrGM8ZN1kJHRsxXbjIBGT2PnDfM-eJucGcM_rPdVUaTQauhKzLOLn3Au0_pUT4z1aAe6Dz5bUP2EUI6Xa_pi-uosrNMkJEHDxxH9yHdRTzfRy6-PMj91Zl-0YfyZrLLxyJpyln6lHkAZscBsPXc5_rj6TRjn_8Pf6pfDgWZs1zT_uUBtGsC8w7EZHJHdTkJwj9TkGiP4-Cj5qhiCN4pgUrTJsAY4ZRiWN8YqH4nmN83g2r88iZRyVZmZM5N6q9IUNG_OTap6FPard60PU0AyKEv7aWP8isQZ1YnDQ";
