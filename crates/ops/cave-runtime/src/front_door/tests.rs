// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

use super::routes::routes;
use super::table::{GROUPS, ONE_BY_ONE, decided, who_may_use};
use super::{Settings, before};
use crate::metrics::Parts;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose::STANDARD};
use cave_artifacts::harbor::Writer;
use cave_auth::access::Access::{self, Auditor, Reader, TenantReader};
use cave_auth::cookies::Cookies;
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::signing_key::{SigningKey, in_folder};
use chrono::Utc;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Once;
use tempfile::TempDir;
use tower::ServiceExt;

// ── The list of the routes ──────────────────────────────────────────────────

/// Every route the server has, what it does, and who may use it.
const LIST: &str = "tests/fixtures/routes.txt";

/// The values of GitHub's page about validating webhook deliveries.
const WEBHOOK_SECRET: &str = "It's a Secret to Everybody";
const WEBHOOK_BODY: &str = "Hello, World!";
const WEBHOOK_SIGNATURE: &str =
    "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

fn key() -> SigningKey {
    let folder = TempDir::new().unwrap();
    in_folder(folder.path()).unwrap().0
}

fn settings(key: &SigningKey, origins: &str) -> Settings {
    Settings::new(key.clone(), None, origins, WEBHOOK_SECRET.into()).unwrap()
}

async fn all_routes() -> BTreeSet<(String, String)> {
    let key = key();
    let (folder, settings) = (std::env::temp_dir(), settings(&key, ""));
    let local = crate::Local::default();
    let app = crate::modules(None, &folder, settings, &Parts::new(), &local).await;
    routes(&app.unwrap())
}

/// The method that a route is asked with; one that takes every method counts
/// for one that reads and one that writes.
fn methods(method: &str) -> Vec<Method> {
    match method {
        "ANY" => vec![Method::GET, Method::PUT],
        one => vec![one.parse().unwrap()],
    }
}

/// What a route does. A route runs something if its name says so.
fn does(method: &Method, path: &str, access: Access) -> &'static str {
    let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let runs = [
        "action",
        "apply",
        "attach",
        "checkpoint",
        "completions",
        "exec",
        "executions",
        "fs-backup",
        "gc",
        "kill",
        "mcp",
        "natural",
        "plan",
        "pull",
        "reconcile",
        "refresh",
        "restart",
        "restore",
        "restores",
        "rollback",
        "run",
        "runs",
        "scan",
        "schedule",
        "start",
        "stop",
        "stream",
        "sync",
        "trigger",
        "upgrade",
    ];
    match *method {
        Method::GET => "reads",
        Method::POST if runs.contains(&last) => "runs",
        // Who only reads may use it.
        _ if matches!(access, Reader | TenantReader | Auditor) => "reads",
        _ => "writes",
    }
}

/// The program that makes the list. A route nobody has decided about, or one
/// that is not in the list, ends it:
///
/// - say in `table.rs` who may use the route;
/// - run this test with `CAVE_WRITE_ROUTES=1`, and look at what has changed in
///   the list.
///
/// `tests/front_door` tries each line of it with requests to the program.
#[tokio::test]
async fn somebody_has_decided_about_every_route() {
    let mut list = String::new();
    let mut undecided = vec![];
    for (path, name) in all_routes().await {
        for method in methods(&name) {
            match decided(&method, &path) {
                Some(access) => {
                    let does = does(&method, &path, access);
                    list += &format!("{method} {path} | {does} | {access:?}\n");
                }
                None => undecided.push(format!("{method} {path}")),
            }
        }
    }
    // Developer mode has one more, which is in no release and not in the list.
    let of_developers = "POST /api/auth/token | writes | Everybody\n";
    let has_it = list.contains(of_developers);
    assert_eq!(has_it, cfg!(feature = "developer-mode"));
    let list = list.replace(of_developers, "");
    assert!(undecided.is_empty(), "say who may use: {undecided:#?}");
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(LIST);
    if std::env::var_os("CAVE_WRITE_ROUTES").is_some() {
        std::fs::write(&file, &list).unwrap();
    }
    let written = std::fs::read_to_string(&file).unwrap_or_default();
    let (is, was): (BTreeSet<_>, BTreeSet<_>) = (list.lines().collect(), written.lines().collect());
    let new: Vec<_> = is.difference(&was).collect();
    let gone: Vec<_> = was.difference(&is).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "{LIST} is not up to date: new {new:#?}, gone {gone:#?}"
    );
}

#[tokio::test]
async fn every_line_of_the_table_is_about_a_route() {
    let routes = all_routes().await;
    let only = |leave_out: &str| {
        // The routes that a line decides are those it changes something for.
        routes.iter().any(|(path, _)| {
            path == leave_out || path.starts_with(&format!("{}/", leave_out.trim_end_matches('/')))
        })
    };
    let groups = GROUPS.iter().map(|(path, ..)| *path);
    let unused: Vec<_> = groups.filter(|path| !only(path)).collect();
    assert_eq!(unused, [""; 0], "groups without a route");

    let fits = |pattern: &str, path: &str| {
        let (pattern, path): (Vec<_>, Vec<_>) =
            (pattern.split('/').collect(), path.split('/').collect());
        pattern.len() == path.len()
            && pattern
                .iter()
                .zip(&path)
                .all(|(one, other)| *one == "*" || one == other)
    };
    let unused: Vec<_> = ONE_BY_ONE
        .iter()
        .filter(|(method, pattern, _)| {
            !routes
                .iter()
                .any(|(path, of)| of == method && fits(pattern, path))
        })
        .collect();
    assert!(unused.is_empty(), "lines without a route: {unused:#?}");

    let mut names: Vec<_> = GROUPS.iter().map(|(path, ..)| path).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), GROUPS.len(), "a group is there twice");
}

