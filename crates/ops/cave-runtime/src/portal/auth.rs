// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Persona authentication flow for the portal.
//!
//! Browser flow:
//!  - GET  /login                    → HTML form (always public)
//!    The people are those of the server (`crate::sign_in`); in developer mode
//!    they are the two below, and nobody else.
//!  - POST /api/auth/login           → form-encoded {username, password}
//!                                     issues JWT, sets HttpOnly cookie,
//!                                     303 redirects to /
//!  - POST /api/auth/logout          → ends the session at the server, clears
//!                                     cookie, 303 redirects to /login
//!
//! Two personas in dev mode (CAVE_DEV_MODE=true):
//!   * `admin@platform`   → role `platform_admin` (sees everything, all tenants)
//!   * `admin@tenant1`    → role `tenant_admin`   (scoped to tenant `tenant1`)
//!
//! Those two have no session at the server: the token is good until it ends,
//! also after they have signed out.

use crate::front_door::Page;
use crate::sign_in::{Address, Refused, SignIn};
use axum::{
    Extension, Json, Router,
    extract::{Form, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::people::{Holder, Kind};
use cave_auth::signing_key::{self, SigningKeyError};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const SESSION_COOKIE: &str = "cave_session";
const SESSION_TTL_SECS: i64 = 8 * 60 * 60;

static LOGIN_HTML: &str = include_str!("templates/login.html");

#[derive(Debug, Deserialize)]
pub struct LoginForm {
    pub username: String,
    pub password: String,
}

/// Dev-mode user table. Without `CAVE_DEV_MODE` it is of no use to anybody.
#[derive(Debug, Clone, Serialize)]
pub struct DevUser {
    pub username: &'static str,
    pub email: &'static str,
    pub password: &'static str,
    pub roles: &'static [&'static str],
    pub tenant: &'static str,
}

pub const DEV_USERS: &[DevUser] = &[
    DevUser {
        username: "admin@platform",
        email: "admin@platform.cave",
        password: "admin",
        roles: &["platform_admin"],
        tenant: "*",
    },
    DevUser {
        username: "admin@tenant1",
        email: "admin@tenant1.cave",
        password: "admin",
        roles: &["tenant_admin"],
        tenant: "tenant1",
    },
];

pub fn dev_mode_enabled() -> bool {
    std::env::var("CAVE_DEV_MODE")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
}

/// Login form handler — always public. What is between the two marks is for
/// developer mode.
pub async fn login_page() -> Html<String> {
    Html(login_html())
}

fn login_html() -> String {
    if dev_mode_enabled() {
        return LOGIN_HTML.into();
    }
    let before = LOGIN_HTML.split_once("<!-- developer mode -->");
    let after = LOGIN_HTML.split_once("<!-- /developer mode -->");
    let (Some((before, _)), Some((_, after))) = (before, after) else {
        return LOGIN_HTML.into();
    };
    let page = format!("{before}{after}");
    page.replacen("<details>", "<details open>", 1)
}

/// POST /api/auth/login — form-encoded {username, password}.
/// Begins a session, sets the cookie, redirects to `/`.
pub async fn do_login(
    State(server): State<Arc<SignIn>>,
    from: Address,
    uri: Uri,
    headers: HeaderMap,
    Form(body): Form<LoginForm>,
) -> Response {
    let token = match dev_mode_enabled() {
        true => dev_login(&body),
        false => login(&server, &body, from).await,
    };
    let token = match token {
        Ok(token) => token,
        Err(refused) => return not_signed_in(refused, &headers),
    };
    let https = server.is_over_https(&uri, &headers);
    let mut resp = Redirect::to("/").into_response();
    let cookie = cookie(&token, SESSION_TTL_SECS, https);
    resp.headers_mut().insert(header::SET_COOKIE, cookie);
    resp
}

/// The script of the page reads the answer. A browser that has sent the form
/// itself shows it, so it gets the page again with the reason on it.
fn not_signed_in(refused: Refused, headers: &HeaderMap) -> Response {
    let accepts = headers.get(header::ACCEPT).and_then(|a| a.to_str().ok());
    let text = refused.text();
    let mut answer = refused.into_response();
    if !accepts.is_some_and(|accepts| accepts.contains("text/html")) {
        return answer;
    }
    // The reason is one of the server's own sentences.
    let page = login_html()
        .replacen(
            r#"class="error" id="err""#,
            r#"class="error show" id="err""#,
            1,
        )
        .replacen(
            r#"<span id="err-msg">…"#,
            &format!(r#"<span id="err-msg">{text}"#),
            1,
        );
    *answer.body_mut() = page.into();
    let headers = answer.headers_mut();
    headers.remove(header::CONTENT_LENGTH);
    let html = HeaderValue::from_static("text/html; charset=utf-8");
    headers.insert(header::CONTENT_TYPE, html);
    answer.extensions_mut().insert(Page);
    answer
}

/// The token of a new session.
async fn login(server: &SignIn, form: &LoginForm, from: Address) -> Result<String, Refused> {
    let signed_in = server.check(&form.username, &form.password, from).await?;
    let lifetime = Duration::from_secs(SESSION_TTL_SECS as u64);
    let session = server
        .begin(&signed_in, Kind::Portal, lifetime, from)
        .await?;
    server.gate.token(&session).map_err(not_issued)
}

fn dev_login(form: &LoginForm) -> Result<String, Refused> {
    let user = dev_user(&form.username, &form.password).ok_or(Refused::Wrong)?;
    issue_jwt_for(user).map_err(not_issued)
}

fn not_issued(error: SigningKeyError) -> Refused {
    tracing::error!(%error, "no session issued");
    Refused::Failed
}

/// The cookie with a session, or without one to take it away. No script reads
/// it, no page of another site sends a form with it, and with `https` it never
/// goes out without.
fn cookie(token: &str, seconds: i64, https: bool) -> HeaderValue {
    let secure = if https { "; Secure" } else { "" };
    let cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}"
    );
    HeaderValue::from_str(&cookie).expect("cookie ASCII")
}

