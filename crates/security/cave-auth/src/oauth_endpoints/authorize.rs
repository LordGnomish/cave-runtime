// SPDX-License-Identifier: AGPL-3.0-or-later
// Source: keycloak/keycloak@26.8.4 services/.../oidc/endpoints/AuthorizationEndpoint.java
//
//! The `GET/POST /realms/{realm}/protocol/openid-connect/auth` endpoint.
//!
//! Keycloak's full flow performs IdP federation + browser-rendered login;
//! this port focuses on the *protocol-side* state machine that platform
//! teams need from a programmable IdP:
//! - parameter validation (`authz_request::validate`)
//! - PAR resolution (`request_uri=urn:ietf:params:oauth:request_uri:…`)
//! - prompt=none short-circuit (returns `login_required` redirect)
//! - authentication with the name and the password that the page of
//!   `sign_in.html` sends; the real upstream allows any registered
//!   `AuthenticationFlow` here. Whoever has to change the password first
//!   does it on the same page
//! - redirect-back with `code`+`state`, and with `iss` (RFC 9207) where the
//!   server knows its address ([`super::Issuer`])
//!
//! Both methods check the same things in the same order: realm, pushed
//! request, client, redirect address, and then the parameters. Nothing is
//! sent to an address before it is known to be one of the client.
//!
//! Not supported: the implicit and the hybrid flow and `response_type=none`
//! (answered with `unsupported_response_type`), request objects (`request`,
//! and a `request_uri` that is not a pushed one).
//!
//! Browser-rendered themes / cookie-based session resume are
//! intentionally out of scope (Keycloak's `themes/` package is
//! `[[skipped]]` in the parity manifest).