/// The table lets the administrator of a tenant to a page, and then the page
/// looks who it is once more. Both say the same.
#[tokio::test]
async fn a_page_for_a_tenant_opens_for_its_administrator() {
    let key = key();
    let folder = TempDir::new().unwrap();
    let (settings, local) = (settings(&key, ""), crate::Local::default());
    let app = crate::modules(None, folder.path(), settings, &Parts::new(), &local).await;
    let app = app.unwrap();
    let bearer = format!("Bearer {}", token(&key, "tenant_admin", Some("acme")));
    let headers = [("authorization", bearer.as_str())];
    let (mut opened, mut closed) = (0, vec![]);
    for (path, method) in routes(&app) {
        let for_a_tenant = decided(&Method::GET, &path) == Some(Access::TenantAdmin);
        if method != "GET" || !for_a_tenant || !super::table::is_a_page(&path) {
            continue;
        }
        let part = |part: &str| if part.starts_with('{') { "acme" } else { part }.to_owned();
        let address = path.split('/').map(part).collect::<Vec<_>>().join("/");
        let answer = send(&app, "GET", &address, &headers).await;
        let refused = answer.status() == StatusCode::FORBIDDEN;
        // Some pages give this status to a name that is not there, too. These
        // are the words of `AuthError` about a role and a permission.
        let page = to_bytes(answer.into_body(), 1 << 22);
        let page = match refused {
            true => String::from_utf8(page.await.unwrap().to_vec()).unwrap(),
            false => String::new(),
        };
        let by_role = ["cannot access", "missing permission"];
        match by_role.iter().any(|words| page.contains(words)) {
            true => closed.push(path),
            false => opened += 1,
        }
    }
    assert!(opened > 20, "{opened}");
    assert_eq!(
        closed, [""; 0],
        "the table lets somebody in whom the page refuses"
    );
}

/// Section 5 of `docs/adr/ADR-PORTAL-AUTH-001.md` has the first ones. The
/// others are what these and `docker login` lead to: they look themselves at
/// who asks, and give nothing to somebody who does not show it. A signed
/// webhook and a signed request to the store are not in the table.
#[tokio::test]
async fn nothing_else_is_open_without_a_session() {
    let section_5 = [
        "GET /",
        "GET /.well-known/openid-configuration",
        "GET /auth/callback",
        "GET /auth/login",
        "GET /healthz",
        "GET /readyz",
        "POST /auth/logout",
    ];
    let of_the_realm = [
        "GET /realms/{realm}/protocol/openid-connect/auth",
        "GET /realms/{realm}/protocol/openid-connect/certs",
        "POST /realms/{realm}/protocol/openid-connect/auth",
        "POST /realms/{realm}/protocol/openid-connect/token",
    ];
    let of_the_registry = ["GET /service/token", "POST /service/token"];
    let mut open = BTreeSet::new();
    for (path, name) in all_routes().await {
        for method in methods(&name) {
            let of_developers = path == "/api/auth/token";
            if decided(&method, &path) == Some(Access::Everybody) && !of_developers {
                open.insert(format!("{method} {path}"));
            }
        }
    }
    let expected = [&section_5[..], &of_the_realm, &of_the_registry].concat();
    let expected = expected.into_iter().map(str::to_owned).collect();
    assert_eq!(open, expected);
}

/// Point 7 of `docs/adr/ADR-RUNTIME-AUTH-INTERFACE-001.md`: there is one list of
/// people. SCIM has another one, in memory, so whoever comes over it could not
/// sign in, and whoever leaves over it would stay.
#[tokio::test]
async fn there_is_no_second_list_of_people() {
    let routes = all_routes().await;
    let of_scim: Vec<_> = routes
        .iter()
        .filter(|(path, _)| path.starts_with("/scim"))
        .collect();
    assert!(of_scim.is_empty(), "{of_scim:?}");
}

// ── Requests ────────────────────────────────────────────────────────────────

const HERE: &str = "127.0.0.1:8080";

fn token(key: &SigningKey, role: &str, tenant: Option<&str>) -> String {
    key.sign(&JwtClaims {
        sub: "somebody".into(),
        email: "somebody@example.com".into(),
        roles: vec![role.into()],
        tenant_id: tenant.map(str::to_owned),
        exp: Utc::now().timestamp() as usize + 60,
    })
    .unwrap()
}

/// The cookie of a browser that is signed in with `token`.
fn cookie_of(key: &SigningKey, token: &str) -> String {
    let now = Utc::now().timestamp();
    let sealed = Cookies::new(key).seal("__Host-cave_session", token, now);
    format!("__Host-cave_session={sealed}")
}

/// Says what it got.
async fn echo(
    headers: HeaderMap,
    claims: Option<axum::Extension<JwtClaims>>,
    writer: Option<axum::Extension<Writer>>,
) -> Json<Value> {
    let tenant = headers.get("x-scope-orgid").map(|v| v.to_str().unwrap());
    let who = claims.map(|axum::Extension(claims)| claims.sub);
    let writer = writer.map(|axum::Extension(Writer(writer))| writer);
    Json(json!({ "tenant": tenant, "who": who, "writer": writer }))
}

fn door(key: &SigningKey, origins: &str) -> Router {
    let modules = Router::new()
        .route("/", get(echo))
        .route("/healthz", get(echo))
        .route("/admin/vault", get(echo))
        .route("/admin/v1/status", get(echo))
        .route("/api/nobody/knows", get(echo))
        .route("/api/tracker/issues", get(echo).post(echo))
        .route("/auth/logout", post(echo))
        .route("/api/deploy/webhook", post(echo))
        .route("/loki/api/v1/push", post(echo))
        .route("/loki/api/v1/tail", get(echo))
        .route("/s3/{bucket}/{*key}", get(echo))
        .route("/v2/", get(echo))
        .route("/v2/_catalog", get(echo))
        .route("/v2/{*path}", any(echo));
    before(modules, settings(key, origins), &Parts::new().http)
}

