// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who is signed in, for the badge on the pages, and whether this is developer
//! mode. The sign-in itself is in `crate::sign_in::portal`.

use anyhow::ensure;
use axum::{Json, Router, routing::get};
use cave_auth::jwt_middleware::JwtClaims;
use serde_json::{Value, json};

/// Whether `CAVE_DEV_MODE` asks for developer mode, in a program that has it.
pub fn dev_mode_enabled() -> bool {
    cfg!(feature = "developer-mode") && is_asked_for()
}

fn is_asked_for() -> bool {
    std::env::var("CAVE_DEV_MODE")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
}

/// The same, for the start of the server. It ends if developer mode is asked
/// for and not there: whoever has set it expects something else.
pub fn dev_mode() -> anyhow::Result<bool> {
    ensure!(
        dev_mode_enabled() || !is_asked_for(),
        "CAVE_DEV_MODE: this program is built without developer mode; \
         `cargo build --features developer-mode` makes one with it"
    );
    Ok(dev_mode_enabled())
}

/// GET /api/auth/whoami — friendly current-user JSON.
async fn whoami(claims: JwtClaims) -> Json<Value> {
    Json(json!({
        "authenticated": true,
        "sub": claims.sub,
        "email": claims.email,
        "roles": claims.roles,
        "exp": claims.exp,
    }))
}