/// POST /api/auth/logout — end the session, clear cookie + redirect /login.
pub async fn do_logout(
    State(server): State<Arc<SignIn>>,
    uri: Uri,
    headers: HeaderMap,
    mine: Option<Extension<Holder>>,
) -> Response {
    let session = mine.and_then(|Extension(holder)| holder.session);
    let mut resp = match (session, server.gate.people()) {
        (Some(session), Some(people)) => match people.end(session).await {
            Ok(()) => Redirect::to("/login").into_response(),
            Err(error) => {
                tracing::error!(%error, "a session goes on that somebody has ended");
                let error = "The server could not end the session, and it goes on until its time \
                             is over; the reason is in the log of the server";
                let status = StatusCode::INTERNAL_SERVER_ERROR;
                (status, Json(json!({ "error": error }))).into_response()
            }
        },
        _ => Redirect::to("/login").into_response(),
    };
    let https = server.is_over_https(&uri, &headers);
    resp.headers_mut()
        .insert(header::SET_COOKIE, cookie("", 0, https));
    resp
}

/// GET /api/auth/whoami — friendly current-user JSON.
///
/// It is for everybody, and says of somebody without a good token that they
/// are not signed in. The front door has put the claims into the request; the
/// token is read here only where there is none.
pub async fn whoami(
    State(server): State<Arc<SignIn>>,
    headers: HeaderMap,
    claims: Option<Extension<JwtClaims>>,
) -> Json<serde_json::Value> {
    let claims = claims.map(|Extension(claims)| claims);
    let claims = claims.or_else(|| {
        let token = read_session_token(&headers)?;
        server.gate.read(&token).ok().map(|who| who.claims)
    });
    Json(match claims {
        Some(c) => json!({
            "authenticated": true,
            "sub": c.sub,
            "email": c.email,
            "roles": c.roles,
            "exp": c.exp,
        }),
        None => json!({ "authenticated": false }),
    })
}