async fn send(app: &Router, method: &str, path: &str, headers: &[(&str, &str)]) -> Response {
    send_with(app, method, path, headers, "").await
}

async fn send_with(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    if !headers.iter().any(|(name, _)| *name == "host") {
        request = request.header("host", HERE);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn json_of(response: Response) -> Value {
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn header<'a>(response: &'a Response, name: &str) -> &'a str {
    let value = response.headers().get(name);
    value.map_or("", |value| value.to_str().unwrap())
}

#[tokio::test]
async fn a_route_is_for_who_the_table_says() {
    let key = key();
    let app = door(&key, "");
    for (path, role, expected) in [
        ("/healthz", "", 200),
        ("/api/tracker/issues", "", 401),
        ("/api/tracker/issues", "nobody", 403),
        ("/api/tracker/issues", "tenant_admin", 403),
        ("/api/tracker/issues", "viewer", 200),
        ("/api/nobody/knows", "developer", 403),
        ("/api/nobody/knows", "platform_admin", 200),
        ("/there/is/nothing", "", 401),
        ("/there/is/nothing", "nobody", 404),
    ] {
        let bearer = format!("Bearer {}", token(&key, role, None));
        let headers = [("authorization", bearer.as_str())];
        let headers = if role.is_empty() { &[][..] } else { &headers };
        let answer = send(&app, "GET", path, headers).await;
        assert_eq!(answer.status().as_u16(), expected, "{path} {role}");
        let challenge = header(&answer, "www-authenticate");
        let error = challenge.contains("insufficient_scope");
        assert_eq!(
            challenge.starts_with("Bearer "),
            matches!(expected, 401 | 403)
        );
        assert_eq!(error, expected == 403, "{path} {role}: {challenge}");
    }
}

#[tokio::test]
async fn a_token_comes_in_a_header_a_password_or_a_cookie() {
    let key = key();
    let app = door(&key, "");
    let token = token(&key, "viewer", None);
    let basic = format!("Basic {}", STANDARD.encode(format!("any name:{token}")));
    for (name, value) in [
        ("authorization", format!("Bearer {token}")),
        ("authorization", basic),
        ("cookie", format!("other=1; {}", cookie_of(&key, &token))),
    ] {
        let answer = send(&app, "GET", "/api/tracker/issues", &[(name, &value)]).await;
        assert_eq!(json_of(answer).await["who"], "somebody", "{name}");
    }
    // A cookie with a token that is not encrypted is none.
    let bare = format!("__Host-cave_session={token}");
    let answer = send(&app, "GET", "/api/tracker/issues", &[("cookie", &bare)]).await;
    assert_eq!(answer.status(), 401);
    let wrong = [("authorization", "Bearer something")];
    let answer = send(&app, "GET", "/api/tracker/issues", &wrong).await;
    assert_eq!(answer.status(), 401);
    assert!(header(&answer, "www-authenticate").contains("invalid_token"));
    // What is for everybody is also for somebody with a token that has ended.
    assert_eq!(send(&app, "GET", "/healthz", &wrong).await.status(), 200);
}

#[tokio::test]
async fn a_browser_goes_to_the_sign_in_page() {
    let app = door(&key(), "");
    let html = [("accept", "text/html,*/*")];
    let answer = send(&app, "GET", "/admin/vault?tab=1", &html).await;
    assert_eq!(answer.status(), StatusCode::FOUND);
    let to = "/auth/login?page=%2Fadmin%2Fvault%3Ftab%3D1";
    assert_eq!(header(&answer, "location"), to);
}

#[tokio::test]
async fn the_logs_of_a_tenant_are_for_the_tenant() {
    let key = key();
    let app = door(&key, "");
    for (role, tenant, method, path, expected) in [
        (
            "tenant_developer",
            Some("acme"),
            "POST",
            "/loki/api/v1/push",
            Some("acme"),
        ),
        (
            "tenant_viewer",
            Some("acme"),
            "GET",
            "/loki/api/v1/tail",
            Some("acme"),
        ),
        (
            "tenant_viewer",
            Some("acme"),
            "POST",
            "/loki/api/v1/push",
            None,
        ),
        ("tenant_admin", None, "POST", "/loki/api/v1/push", None),
        ("viewer", None, "POST", "/loki/api/v1/push", None),
        // Whoever writes for the whole platform names the tenant.
        (
            "developer",
            None,
            "POST",
            "/loki/api/v1/push",
            Some("other"),
        ),
    ] {
        let bearer = format!("Bearer {}", token(&key, role, tenant));
        let headers = [
            ("authorization", bearer.as_str()),
            ("x-scope-orgid", "other"),
        ];
        let answer = send(&app, method, path, &headers).await;
        match expected {
            Some(expected) => assert_eq!(json_of(answer).await["tenant"], expected, "{role}"),
            None => assert_eq!(answer.status(), 403, "{role} {path}"),
        }
    }
    assert_eq!(
        send(&app, "POST", "/loki/api/v1/push", &[]).await.status(),
        401
    );
}

#[tokio::test]
async fn a_change_is_from_a_page_of_the_server() {
    let app = door(&key(), "https://portal.example.com");
    let path = "/auth/logout";
    for (host, origin, expected) in [
        (HERE, "http://127.0.0.1:8080", 200),
        ("localhost:8080", "http://localhost:8080", 200),
        ("[::1]:8080", "http://[::1]:8080", 200),
        ("192.0.2.1:8080", "http://192.0.2.1:8080", 200),
        (HERE, "http://127.0.0.1:9090", 403),
        (HERE, "http://localhost:8080", 403),
        (HERE, "https://www.example.org", 403),
        (HERE, "null", 403),
        // A name that leads here, and nobody has said so.
        ("www.example.org:8080", "http://www.example.org:8080", 403),
        ("portal.example.com", "https://portal.example.com", 200),
        (HERE, "https://portal.example.com", 200),
        (HERE, "http://portal.example.com", 403),
        (HERE, "https://portal.example.com.example.org", 403),
    ] {
        let headers = [("host", host), ("origin", origin)];
        let answer = send(&app, "POST", path, &headers).await;
        assert_eq!(answer.status().as_u16(), expected, "{host} {origin}");
    }
    // A program that is no browser.
    let by_name = [("host", "server.example.org")];
    assert_eq!(send(&app, "POST", path, &by_name).await.status(), 200);
    // A browser that says only this.
    for (site, expected) in [
        ("same-origin", 200),
        ("same-site", 403),
        ("cross-site", 403),
    ] {
        let answer = send(&app, "POST", path, &[("sec-fetch-site", site)]).await;
        assert_eq!(answer.status().as_u16(), expected, "{site}");
    }
    let two = [("host", HERE), ("host", "localhost")];
    assert_eq!(send(&app, "POST", path, &two).await.status(), 400);
}

#[tokio::test]
async fn a_websocket_is_from_a_page_of_the_server() {
    let key = key();
    let app = door(&key, "");
    let cookie = cookie_of(&key, &token(&key, "viewer", None));
    for (origin, expected) in [
        ("http://127.0.0.1:8080", 200),
        ("https://www.example.org", 403),
    ] {
        let headers = [
            ("cookie", &*cookie),
            ("upgrade", "websocket"),
            ("origin", origin),
        ];
        let answer = send(&app, "GET", "/loki/api/v1/tail", &headers).await;
        assert_eq!(answer.status().as_u16(), expected, "{origin}");
    }
}

#[tokio::test]
async fn a_page_of_another_origin_reads_nothing_unless_it_is_named() {
    let names = [
        "access-control-allow-origin",
        "access-control-allow-credentials",
        "access-control-allow-methods",
    ];
    let ask = [
        ("origin", "https://www.example.org"),
        ("access-control-request-method", "PUT"),
    ];
    for app in [door(&key(), ""), door(&key(), "https://portal.example.com")] {
        for method in ["GET", "OPTIONS"] {
            let answer = send(&app, method, "/healthz", &ask).await;
            assert_eq!(header(&answer, names[0]), "", "{method}");
        }
    }
    let app = door(&key(), "https://portal.example.com, http://localhost:3000/");
    for origin in ["https://portal.example.com", "http://localhost:3000"] {
        let answer = send(&app, "GET", "/healthz", &[("origin", origin)]).await;
        assert_eq!(header(&answer, names[0]), origin);
        assert_eq!(header(&answer, names[1]), "true");
        let ask = [("origin", origin), ("access-control-request-method", "PUT")];
        let answer = send(&app, "OPTIONS", "/api/tracker/issues", &ask).await;
        assert_eq!(header(&answer, names[2]), "PUT");
    }
}

#[test]
fn an_origin_that_is_none_ends_the_start() {
    for wrong in [
        "*",
        "portal.example.com",
        "https://",
        "ftp://example.com",
        "https://a/b",
    ] {
        let error = Settings::new(key(), None, wrong, String::new()).err();
        let error = error.expect(wrong).to_string();
        assert!(error.contains("CAVE_ALLOWED_ORIGINS"), "{error}");
    }
}

#[tokio::test]
async fn a_browser_hears_what_an_answer_may_do() {
    let key = key();
    let app = door(&key, "");
    let bearer = format!("Bearer {}", token(&key, "platform_admin", None));
    let headers = [("authorization", bearer.as_str())];
    for (path, is_a_page) in [
        ("/", true),
        ("/admin/vault", true),
        ("/there/is/nothing", true),
        ("/healthz", false),
        ("/admin/v1/status", false),
        ("/s3/bucket/page.html", false),
    ] {
        let answer = send(&app, "GET", path, &headers).await;
        let policy = header(&answer, "content-security-policy");
        assert!(
            policy.contains("frame-ancestors 'none'"),
            "{path}: {policy}"
        );
        assert_eq!(policy.contains("script-src 'self'"), is_a_page, "{path}");
        assert_eq!(policy.ends_with("sandbox"), !is_a_page, "{path}");
        assert_eq!(header(&answer, "x-content-type-options"), "nosniff");
        assert_eq!(header(&answer, "x-frame-options"), "DENY");
        assert_eq!(header(&answer, "referrer-policy"), "same-origin");
    }
    // Also an answer that no module has seen.
    let refused = send(&app, "GET", "/api/tracker/issues", &[]).await;
    assert_eq!(header(&refused, "x-content-type-options"), "nosniff");
}

#[tokio::test]
async fn a_webhook_has_a_signature_or_a_token() {
    let key = key();
    let app = door(&key, "");
    let path = "/api/deploy/webhook";
    let developer = format!("Bearer {}", token(&key, "developer", None));
    let viewer = format!("Bearer {}", token(&key, "viewer", None));
    for (name, value, expected) in [
        ("x-hub-signature-256", WEBHOOK_SIGNATURE, 200),
        ("x-hub-signature-256", "sha256=00", 401),
        ("x-gitlab-token", WEBHOOK_SECRET, 200),
        ("x-gitlab-token", "another", 401),
        ("authorization", &developer, 200),
        ("authorization", &viewer, 403),
        ("x-other", "1", 401),
    ] {
        let answer = send_with(&app, "POST", path, &[(name, value)], WEBHOOK_BODY).await;
        assert_eq!(answer.status().as_u16(), expected, "{name} {value}");
    }
    // A signature is for a webhook and for nothing else.
    let other = [("x-gitlab-token", WEBHOOK_SECRET)];
    let answer = send(&app, "POST", "/loki/api/v1/push", &other).await;
    assert_eq!(answer.status(), 401);
}

/// The body of a webhook can have 25 MB. Nothing of it is read for somebody
/// whose headers already say that it is not good.
#[tokio::test]
async fn a_webhook_that_cannot_be_good_is_refused_before_its_body() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let key = key();
    let without_secret = Settings::new(key.clone(), None, "", String::new()).unwrap();
    let hook = Router::new().route("/api/deploy/webhook", post(echo));
    let without_secret = before(hook, without_secret, &Parts::new().http);
    let with_secret = door(&key, "");
    for (app, name, value, reads) in [
        (&with_secret, "x-gitlab-token", "another", false),
        (&with_secret, "x-gitlab-token", WEBHOOK_SECRET, true),
        (&with_secret, "x-hub-signature-256", "sha256=00", false),
        (&with_secret, "x-hub-signature-256", "something", false),
        (&with_secret, "x-hub-signature-256", WEBHOOK_SIGNATURE, true),
        (&without_secret, "x-gitlab-token", "", false),
        (
            &without_secret,
            "x-hub-signature-256",
            WEBHOOK_SIGNATURE,
            false,
        ),
    ] {
        let read = Arc::new(AtomicBool::new(false));
        let asked = read.clone();
        let body = futures::stream::once(async move {
            asked.store(true, Ordering::Relaxed);
            Ok::<_, std::io::Error>(WEBHOOK_BODY)
        });
        let request = Request::builder()
            .method("POST")
            .uri("/api/deploy/webhook")
            .header("host", HERE)
            .header(name, value)
            .body(Body::from_stream(body))
            .unwrap();
        let answer = app.clone().oneshot(request).await.unwrap();
        let expected = if reads { 200 } else { 401 };
        assert_eq!(answer.status().as_u16(), expected, "{name} {value}");
        assert_eq!(read.load(Ordering::Relaxed), reads, "{name} {value}");
    }
}