pub fn router() -> Router {
    Router::new().route("/api/auth/whoami", get(whoami))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front_door::{Settings, before};
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode, header};
    use cave_auth::signing_key;
    use std::sync::Once;
    use tower::ServiceExt;

    /// The answer of `GET /api/auth/whoami` to a request with `token`, or
    /// without one.
    async fn whoami_with(token: Option<&str>) -> (StatusCode, Value) {
        static SET: Once = Once::new();
        // SAFETY: it is written once, and always before it is read: nothing
        // else in these tests has to do with this variable.
        SET.call_once(|| unsafe { std::env::set_var("CAVE_JWT_SECRET", STORED_SECRET) });
        let (key, _) = signing_key::load(None).unwrap();
        let settings = Settings::for_tests(key);
        let mut request = Request::builder()
            .uri("/api/auth/whoami")
            .header(header::HOST, "127.0.0.1:8080");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request.body(Body::empty()).unwrap();
        let answer = before(router(), settings, &crate::metrics::Parts::new().http)
            .oneshot(request)
            .await
            .unwrap();
        let status = answer.status();
        let body = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn whoami_unauthenticated() {
        assert_eq!(whoami_with(None).await.0, StatusCode::UNAUTHORIZED);
    }

    // ── Stored session tokens ────────────────────────────────────────────────
    //
    // Test-only: the secret was generated for these tests and is used nowhere
    // else; the portal has no built-in secret and takes its own from
    // `CAVE_JWT_SECRET`. The tokens were produced once, with `jsonwebtoken`
    // 9.3.1, and are never regenerated, so each test below states what
    // `whoami` does with one fixed input. They are kept in a fixture file
    // under `tests/`, one per line, and not in this source file; what each
    // of them carries is written out in
    // `stored_tokens_carry_the_documented_headers_and_claims`. `exp`
    // 4102444800 is 2100-01-01T00:00:00Z and 1000000000 is
    // 2001-09-09T01:46:40Z.

    /// The secret the stored tokens were signed with (`STORED_OTHER_SECRET`
    /// with a different one).
    const STORED_SECRET: &str = "cave-portal-fixture-hs256-secret-test-only";

    /// `<name> <token>` per line; lines that start with `#` are comments.
    const STORED_TOKENS: &str = include_str!("../../tests/fixtures/portal_session_tokens.txt");

    /// The stored token called `name`.
    fn stored(name: &str) -> &'static str {
        STORED_TOKENS
            .lines()
            .filter(|line| !line.starts_with('#'))
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("no stored token is called {name}"))
    }

    /// What the fixture file holds: the header and the claims of every
    /// stored token, and how their signature parts relate to each other.
    #[test]
    fn stored_tokens_carry_the_documented_headers_and_claims() {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;

        const HS256: &str = r#"{"typ":"JWT","alg":"HS256"}"#;
        const CLAIMS: &str = concat!(
            r#"{"email":"fixture-admin@example.com","exp":4102444800,"#,
            r#""roles":["platform_admin"],"sub":"fixture-admin@example.com"}"#,
        );
        let documented = [
            ("STORED", HS256, CLAIMS),
            // The claims of `STORED`, signed with a different secret.
            ("STORED_OTHER_SECRET", HS256, CLAIMS),
            // The claims of `STORED`, signed with HS384 and `STORED_SECRET`.
            ("STORED_HS384", r#"{"typ":"JWT","alg":"HS384"}"#, CLAIMS),
            // The claims of `STORED` with an empty signature part.
            ("STORED_ALG_NONE", r#"{"typ":"JWT","alg":"none"}"#, CLAIMS),
            // Header and signature of `STORED` around claims with another
            // `sub`.
            (
                "STORED_CLAIMS_CHANGED",
                HS256,
                concat!(
                    r#"{"email":"fixture-admin@example.com","exp":4102444800,"#,
                    r#""roles":["platform_admin"],"sub":"someone-else"}"#,
                ),
            ),
            // From here on signed with `STORED_SECRET`.
            (
                "STORED_EXPIRED",
                HS256,
                concat!(
                    r#"{"email":"fixture-admin@example.com","exp":1000000000,"#,
                    r#""roles":["platform_admin"],"sub":"fixture-admin@example.com"}"#,
                ),
            ),
            (
                "STORED_NO_EXP",
                HS256,
                concat!(
                    r#"{"email":"fixture-admin@example.com","#,
                    r#""roles":["platform_admin"],"sub":"fixture-admin@example.com"}"#,
                ),
            ),
            (
                "STORED_AUD_TEXT",
                HS256,
                concat!(
                    r#"{"aud":"someone-else","email":"fixture-admin@example.com","exp":4102444800,"#,
                    r#""roles":["platform_admin"],"sub":"fixture-admin@example.com"}"#,
                ),
            ),
            (
                "STORED_AUD_EMPTY_LIST",
                HS256,
                concat!(
                    r#"{"aud":[],"email":"fixture-admin@example.com","exp":4102444800,"#,
                    r#""roles":["platform_admin"],"sub":"fixture-admin@example.com"}"#,
                ),
            ),
            (
                "STORED_HEADER_EXTRA_NUMBER",
                r#"{"typ":"JWT","alg":"HS256","ver":1}"#,
                CLAIMS,
            ),
            (
                "STORED_HEADER_EXTRA_TEXT",
                r#"{"typ":"JWT","alg":"HS256","ver":"1"}"#,
                CLAIMS,
            ),
        ];

        let text = |part: &str| {
            let bytes = URL_SAFE_NO_PAD.decode(part).expect("base64url");
            String::from_utf8(bytes).expect("UTF-8")
        };
        for (name, header, claims) in documented {
            let parts: Vec<&str> = stored(name).split('.').collect();
            assert_eq!(parts.len(), 3, "{name}");
            assert_eq!(text(parts[0]), header, "{name}");
            assert_eq!(text(parts[1]), claims, "{name}");
        }
        // The fixture file holds these tokens and no others.
        let lines = STORED_TOKENS
            .lines()
            .filter(|line| !line.starts_with('#'))
            .count();
        assert_eq!(lines, documented.len());

        let signature = |name: &str| stored(name).rsplit('.').next().expect("a signature part");
        assert_eq!(signature("STORED_ALG_NONE"), "");
        assert_eq!(signature("STORED_CLAIMS_CHANGED"), signature("STORED"));
        assert_ne!(signature("STORED_OTHER_SECRET"), signature("STORED"));
        // An HS256 signature is 32 bytes (43 characters), an HS384 one 48
        // bytes (64 characters).
        assert_eq!(signature("STORED").len(), 43);
        assert_eq!(signature("STORED_HS384").len(), 64);
    }

    #[tokio::test]
    async fn whoami_reads_a_stored_session_token() {
        assert_eq!(
            whoami_with(Some(stored("STORED"))).await,
            (
                StatusCode::OK,
                json!({
                        "authenticated": true,
                        "sub": "fixture-admin@example.com",
                        "email": "fixture-admin@example.com",
                        "roles": ["platform_admin"],
                        "exp": 4_102_444_800_i64,
                })
            )
        );
    }

    #[tokio::test]
    async fn whoami_is_unauthenticated_for_tokens_it_does_not_accept() {
        let refused = [
            stored("STORED_OTHER_SECRET"),
            stored("STORED_CLAIMS_CHANGED"),
            stored("STORED_HS384"),
            stored("STORED_ALG_NONE"),
            stored("STORED_EXPIRED"),
            stored("STORED_NO_EXP"),
            // No audience is configured, so a token that is addressed
            // to one is not for the portal.
            stored("STORED_AUD_TEXT"),
            stored("STORED_AUD_EMPTY_LIST"),
            "not-a-token",
        ];
        for token in refused {
            let (status, _) = whoami_with(Some(token)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{token}");
        }
    }

    /// A header parameter outside RFC 7515 is accepted when its value is
    /// text. With a value of any other JSON type the header is not read.
    #[tokio::test]
    async fn whoami_unknown_header_parameters_have_to_be_text() {
        let (status, who) = whoami_with(Some(stored("STORED_HEADER_EXTRA_TEXT"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(who["sub"], json!("fixture-admin@example.com"));
        let (status, _) = whoami_with(Some(stored("STORED_HEADER_EXTRA_NUMBER"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}