fn read_session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION) {
        if let Ok(s) = auth.to_str() {
            if let Some(t) = s.strip_prefix("Bearer ") {
                return Some(t.to_string());
            }
        }
    }
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for kv in raw.split(';') {
        let kv = kv.trim();
        if let Some(value) = kv.strip_prefix("cave_session=") {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn dev_user(name: &str, password: &str) -> Option<&'static DevUser> {
    let mut users = DEV_USERS.iter();
    users.find(|user| user.username == name && user.password == password)
}

/// What a session of the user with this name and this password says. There are
/// users in developer mode only.
pub fn dev_claims(name: &str, password: &str) -> Option<JwtClaims> {
    let user = dev_user(name, password).filter(|_| dev_mode_enabled());
    user.map(claims_of)
}

fn issue_jwt_for(user: &DevUser) -> Result<String, SigningKeyError> {
    signing_key::current()?.sign(&claims_of(user))
}

fn claims_of(user: &DevUser) -> JwtClaims {
    let exp = (Utc::now().timestamp() + SESSION_TTL_SECS) as usize;
    JwtClaims {
        sub: user.email.to_string(),
        email: user.email.to_string(),
        roles: user.roles.iter().map(|r| r.to_string()).collect(),
        // `*` is every tenant: the administrator of the platform.
        tenant_id: Some(user.tenant.to_string()).filter(|tenant| tenant != "*"),
        exp,
    }
}

pub fn router(sign_in: Arc<SignIn>) -> Router {
    Router::new()
        .route("/login", get(login_page))
        .route("/api/auth/login", post(do_login))
        .route("/api/auth/logout", post(do_logout))
        .route("/api/auth/whoami", get(whoami))
        .with_state(sign_in)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use tower::ServiceExt;

    /// The routes of a server that has no people, with the key that is in the
    /// environment.
    fn router() -> Router {
        let key = signing_key::current().unwrap_or_else(|_| {
            let folder = tempfile::tempdir().unwrap();
            signing_key::in_folder(folder.path()).unwrap().0
        });
        super::router(Arc::new(SignIn::new(key, None, Default::default())))
    }

    /// All tests in this module mutate process-wide CAVE_DEV_MODE and need to
    /// observe their own value across an async oneshot. cargo test's
    /// default multi-thread runner races those writes, so each test takes
    /// this lock for its whole body. Held across `.await` because the env
    /// var is read inside the handler, not just at setup time.
    fn env_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn set_env() {
        // SAFETY: callers hold env_lock() for the rest of the test, so no
        // other test in this module reads/writes CAVE_DEV_MODE concurrently.
        unsafe {
            std::env::set_var("CAVE_JWT_SECRET", "test-secret");
            std::env::set_var("CAVE_DEV_MODE", "true");
        }
    }

    #[tokio::test]
    async fn login_page_is_public_html() {
        let _g = env_lock();
        set_env();
        let app = router();
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/login")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("CAVE"));
        assert!(body.contains("Sign in"));
        assert!(body.contains("admin@platform"));
    }

    #[tokio::test]
    async fn login_sets_cookie_and_jwt_decodes() {
        let _g = env_lock();
        set_env();
        let app = router();
        let body = "username=admin%40platform&password=admin";
        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/login")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::SEE_OTHER,
            "expected 303 redirect"
        );
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("Set-Cookie header missing")
            .to_str()
            .unwrap();
        assert!(cookie.starts_with("cave_session="), "cookie: {cookie}");
        assert!(cookie.contains("HttpOnly"));

        let token = cookie
            .trim_start_matches("cave_session=")
            .split(';')
            .next()
            .unwrap();
        let key = DecodingKey::from_secret(b"test-secret");
        let mut v = Validation::new(Algorithm::HS256);
        v.required_spec_claims.clear();
        let data = decode::<JwtClaims>(token, &key, &v).expect("token decodes");
        assert_eq!(data.claims.email, "admin@platform.cave");
        assert!(data.claims.roles.contains(&"platform_admin".to_string()));
    }

    #[tokio::test]
    async fn login_rejects_bad_password() {
        let _g = env_lock();
        set_env();
        let app = router();
        let body = "username=admin%40platform&password=wrong";
        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/login")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    /// RFC 6265, section 4.1.2: where a browser sends it.
    #[test]
    fn the_cookie_is_secure_with_https() {
        let without = cookie("token", 60, false);
        assert_eq!(
            without,
            "cave_session=token; Path=/; HttpOnly; SameSite=Lax; Max-Age=60"
        );
        let with = cookie("", 0, true);
        assert_eq!(
            with,
            "cave_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure"
        );
    }

    #[tokio::test]
    async fn logout_clears_cookie() {
        let _g = env_lock();
        set_env();
        let app = router();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/logout")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        // A link or a picture on a page of somebody else signs nobody out.
        let link = Request::builder().uri("/api/auth/logout");
        let link = link.body(axum::body::Body::empty()).unwrap();
        let link = app.oneshot(link).await.unwrap();
        assert_eq!(link.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert!(link.headers().get(header::SET_COOKIE).is_none());
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cookie.contains("Max-Age=0"));
    }

    #[tokio::test]
    async fn login_disabled_when_not_dev_mode() {
        let _g = env_lock();
        // SAFETY: env_lock() above prevents sibling tests in this module
        // from observing or mutating CAVE_DEV_MODE while this test runs.
        unsafe {
            std::env::set_var("CAVE_JWT_SECRET", "test-secret");
            std::env::set_var("CAVE_DEV_MODE", "false");
        }
        let app = router();
        let body = "username=admin%40platform&password=admin";
        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/login")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let txt = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(txt.contains("Dev login disabled"));
    }

    #[tokio::test]
    async fn whoami_unauthenticated() {
        let app = router();
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/whoami")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["authenticated"], serde_json::Value::Bool(false));
    }

    #[tokio::test]
    async fn whoami_decodes_session_cookie_directly() {
        let _g = env_lock();
        set_env();
        let app = router();
        // Issue a real JWT for admin@platform via the dev path.
        let token = issue_jwt_for(&DEV_USERS[0]).expect("issue token");
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/whoami")
                    .header(header::COOKIE, format!("cave_session={token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["authenticated"], serde_json::Value::Bool(true));
        assert_eq!(v["email"], "admin@platform.cave");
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

    /// Runs `test` to completion with the secret of the stored tokens in
    /// the environment. The module's env lock is taken on the calling
    /// thread and held until `test` has finished.
    fn with_stored_env<F: std::future::Future>(test: F) -> F::Output {
        let _g = env_lock();
        // SAFETY: env_lock() is held until this function returns, so no
        // other test in this module reads or writes the two variables
        // concurrently.
        unsafe {
            std::env::set_var("CAVE_JWT_SECRET", STORED_SECRET);
            std::env::set_var("CAVE_DEV_MODE", "true");
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for one test")
            .block_on(test)
    }

    /// The answer of `GET /api/auth/whoami` to a request that carries
    /// `token` in the session cookie.
    async fn whoami_with_session(token: &str) -> serde_json::Value {
        let resp = router()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/whoami")
                    .header(header::COOKIE, format!("cave_session={token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn whoami_reads_a_stored_session_token() {
        with_stored_env(async {
            assert_eq!(
                whoami_with_session(stored("STORED")).await,
                json!({
                    "authenticated": true,
                    "sub": "fixture-admin@example.com",
                    "email": "fixture-admin@example.com",
                    "roles": ["platform_admin"],
                    "exp": 4_102_444_800_i64,
                })
            );
        });
    }

    #[test]
    fn whoami_reads_the_token_that_login_issues() {
        with_stored_env(async {
            let user = &DEV_USERS[0];
            let form = format!(
                "username={}&password={}",
                user.username.replace('@', "%40"),
                user.password
            );
            let before = Utc::now().timestamp();
            let resp = router()
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/auth/login")
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(axum::body::Body::from(form))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::SEE_OTHER);
            let cookie = resp
                .headers()
                .get(header::SET_COOKIE)
                .expect("Set-Cookie header missing")
                .to_str()
                .unwrap();
            let token = cookie
                .trim_start_matches("cave_session=")
                .split(';')
                .next()
                .unwrap();
            // `{"typ":"JWT","alg":"HS256"}`, as in every stored token.
            assert_eq!(
                token.split('.').next(),
                Some("eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9")
            );

            let v = whoami_with_session(token).await;
            assert_eq!(v["authenticated"], json!(true));
            assert_eq!(v["sub"], json!(user.email));
            assert_eq!(v["email"], json!(user.email));
            assert_eq!(v["roles"], json!(user.roles));
            let exp = v["exp"].as_i64().expect("exp is an integer");
            let ttl = SESSION_TTL_SECS;
            assert!((before + ttl..=before + ttl + 5).contains(&exp), "{exp}");
        });
    }

    #[test]
    fn whoami_is_unauthenticated_for_tokens_it_does_not_accept() {
        with_stored_env(async {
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
                assert_eq!(
                    whoami_with_session(token).await,
                    json!({ "authenticated": false }),
                    "{token}"
                );
            }
        });
    }

    /// A header parameter outside RFC 7515 is accepted when its value is
    /// text. With a value of any other JSON type the header is not read.
    #[test]
    fn whoami_unknown_header_parameters_have_to_be_text() {
        with_stored_env(async {
            let v = whoami_with_session(stored("STORED_HEADER_EXTRA_TEXT")).await;
            assert_eq!(v["authenticated"], json!(true));
            assert_eq!(v["sub"], json!("fixture-admin@example.com"));

            assert_eq!(
                whoami_with_session(stored("STORED_HEADER_EXTRA_NUMBER")).await,
                json!({ "authenticated": false })
            );
        });
    }
}