/// Each body can have 25 MB, so there is an end to how many are read at once.
#[tokio::test]
async fn webhooks_that_are_read_at_once_have_a_limit() {
    use futures::StreamExt;
    let app = door(&key(), "");
    let ask = |body: Body| {
        let request = Request::builder()
            .method("POST")
            .uri("/api/deploy/webhook")
            .header("host", HERE)
            .header("x-hub-signature-256", WEBHOOK_SIGNATURE)
            .body(body);
        app.clone().oneshot(request.unwrap())
    };
    let (sent, waits) = tokio::sync::watch::channel(false);
    let slow = || {
        let mut waits = waits.clone();
        let rest = async move {
            waits.wait_for(|sent| *sent).await.unwrap();
            Ok::<_, std::io::Error>(&WEBHOOK_BODY[1..])
        };
        let first = futures::stream::iter([Ok(&WEBHOOK_BODY[..1])]);
        Body::from_stream(first.chain(futures::stream::once(rest)))
    };
    let mut open: Vec<_> = (0..64).map(|_| Box::pin(ask(slow()))).collect();
    for one in &mut open {
        assert!(futures::poll!(one).is_pending());
    }
    let one_more = ask(WEBHOOK_BODY.into()).await.unwrap();
    assert_eq!(one_more.status(), 503);
    assert!(!header(&one_more, "retry-after").is_empty());
    sent.send(true).unwrap();
    for one in open {
        assert_eq!(one.await.unwrap().status(), 200);
    }
    assert_eq!(ask(WEBHOOK_BODY.into()).await.unwrap().status(), 200);
}