use axum::{
    Json, Router,
    extract::{Form, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use chrono::Utc;
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

use crate::address::Address;
use crate::somebody::Holder;

use super::{
    AuthorizationCode, Issuer, OAuthEndpointsState,
    authz_request::{
        AuthzError, AuthzRequest, ResponseKind, ValidatedAuthzRequest, require_challenge, validate,
    },
    pkce::PkceMethod,
    users::{Attempt, Checked},
};

const PAR_URI_PREFIX: &str = "urn:ietf:params:oauth:request_uri:";
const AUTH_CODE_TTL: i64 = 60;

impl AuthorizationCode {
    /// When the person signed in: it is issued with that.
    pub fn signed_in(&self) -> i64 {
        self.exp_unix - AUTH_CODE_TTL
    }
}

#[derive(Debug, Deserialize)]
pub struct AuthorizeQuery {
    pub client_id: Option<String>,
    pub redirect_uri: Option<String>,
    pub response_type: Option<String>,
    pub scope: Option<String>,
    pub state: Option<String>,
    pub nonce: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub prompt: Option<String>,
    pub max_age: Option<i64>,
    pub login_hint: Option<String>,
    pub request_uri: Option<String>,
    pub response_mode: Option<String>,
}

impl AuthorizeQuery {
    fn into_authz_request(self) -> AuthzRequest {
        AuthzRequest {
            client_id: self.client_id.unwrap_or_default(),
            redirect_uri: self.redirect_uri.unwrap_or_default(),
            response_type: self.response_type.unwrap_or_default(),
            scope: self.scope,
            state: self.state,
            nonce: self.nonce,
            code_challenge: self.code_challenge,
            code_challenge_method: self.code_challenge_method,
            prompt: self.prompt,
            max_age: self.max_age,
            login_hint: self.login_hint,
            request_uri: self.request_uri,
            response_mode: self.response_mode,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AuthorizeForm {
    pub username: Option<String>,
    pub password: Option<String>,
}

fn refused(reason: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, reason).into_response()
}

/// Checks a request up to the point where the user signs in. The error is
/// the answer: a page for what concerns the client or the address, a
/// redirect for the rest (RFC 6749 section 4.1.2.1).
async fn check(
    state: &OAuthEndpointsState,
    realm: &str,
    mut req: AuthzRequest,
) -> Result<ValidatedAuthzRequest, Response> {
    if !state.has_realm(realm).await {
        return Err((StatusCode::NOT_FOUND, "realm_not_found").into_response());
    }

    // PAR (RFC 9126 section 4): the stored request takes the place of this
    // one. It is good for one use, for its realm and for its client.
    if let Some(uri) = &req.request_uri {
        if !uri.starts_with(PAR_URI_PREFIX) {
            return Err(refused("request_uri is not supported"));
        }
        let pushed = state
            .par
            .take(uri)
            .await
            .filter(|record| record.realm == realm && Utc::now().timestamp() <= record.exp_unix)
            .filter(|record| req.client_id.is_empty() || req.client_id == record.client_id)
            .and_then(|record| Some((merge_par(&record.stored_request)?, record.client_id)))
            .filter(|(stored, client_id)| stored.client_id == *client_id);
        match pushed {
            Some((stored, _)) => req = stored,
            None => return Err(refused("unknown or expired request_uri")),
        }
    }

    let client = state
        .clients
        .get_by_client_id(realm, &req.client_id)
        .await
        .filter(|client| client.enabled)
        .ok_or_else(|| refused("unknown client_id"))?;
    if !client_allows_redirect(&client.redirect_uris, &req.redirect_uri) {
        return Err(refused("redirect_uri not allowed"));
    }

    let answer =
        |e: AuthzError, req: &AuthzRequest| error_redirect(e.error, &e.error_description, req);
    let validated = validate(req.clone()).map_err(|e| answer(e, &req))?;
    if validated.response_kinds != [ResponseKind::Code] {
        return Err(error_redirect(
            "unsupported_response_type",
            "response_type has to be code",
            &validated.raw,
        ));
    }
    require_challenge(&client, &validated).map_err(|e| answer(e, &req))?;
    // A realm of today's clients: the challenge goes through the browser, and
    // `plain` is the verifier itself (RFC 9700 section 2.1.1).
    let is_plain = matches!(validated.challenge, Some((_, PkceMethod::Plain)));
    if state.others.is_some() && is_plain {
        return Err(error_redirect(
            "invalid_request",
            "code_challenge_method has to be S256",
            &validated.raw,
        ));
    }
    // There is no session to resume, so without a prompt nobody is signed
    // in.
    let prompt = validated.raw.prompt.as_deref().unwrap_or_default();
    if prompt.split_whitespace().any(|value| value == "none") {
        return Err(error_redirect(
            "login_required",
            "no session",
            &validated.raw,
        ));
    }
    Ok(validated)
}

/// `GET /realms/{realm}/protocol/openid-connect/auth`
///
/// The page where somebody signs in, which sends its form to the `POST`
/// variant. It runs no script.
pub async fn authorize_get(
    State(state): State<OAuthEndpointsState>,
    Path(realm): Path<String>,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let validated = match check(&state, &realm, q.into_authz_request()).await {
        Ok(validated) => validated,
        Err(answer) => return answer,
    };

    page(&state, &validated, Asks::Password, None)
}

/// What the page asks for.
enum Asks<'a> {
    Password,
    /// The present password once more, and another one.
    Another {
        username: &'a str,
    },
}

const PAGE: &str = include_str!("sign_in.html");

/// The page, with what was wrong. It has nothing on it of what somebody has
/// typed, except a name whose password was right.
fn page(
    state: &OAuthEndpointsState,
    request: &ValidatedAuthzRequest,
    asks: Asks<'_>,
    wrong: Option<&str>,
) -> Response {
    let raw = &request.raw;
    let optional = |value: &Option<String>| value.clone().unwrap_or_default();
    let hidden: String = [
        ("client_id", raw.client_id.clone()),
        ("redirect_uri", raw.redirect_uri.clone()),
        ("response_type", raw.response_type.clone()),
        ("scope", optional(&raw.scope)),
        ("state", optional(&raw.state)),
        ("nonce", optional(&raw.nonce)),
        ("code_challenge", optional(&raw.code_challenge)),
        (
            "code_challenge_method",
            optional(&raw.code_challenge_method),
        ),
    ]
    .iter()
    .map(|(name, value)| {
        let value = html_escape(value);
        format!("<input name=\"{name}\" type=\"hidden\" value=\"{value}\">\n")
    })
    .collect();
    let field = |name: &str, label: &str, kind: &str, complete: &str| {
        format!(
            "<div class=\"field\"><label for=\"{name}\">{label}</label>\n\
             <input id=\"{name}\" name=\"{name}\" type=\"{kind}\" required \
             autocomplete=\"{complete}\"></div>\n"
        )
    };
    let (more, title, fields) = match asks {
        Asks::Password => {
            let of_request = optional(&raw.state);
            let more = state.others.as_ref();
            let more = more.map(|users| users.more(&hidden, &of_request));
            let fields = [
                field("username", "Username", "text", "username"),
                field("password", "Password", "password", "current-password"),
            ];
            (more.unwrap_or_default(), "Sign in", fields.concat())
        }
        Asks::Another { username } => {
            let name = html_escape(username);
            let fields = [
                "<p>This password is one that has to be changed. Choose your own.</p>\n".into(),
                format!(
                    "<input name=\"username\" type=\"hidden\" value=\"{name}\" \
                     autocomplete=\"username\">\n"
                ),
                field(
                    "password",
                    "Present password",
                    "password",
                    "current-password",
                ),
                field("new_password", "New password", "password", "new-password"),
                field("again", "The new one again", "password", "new-password"),
            ];
            (String::new(), "Change the password", fields.concat())
        }
    };
    let wrong = wrong.map(|text| {
        let text = html_escape(text);
        format!("<div class=\"error\" role=\"alert\">{text}</div>")
    });
    // The template is the server's own, so no value is looked at for marks.
    let mut html = String::new();
    let mut rest = PAGE;
    for (mark, text) in [
        ("<!-- wrong -->", wrong.as_deref().unwrap_or_default()),
        ("<!-- more -->", more.as_str()),
        ("<!-- hidden -->", hidden.as_str()),
        ("<!-- fields -->", fields.as_str()),
        ("<!-- title -->", title),
    ] {
        if let Some((before, after)) = rest.split_once(mark) {
            html = html + before + text;
            rest = after;
        }
    }
    html += rest;
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (StatusCode::OK, headers, html).into_response()
}

fn is_for_a_browser(headers: &HeaderMap) -> bool {
    let accepts = headers.get(header::ACCEPT).and_then(|a| a.to_str().ok());
    accepts.is_some_and(|accepts| accepts.contains("text/html"))
}

/// Who has signed in, or the answer to somebody who has not.
async fn authenticate(
    state: &OAuthEndpointsState,
    realm: &str,
    request: &ValidatedAuthzRequest,
    form: &HashMap<String, String>,
    from: Address,
    browser: bool,
) -> Result<(String, Option<Holder>), Response> {
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    let (username, password) = (field("username"), field("password"));
    let Some(users) = &state.others else {
        return match state.sign_in(realm, username, password).await? {
            Some(user) => Ok((user.id.to_string(), None)),
            None => Err((StatusCode::UNAUTHORIZED, "invalid_credentials").into_response()),
        };
    };
    let new_password = form.get("new_password").map(String::as_str);
    let differ = new_password.is_some_and(|new| new != field("again"));
    let attempt = Attempt {
        username,
        password,
        new_password: new_password.filter(|_| !differ),
        from,
    };
    let (status, text, again, asks) = match users.check(attempt).await {
        Checked::Right { sub, holder } => return Ok((sub, holder)),
        Checked::ChangeIt(wrong) => {
            let wrong = match differ {
                true => Some("the new password and the one below it are not the same".into()),
                false => wrong,
            };
            let status = match wrong {
                Some(_) => StatusCode::BAD_REQUEST,
                None => StatusCode::OK,
            };
            (status, wrong, None, Asks::Another { username })
        }
        Checked::No {
            status,
            text,
            again,
        } => (status, Some(text), again, Asks::Password),
    };
    let is_change = matches!(asks, Asks::Another { .. });
    let mut answer = match browser || is_change {
        true => page(state, request, asks, text.as_deref()),
        false => Json(serde_json::json!({ "error": text })).into_response(),
    };
    *answer.status_mut() = status;
    if let Some(seconds) = again {
        answer
            .headers_mut()
            .insert(header::RETRY_AFTER, seconds.into());
    }
    Err(answer)
}

/// `POST /realms/{realm}/protocol/openid-connect/auth`
///
/// Credentials POST that returns the redirect-back response with `code`.
///
/// The parameters come back from the form of the GET request, through the
/// browser, and are checked like new ones. That holds for a pushed request
/// too, which the GET request has used up: what the user agent changes in
/// the form is not compared with what the client had pushed.
pub async fn authorize_post(
    State(state): State<OAuthEndpointsState>,
    Path(realm): Path<String>,
    Query(q): Query<AuthorizeQuery>,
    from: Address,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    // Hidden form fields override the (often empty) query string.
    let mut q = q.into_authz_request();
    if let Some(v) = form.get("client_id") {
        if !v.is_empty() {
            q.client_id = v.clone();
            // The form has the parameters of the pushed request.
            q.request_uri = None;
        }
    }
    if let Some(v) = form.get("redirect_uri") {
        if !v.is_empty() {
            q.redirect_uri = v.clone();
        }
    }
    if let Some(v) = form.get("response_type") {
        if !v.is_empty() {
            q.response_type = v.clone();
        }
    }
    if let Some(v) = form.get("scope") {
        q.scope = Some(v.clone());
    }
    if let Some(v) = form.get("state") {
        q.state = Some(v.clone());
    }
    if let Some(v) = form.get("nonce") {
        q.nonce = Some(v.clone());
    }
    if let Some(v) = form.get("prompt") {
        q.prompt = Some(v.clone());
    }
    if let Some(v) = form.get("response_mode") {
        q.response_mode = Some(v.clone());
    }
    // The form has an empty field for a parameter that was not there.
    if let Some(v) = form.get("code_challenge").filter(|v| !v.is_empty()) {
        q.code_challenge = Some(v.clone());
    }
    if let Some(v) = form.get("code_challenge_method").filter(|v| !v.is_empty()) {
        q.code_challenge_method = Some(v.clone());
    }

    let validated = match check(&state, &realm, q).await {
        Ok(validated) => validated,
        Err(answer) => return answer,
    };

    let browser = is_for_a_browser(&headers);
    let who = authenticate(&state, &realm, &validated, &form, from, browser).await;
    let (user_sub, holder) = match who {
        Ok(who) => who,
        Err(answer) => return answer,
    };

    // Mint authorization code.
    let code = Uuid::new_v4().to_string();
    let now = Utc::now().timestamp();
    state
        .codes
        .put(AuthorizationCode {
            code: code.clone(),
            realm: realm.clone(),
            client_id: validated.raw.client_id.clone(),
            user_sub,
            redirect_uri: validated.raw.redirect_uri.clone(),
            // `openid` has to be asked for (OpenID Connect Core section 3.1.2.1).
            scope: validated.raw.scope.clone().unwrap_or_default(),
            state: validated.raw.state.clone(),
            nonce: validated.raw.nonce.clone(),
            code_challenge: validated.challenge.as_ref().map(|(c, _)| c.clone()),
            code_challenge_method: validated.challenge.as_ref().map(|(_, m)| *m),
            holder,
            exp_unix: now + AUTH_CODE_TTL,
        })
        .await;

    // Build redirect URI.
    let separator = separator(&validated.raw.redirect_uri);
    let mut params = vec![format!("code={}", urlencoding::encode(&code))];
    if let Some(st) = validated.raw.state.as_deref() {
        params.push(format!("state={}", urlencoding::encode(st)));
    }
    let redirect = format!(
        "{}{}{}",
        validated.raw.redirect_uri,
        separator,
        params.join("&")
    );
    Redirect::to(&redirect).into_response()
}

/// What stands between an address and the parameters added to it: a query
/// the address has is kept (RFC 6749 section 3.1.2).
fn separator(address: &str) -> char {
    if address.contains('?') { '&' } else { '?' }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The parameters that an answer adds to the address of the client, and those
/// of the other flows (`RedirectUtils.FORBIDDEN_OIDC_PARAMS`).
const OF_THE_ANSWER: [&str; 11] = [
    "code",
    "id_token",
    "access_token",
    "token_type",
    "expires_in",
    "state",
    "iss",
    "error",
    "error_description",
    "session_state",
    "response",
];

fn client_allows_redirect(allow: &[String], r: &str) -> bool {
    let query = r.split_once('?').map_or("", |(_, query)| query);
    let is_of_the_answer =
        |name: &str| OF_THE_ANSWER.iter().any(|of| of.eq_ignore_ascii_case(name));
    let fields = serde_urlencoded::from_str::<Vec<(String, String)>>(query);
    let is_plain = fields.is_ok_and(|all| !all.iter().any(|(name, _)| is_of_the_answer(name)));
    if r.contains('#') || !is_plain {
        return false;
    }
    // Exactly as it is registered, except that an address of this computer can
    // have any port (`RedirectUtils`, RFC 8252 section 7.3).
    let without_port = without_loopback_port(r);
    allow
        .iter()
        .any(|a| a == r || without_port.as_ref() == Some(a))
}

/// `http://127.0.0.1:4711/cb` without the port, and `None` for what is not at
/// this computer.
fn without_loopback_port(address: &str) -> Option<String> {
    ["http://127.0.0.1", "http://[::1]", "http://localhost"]
        .iter()
        .find_map(|here| {
            let rest = address.strip_prefix(here)?.strip_prefix(':')?;
            let (port, path) = rest.split_at(rest.find('/')?);
            port.parse::<u16>().ok()?;
            port.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| format!("{here}{path}"))
        })
}

fn merge_par(stored_query: &str) -> Option<AuthzRequest> {
    let parsed: AuthorizeQuery = serde_urlencoded::from_str(stored_query).ok()?;
    Some(parsed.into_authz_request())
}

/// An error for the client. The address of `req` has to be checked before.
fn error_redirect(error: &'static str, desc: &str, req: &AuthzRequest) -> Response {
    let separator = separator(&req.redirect_uri);
    let mut params = vec![
        format!("error={}", urlencoding::encode(error)),
        format!("error_description={}", urlencoding::encode(desc)),
    ];
    if let Some(s) = req.state.as_deref() {
        params.push(format!("state={}", urlencoding::encode(s)));
    }
    let url = format!("{}{}{}", req.redirect_uri, separator, params.join("&"));
    Redirect::to(&url).into_response()
}

/// Says in an answer to the client from which realm it is, and that no cache
/// keeps it.
async fn says_from_whom(request: Request, next: Next) -> Response {
    let issuer = request.extensions().get::<Issuer>().cloned();
    let mut answer = next.run(request).await;
    // Every address that this endpoint leads to is one of a client, and has at
    // least one parameter.
    let headers = answer.headers_mut();
    let Some(to) = headers.get(header::LOCATION) else {
        return answer;
    };
    if let (Some(Issuer(issuer)), Ok(to)) = (issuer, to.to_str()) {
        let to = format!("{to}&iss={}", urlencoding::encode(&issuer));
        if let Ok(to) = to.parse() {
            headers.insert(header::LOCATION, to);
        }
    }
    let not_kept = HeaderValue::from_static("no-store");
    headers.insert(header::CACHE_CONTROL, not_kept);
    answer
}

pub fn router(state: OAuthEndpointsState) -> Router {
    Router::new()
        .route(
            "/realms/{realm}/protocol/openid-connect/auth",
            get(authorize_get).post(authorize_post),
        )
        .layer(middleware::from_fn(says_from_whom))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycloak::{
        client::{ClientStore, CreateClientRequest},
        realm::{RealmRequest, RealmStore},
        user::{CreateUserRequest, UserStore},
    };
    use axum::body::Body;
    use tower::ServiceExt;

    async fn setup() -> (Router, OAuthEndpointsState) {
        let realms = RealmStore::new();
        realms
            .create(RealmRequest {
                id: "myrealm".into(),
                display_name: None,
                enabled: None,
                ssl_required: None,
                registration_allowed: None,
                login_with_email_allowed: None,
                duplicate_emails_allowed: None,
                access_token_lifespan: None,
                sso_session_idle_timeout: None,
            })
            .await
            .unwrap();

        let users = UserStore::new();
        users
            .create(
                "myrealm",
                CreateUserRequest {
                    username: "alice".into(),
                    email: Some("a@x".into()),
                    email_verified: Some(true),
                    first_name: None,
                    last_name: None,
                    enabled: Some(true),
                    attributes: None,
                    password: Some("hunter2".into()),
                },
            )
            .await
            .unwrap();

        let clients = ClientStore::new();
        clients
            .create(
                "myrealm",
                CreateClientRequest {
                    client_id: "app".into(),
                    name: None,
                    description: None,
                    enabled: Some(true),
                    public_client: Some(true),
                    secret: None,
                    redirect_uris: Some(vec!["https://app.example/cb".into()]),
                    web_origins: None,
                    protocol: None,
                },
            )
            .await
            .unwrap();

        let state = OAuthEndpointsState::new(realms, clients, users);
        let app = router(state.clone());
        (app, state)
    }

    // upstream: keycloak/keycloak RedirectUtils.java, RFC 8252 section 7.3.
    #[test]
    fn an_address_of_this_computer_has_any_port() {
        let allowed = [
            "http://127.0.0.1/cb".to_owned(),
            "http://[::1]/cb".into(),
            "https://app.example/cb".into(),
        ];
        for (address, is_allowed) in [
            ("http://127.0.0.1/cb", true),
            ("http://127.0.0.1:4711/cb", true),
            ("http://[::1]:1/cb", true),
            ("http://127.0.0.1:4711/other", false),
            ("http://127.0.0.1:4711/cb?x=1", false),
            ("http://127.0.0.1:/cb", false),
            ("http://127.0.0.1:+1/cb", false),
            ("http://127.0.0.1:70000/cb", false),
            ("http://127.0.0.1:1@www.example.org/cb", false),
            ("http://127.0.0.1.example.org:1/cb", false),
            ("https://127.0.0.1:4711/cb", false),
            ("http://localhost:4711/cb", false),
            ("https://app.example:443/cb", false),
        ] {
            assert_eq!(
                client_allows_redirect(&allowed, address),
                is_allowed,
                "{address}"
            );
        }
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:getRendersLoginForm
    #[tokio::test]
    async fn authorize_get_renders_login_form() {
        let (app, _) = setup().await;
        let uri = "/realms/myrealm/protocol/openid-connect/auth?client_id=app&redirect_uri=https://app.example/cb&response_type=code&scope=openid&state=xyz&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("<form"));
        assert!(html.contains("name=\"username\""));
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:getUnknownRealm404
    #[tokio::test]
    async fn authorize_get_unknown_realm_404() {
        let (app, _) = setup().await;
        let uri = "/realms/nope/protocol/openid-connect/auth?client_id=app&redirect_uri=https://app.example/cb&response_type=code&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:postEmitsAuthorizationCode
    #[tokio::test]
    async fn authorize_post_emits_code_redirect() {
        let (app, state) = setup().await;
        let uri = "/realms/myrealm/protocol/openid-connect/auth?client_id=app&redirect_uri=https://app.example/cb&response_type=code&scope=openid&state=xyz&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        let body = "username=alice&password=hunter2";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let loc = resp.headers().get("location").unwrap().to_str().unwrap();
        assert!(loc.starts_with("https://app.example/cb?code="));
        assert!(loc.contains("state=xyz"));
        assert_eq!(state.codes.len().await, 1);
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:postBadPassword401
    #[tokio::test]
    async fn authorize_post_bad_password_rejects() {
        let (app, _) = setup().await;
        let uri = "/realms/myrealm/protocol/openid-connect/auth?client_id=app&redirect_uri=https://app.example/cb&response_type=code&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        let body = "username=alice&password=wrong";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:rejectsRedirectUriNotInWhitelist
    #[tokio::test]
    async fn authorize_get_rejects_unknown_redirect_uri() {
        let (app, _) = setup().await;
        let uri = "/realms/myrealm/protocol/openid-connect/auth?client_id=app&redirect_uri=https://evil/cb&response_type=code";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:promptNoneReturnsLoginRequired
    #[tokio::test]
    async fn prompt_none_returns_login_required_redirect() {
        let (app, _) = setup().await;
        let uri = "/realms/myrealm/protocol/openid-connect/auth?client_id=app&redirect_uri=https://app.example/cb&response_type=code&prompt=none&state=zzz&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let loc = resp.headers().get("location").unwrap().to_str().unwrap();
        assert!(loc.contains("error=login_required"));
        assert!(loc.contains("state=zzz"));
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:invalidResponseTypeRedirectsError
    #[tokio::test]
    async fn invalid_response_type_is_an_error_for_the_client() {
        let (app, _) = setup().await;
        let uri = "/realms/myrealm/protocol/openid-connect/auth?client_id=app&redirect_uri=https://app.example/cb&response_type=trash&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let loc = resp.headers().get("location").unwrap().to_str().unwrap();
        assert!(loc.starts_with("https://app.example/cb?error=unsupported_response_type&"));
    }

    // upstream: keycloak/keycloak AuthorizationEndpointTest.java:parRequestUriResolves
    #[tokio::test]
    async fn par_request_uri_is_resolved() {
        let (app, state) = setup().await;
        let par_uri = format!("{}{}", PAR_URI_PREFIX, Uuid::new_v4());
        state.par.put(super::super::ParRecord {
            request_uri: par_uri.clone(),
            client_id: "app".into(),
            realm: "myrealm".into(),
            stored_request: "client_id=app&redirect_uri=https://app.example/cb&response_type=code&scope=openid&state=fromPar&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256".into(),
            exp_unix: Utc::now().timestamp() + 60,
        }).await;
        let url = format!(
            "/realms/myrealm/protocol/openid-connect/auth?request_uri={}",
            urlencoding::encode(&par_uri)
        );
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(url)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // PAR is consumed.
        assert_eq!(state.par.len().await, 0);
        // Login form rendered for the merged params.
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