// ── The registry ────────────────────────────────────────────────────────────

/// Does what `docker` does with the challenge of `answer`: goes to the realm
/// and asks for the scope there.
async fn token_for(app: &Router, answer: &Response, who: &str, more: &str) -> Response {
    let challenge = header(answer, "www-authenticate");
    let part = |name: &str| {
        let (_, rest) = challenge
            .split_once(&format!("{name}=\""))
            .unwrap_or_default();
        rest.split('"').next().unwrap_or_default().to_owned()
    };
    assert_eq!(part("service"), "cave-registry", "{challenge}");
    let realm = part("realm");
    let path = realm.strip_prefix(&format!("http://{HERE}")).expect(&realm);
    let scopes: String = part("scope")
        .split(' ')
        .map(|s| format!("&scope={s}"))
        .collect();
    let uri = format!("{path}?service=cave-registry{scopes}{more}");
    let basic = format!("Basic {}", STANDARD.encode(who));
    send(app, "GET", &uri, &[("authorization", &basic)]).await
}

/// The registry counts what each writer has under way.
#[tokio::test]
async fn the_registry_hears_who_writes() {
    let key = key();
    let app = door(&key, "");
    let path = "/v2/a/b/blobs/uploads/";
    let own = token(&key, "developer", None);
    let asked = send(&app, "POST", path, &[]).await;
    let given = token_for(&app, &asked, &format!("me:{own}"), "").await;
    let given = json_of(given).await["token"].as_str().unwrap().to_owned();
    for token in [own, given] {
        let bearer = format!("Bearer {token}");
        let answer = send(&app, "POST", path, &[("authorization", &bearer)]).await;
        assert_eq!(json_of(answer).await["writer"], "somebody");
    }
}

#[tokio::test]
async fn the_registry_says_where_to_get_a_token_and_for_what() {
    let key = key();
    let app = door(&key, "");
    for (role, method, path, expected) in [
        ("viewer", "GET", "/v2/", 200),
        ("viewer", "GET", "/v2/_catalog", 200),
        ("viewer", "GET", "/v2/a/b/tags/list", 200),
        ("viewer", "HEAD", "/v2/a/b/manifests/1", 200),
        ("viewer", "PUT", "/v2/a/b/manifests/1", 401),
        ("viewer", "POST", "/v2/a/b/blobs/uploads/", 401),
        ("developer", "POST", "/v2/a/b/blobs/uploads/", 200),
        (
            "developer",
            "POST",
            "/v2/a/b/blobs/uploads/?mount=x&from=c",
            200,
        ),
        ("developer", "DELETE", "/v2/a/b/blobs/uploads/1", 200),
        ("developer", "PUT", "/v2/a/b/manifests/1", 200),
        ("developer", "DELETE", "/v2/a/b/manifests/1", 401),
        ("platform_admin", "DELETE", "/v2/a/b/manifests/1", 200),
        ("nobody", "GET", "/v2/_catalog", 401),
        ("nobody", "GET", "/v2/a/b/manifests/1", 401),
    ] {
        let refused = send(&app, method, path, &[]).await;
        assert_eq!(refused.status(), 401, "{path}");
        let who = format!("any:{}", token(&key, role, None));
        let answer = json_of(token_for(&app, &refused, &who, "").await).await;
        let bearer = format!("Bearer {}", answer["token"].as_str().unwrap());
        let headers = [("authorization", bearer.as_str())];
        let status = send(&app, method, path, &headers).await.status();
        assert_eq!(status.as_u16(), expected, "{role} {method} {path}");
        // It is for the registry, and for nothing else.
        let elsewhere = send(&app, "GET", "/api/tracker/issues", &headers).await;
        assert_eq!(elsewhere.status(), 401);
        // A token of the server does the same.
        let direct = format!("Bearer {}", token(&key, role, None));
        let status = send(&app, method, path, &[("authorization", &direct)])
            .await
            .status();
        assert_eq!(status.as_u16(), expected, "{role} {method} {path}");
    }
}

#[tokio::test]
async fn a_token_for_one_repository_is_for_no_other() {
    let key = key();
    let app = door(&key, "");
    let refused = send(&app, "PUT", "/v2/a/b/manifests/1", &[]).await;
    let who = format!("any:{}", token(&key, "developer", None));
    let answer = json_of(token_for(&app, &refused, &who, "").await).await;
    let bearer = format!("Bearer {}", answer["token"].as_str().unwrap());
    let headers = [("authorization", bearer.as_str())];
    for (path, expected) in [
        ("/v2/a/b/manifests/1", 200),
        ("/v2/a/%62/manifests/1", 200),
        ("/v2/a/c/manifests/1", 401),
        ("/v2/a/b/c/manifests/1", 401),
        ("/v2/a%2Fc/manifests/1", 401),
    ] {
        let answer = send(&app, "PUT", path, &headers).await;
        assert_eq!(answer.status().as_u16(), expected, "{path}");
    }
    let mount = "/v2/a/b/blobs/uploads/?mount=sha256:1&from=c/d";
    let refused = send(&app, "POST", mount, &headers).await;
    let challenge = header(&refused, "www-authenticate");
    assert!(challenge.contains(r#"scope="repository:a/b:push repository:c/d:pull""#));
    // The handler takes the last one, and so does the door.
    let twice = "/v2/a/b/blobs/uploads/?mount=sha256:1&from=a/b&from=c/d";
    let refused = send(&app, "POST", twice, &headers).await;
    let challenge = header(&refused, "www-authenticate");
    assert!(challenge.contains("repository:c/d:pull"), "{challenge}");
    assert!(challenge.contains(r#"error="insufficient_scope""#));
}

#[tokio::test]
async fn docker_stays_signed_in_without_the_password() {
    let key = key();
    let app = door(&key, "");
    let refused = send(&app, "GET", "/v2/", &[]).await;
    let who = format!("any:{}", token(&key, "developer", None));
    let answer = json_of(token_for(&app, &refused, &who, "&offline_token=true").await).await;
    let refresh = answer["refresh_token"].as_str().unwrap();
    let form = [("content-type", "application/x-www-form-urlencoded")];
    let body = format!(
        "grant_type=refresh_token&service=cave-registry&client_id=docker\
         &scope=repository:a/b:push&refresh_token={refresh}"
    );
    let answer = send_with(&app, "POST", "/service/token", &form, &body).await;
    let answer = json_of(answer).await;
    let bearer = format!("Bearer {}", answer["access_token"].as_str().unwrap());
    let headers = [("authorization", bearer.as_str())];
    let pushed = send(&app, "PUT", "/v2/a/b/manifests/1", &headers).await;
    assert_eq!(pushed.status(), 200);
    // The refresh token itself opens nothing.
    let bearer = format!("Bearer {refresh}");
    let headers = [("authorization", bearer.as_str())];
    for path in ["/v2/", "/api/tracker/issues"] {
        assert_eq!(send(&app, "GET", path, &headers).await.status(), 401);
    }
    for wrong in [
        "grant_type=refresh_token&refresh_token=x",
        "grant_type=password&username=a&password=b",
        "grant_type=something",
    ] {
        let answer = send_with(&app, "POST", "/service/token", &form, wrong).await;
        assert!(answer.status().is_client_error(), "{wrong}");
    }
}

/// The claims of a token, which this has not checked.
fn said(token: &str) -> Value {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let claims = URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap());
    serde_json::from_slice(&claims.unwrap()).unwrap()
}

/// Whoever signs in with a token that ends soon is signed out when it ends,
/// however often the refresh token is used before that.
#[tokio::test]
async fn a_sign_in_at_the_registry_ends_with_the_token_it_began_with() {
    let key = key();
    let app = door(&key, "");
    let refused = send(&app, "GET", "/v2/", &[]).await;
    let password = token(&key, "developer", None);
    let end = said(&password)["exp"].as_i64().unwrap();
    let who = format!("any:{password}");
    let answer = token_for(&app, &refused, &who, "&offline_token=true").await;
    let mut answer = json_of(answer).await;
    let form = [("content-type", "application/x-www-form-urlencoded")];
    for renewal in 0..3 {
        let refresh = answer["refresh_token"].as_str().unwrap();
        for one in [refresh, answer["token"].as_str().unwrap()] {
            assert_eq!(said(one)["exp"], end, "after {renewal} renewals");
        }
        let seconds = answer["expires_in"].as_i64().unwrap();
        assert!((1..=60).contains(&seconds), "{seconds}");
        let body = format!(
            "grant_type=refresh_token&service=cave-registry&access_type=offline\
             &scope=repository:a/b:push&refresh_token={refresh}"
        );
        let next = send_with(&app, "POST", "/service/token", &form, &body).await;
        answer = json_of(next).await;
    }
}

#[tokio::test]
async fn the_challenge_has_the_scheme_of_the_proxy_in_front() {
    let app = door(&key(), "https://registry.example.com");
    let headers = [("host", "registry.example.com")];
    let refused = send(&app, "GET", "/v2/", &headers).await;
    let challenge = header(&refused, "www-authenticate");
    let realm = r#"realm="https://registry.example.com/service/token""#;
    assert!(challenge.contains(realm), "{challenge}");
}

#[tokio::test]
async fn the_store_checks_what_is_signed_for_it() {
    let key = key();
    let store = cave_store::StoreState::in_memory();
    let modules = cave_store::router(store).route("/api/tracker/issues", get(echo));
    let app = before(modules, settings(&key, ""), &Parts::new().http);
    let developer = format!("Bearer {}", token(&key, "developer", None));
    let viewer = format!("Bearer {}", token(&key, "viewer", None));
    let object = "/s3/bucket/file.txt";
    let (developer, viewer) = (
        [("authorization", developer.as_str())],
        [("authorization", viewer.as_str())],
    );
    for (method, path, headers, expected) in [
        ("PUT", "/s3/bucket", &developer[..], 200),
        ("PUT", object, &developer, 200),
        ("PUT", object, &viewer, 403),
        ("GET", object, &viewer, 200),
        ("GET", object, &[], 401),
    ] {
        let answer = send(&app, method, path, headers).await;
        assert_eq!(answer.status().as_u16(), expected, "{method} {path}");
    }

    let ask = r#"{"bucket":"bucket","key":"file.txt","method":"GET","expires_in":60}"#;
    let json = ("content-type", "application/json");
    let answer = send_with(&app, "POST", "/s3/presign", &[developer[0], json], ask).await;
    let answer = json_of(answer).await;
    let (_, query) = answer["url"].as_str().unwrap().split_once('?').unwrap();
    let signed = format!("{object}?{query}");
    assert_eq!(send(&app, "GET", &signed, &[]).await.status(), 200);
    assert_eq!(send(&app, "PUT", &signed, &[]).await.status(), 403);
    let other = format!("/s3/bucket/other.txt?{query}");
    assert_eq!(send(&app, "GET", &other, &[]).await.status(), 403);

    // A signature is for the store and for nothing else, and has to be good.
    let header = [(
        "authorization",
        "AWS4-HMAC-SHA256 Credential=a, SignedHeaders=host, Signature=00",
    )];
    assert_eq!(send(&app, "GET", object, &header).await.status(), 400);
    let elsewhere = format!("/api/tracker/issues?{query}");
    assert_eq!(send(&app, "GET", &elsewhere, &[]).await.status(), 401);
    let answer = send(&app, "GET", "/api/tracker/issues", &header).await;
    assert_eq!(answer.status(), 401);
}

#[test]
fn what_is_about_people_and_keys_is_for_the_administrator() {
    for method in [Method::GET, Method::POST, Method::DELETE] {
        for path in [
            "/api/erp/recruitment/applicants",
            "/api/erp/recruitment/offers",
            "/api/gateway/logs",
            "/api/gateway/logs/{consumer}",
            "/api/v2.0/projects/{project_name}/robots",
            "/api/v2.0/projects/{project_name}/robots/{robot_id}",
        ] {
            let access = who_may_use(&method, path);
            assert_eq!(access, Access::PlatformAdmin, "{method} {path}");
        }
    }
}

#[tokio::test]
async fn a_token_without_a_tenant_of_its_own_gets_no_logs() {
    let key = key();
    let app = door(&key, "");
    for tenant in ["", " ", "fake", "anonymous", "default", " acme"] {
        let bearer = format!("Bearer {}", token(&key, "tenant_admin", Some(tenant)));
        let headers = [
            ("authorization", bearer.as_str()),
            ("x-scope-orgid", "acme"),
        ];
        for (method, path) in [("GET", "/loki/api/v1/tail"), ("POST", "/loki/api/v1/push")] {
            let answer = send(&app, method, path, &headers).await;
            assert_eq!(answer.status(), 403, "{tenant:?} {method} {path}");
            let text = json_of(answer).await["error"].to_string();
            assert!(text.contains("reserved"), "{tenant:?}: {text}");
        }
    }
}

// ── The lines of the log about somebody without a session ───────────────────

thread_local! {
    /// What the test of this thread has written to the log.
    static WRITTEN: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

struct Log;

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        WRITTEN.with_borrow_mut(|written| written.extend(bytes));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    /// All threads have the same log: with one of its own for a thread, another
    /// thread can decide for all that nobody reads a line.
    fn begin() -> Self {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let log = tracing_subscriber::fmt().json().with_writer(|| Self);
            tracing::subscriber::set_global_default(log.finish()).unwrap();
        });
        tracing::callsite::rebuild_interest_cache();
        WRITTEN.take();
        Self
    }

    /// The lines since the last time, those about who has done what.
    fn take(&self) -> Vec<Value> {
        let text = String::from_utf8(WRITTEN.take()).unwrap();
        let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
        lines
            .filter(|line: &Value| line["target"] == super::AUDIT)
            .map(|line| line["fields"].clone())
            .collect()
    }
}

fn from(address: &str, method: &str, path: &str, token: Option<&str>) -> Request<Body> {
    let address = std::net::SocketAddr::new(address.parse().unwrap(), 40000);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HERE)
        .extension(axum::extract::ConnectInfo(address));
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(Body::empty()).unwrap()
}

/// Long enough that a minute is over, and that whoever waits for it is done.
async fn a_minute() {
    tokio::time::sleep(std::time::Duration::from_secs(61)).await;
}

#[tokio::test(start_paused = true)]
async fn equal_requests_without_a_session_are_one_line_in_a_minute() {
    let key = key();
    let parts = Parts::new();
    let modules = Router::new()
        .route("/admin/vault", get(echo))
        .route("/auth/logout", post(echo));
    let app = before(modules, settings(&key, ""), &parts.http);
    let ask = async |request: Request<Body>| app.clone().oneshot(request).await.unwrap().status();
    let log = Log::begin();
    for _ in 0..50 {
        let status = ask(from("192.0.2.1", "GET", "/admin/vault", None)).await;
        assert_eq!(status, 401);
    }
    let first = log.take();
    assert_eq!(first.len(), 1, "{first:#?}");
    assert_eq!(first[0]["message"], "refused");
    assert!(first[0].get("again").is_none(), "{first:#?}");
    assert_eq!(parts.http.quiet.folded.get(), 49);

    // Another client, route or answer has a line of its own. One client can have
    // all addresses of an IPv6 network.
    for (address, method, path) in [
        ("192.0.2.2", "GET", "/admin/vault"),
        ("192.0.2.1", "HEAD", "/admin/vault"),
        ("192.0.2.1", "GET", "/nothing"),
        ("2001:db8::1", "GET", "/admin/vault"),
        ("2001:db8::ffff:1", "GET", "/admin/vault"),
    ] {
        ask(from(address, method, path, None)).await;
    }
    assert_eq!(log.take().len(), 4);

    // The same goes for what a page of another origin sends.
    for _ in 0..3 {
        let mut request = from("192.0.2.1", "POST", "/auth/logout", None);
        let origin = "https://elsewhere.example.com".parse().unwrap();
        request.headers_mut().insert("origin", origin);
        assert_eq!(ask(request).await, 403);
    }
    assert_eq!(log.take().len(), 1);

    // When the minute is over the log says how many there were, without another
    // request, and the next one is a line again.
    a_minute().await;
    let mut more = log.take();
    more.sort_by_key(|line| line["again"].as_u64());
    let again: Vec<_> = more.iter().map(|line| line["again"].as_u64()).collect();
    assert_eq!(again, [Some(1), Some(2), Some(49)], "{more:#?}");
    for name in ["message", "method", "route", "status", "why"] {
        assert_eq!(more[2][name], first[0][name], "{name}");
    }
    ask(from("192.0.2.1", "GET", "/admin/vault", None)).await;
    assert_eq!(log.take().len(), 1);
    a_minute().await;
    assert_eq!(log.take(), [Value::Null; 0]);
}

/// The server ends without waiting for the minute.
#[tokio::test(start_paused = true)]
async fn the_number_of_equal_requests_is_written_at_the_end_as_well() {
    let parts = Parts::new();
    let modules = Router::new().route("/admin/vault", get(echo));
    let app = before(modules, settings(&key(), ""), &parts.http);
    let log = Log::begin();
    for _ in 0..5 {
        let request = from("192.0.2.1", "GET", "/admin/vault", None);
        app.clone().oneshot(request).await.unwrap();
    }
    assert_eq!(log.take().len(), 1);
    parts.http.quiet.end();
    let last = log.take();
    assert_eq!(last.len(), 1, "{last:#?}");
    assert_eq!(last[0]["again"], 4);
    // It is written once.
    parts.http.quiet.end();
    a_minute().await;
    assert_eq!(log.take(), [Value::Null; 0]);
}

/// Who has done something, or was not let do it, can be counted by the lines.
#[tokio::test(start_paused = true)]
async fn what_somebody_with_a_token_does_has_a_line_each_time() {
    let key = key();
    let app = door(&key, "");
    let log = Log::begin();
    let token = token(&key, "viewer", Some("acme"));
    for (method, path, expected) in [
        ("GET", "/admin/vault", 403),
        ("POST", "/api/tracker/issues", 403),
        // Everybody may, and it is done.
        ("POST", "/auth/logout", 200),
    ] {
        let token = (path != "/auth/logout").then_some(&*token);
        for _ in 0..3 {
            let request = from("192.0.2.1", method, path, token);
            let answer = app.clone().oneshot(request).await.unwrap();
            assert_eq!(answer.status(), expected, "{path}");
        }
        assert_eq!(log.take().len(), 3, "{path}");
    }
}

/// However many addresses ask, the lines of a minute have an end.
#[tokio::test(start_paused = true)]
async fn the_clients_with_a_line_of_their_own_have_a_limit() {
    let app = door(&key(), "");
    let log = Log::begin();
    let all = super::quiet::MOST + 200;
    for number in 0..all {
        let address = format!("198.18.{}.{}", number / 256, number % 256);
        let request = from(&address, "GET", "/admin/vault", None);
        app.clone().oneshot(request).await.unwrap();
    }
    // The first of the rest has a line too.
    assert_eq!(log.take().len(), super::quiet::MOST + 1);
    a_minute().await;
    let rest = log.take();
    assert_eq!(rest.len(), 1, "{rest:#?}");
    assert_eq!(rest[0]["again"], 199);
}
