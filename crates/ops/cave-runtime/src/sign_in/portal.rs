// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How a browser gets a session, as `docs/adr/ADR-PORTAL-AUTH-001.md` has it:
//! OpenID Connect with an authorization code and PKCE (RFC 7636).
//!
//! 1. A page without a session leads to `/auth/login`. That keeps in a cookie
//!    which browser has begun, and leads to the authorization endpoint of the
//!    realm.
//! 2. There is the form of `cave_auth::oauth_endpoints::authorize`, which asks
//!    [`SignIn`] whether the name and the password are right, and leads to
//!    `/auth/callback` with a code.
//! 3. The callback redeems the code, begins a session and leads to the page
//!    that was asked for.
//!
//! The realm is in this program, so the portal redeems the code with a call and
//! not with a request. [`token`] is the same for a request.

use super::session::{self, Begun, cookie};
use super::{Address, Refused, SignIn};
use crate::front_door::host;
use axum::extract::{Form, Path, Query, Request, State};
use axum::http::uri::Uri;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use cave_auth::cookies::Cookies;
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::keycloak::client::{ClientStore, CreateClientRequest};
use cave_auth::keycloak::realm::{RealmRequest, RealmStore};
use cave_auth::keycloak::user::UserStore;
use cave_auth::oauth_endpoints::id_token::{IdTokens, about};
use cave_auth::oauth_endpoints::{
    AuthorizationCode, CodeRedemption, Issuer, OAuthEndpointsState, authorize,
};
use cave_auth::oidc::{AuthorizationRequest, PkceVerifier};
use cave_auth::people::Holder;
use chrono::Utc;
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt::Display;
use std::sync::Arc;
use uuid::Uuid;

const REALM: &str = "cave-runtime";
/// The portal, as a client of the realm. It has no secret: everything it has is
/// in this program, and PKCE says that the code comes from where it was asked
/// for.
const PORTAL: &str = "portal";
pub const LOGIN: &str = "/auth/login";
pub const CALLBACK: &str = "/auth/callback";
pub const LOGOUT: &str = "/auth/logout";
/// What a browser asks for by itself.
pub const ICON: &str = "/favicon.ico";

/// What the browser keeps between the steps 1 and 3. The name ends with `state`:
/// each tab can begin a sign-in, and one does not take the place of another. It
/// has the prefix of the cookies of a session, which is for the whole host.
pub(super) const BEGUN: &str = "__Host-cave_sign_in_";
/// How much of that it keeps, in bytes. The oldest goes for a new one: a proxy
/// takes no more than some thousand in a line.
const ROOM: usize = 4 * 1024;
/// The longest address of a page that somebody comes back to. A browser takes no
/// cookie with more than 4096 bytes.
const LONGEST_PAGE: usize = 2 * 1024;
/// How long somebody can take to sign in.
const TIME_TO_SIGN_IN: i64 = 60 * 60;

#[derive(Clone)]
struct Realm {
    server: Arc<SignIn>,
    endpoints: OAuthEndpointsState,
    id_tokens: Arc<IdTokens>,
}

impl Realm {
    /// Ends what a code has begun that somebody sends once more. The codes are in
    /// the memory of this server: another one knows nothing of them.
    async fn used_again(&self, code: &str) {
        if let Some(session) = self.endpoints.codes.begun_by(code).await {
            self.end(session).await;
        }
    }

    async fn end(&self, session: Uuid) {
        let Some(people) = self.server.gate.people() else {
            return;
        };
        tracing::warn!("a code came twice, and what it had begun has ended");
        if let Err(error) = people.end(session).await {
            tracing::error!(%error, "a session goes on that has to end");
        }
    }

    /// Begins the session for a code that was right.
    async fn begin(&self, code: &AuthorizationCode, from: Address) -> Result<Begun, Refused> {
        let begun = self.server.session_for(code, from).await?;
        if let Some(session) = begun.session
            && !self.endpoints.codes.has_begun(&code.code, session).await
        {
            // It has come again while this session was written.
            self.end(session).await;
            return Err(Refused::Wrong);
        }
        Ok(begun)
    }
}

/// Where the portal is, from the point of view of the browsers.
fn callbacks(server: &SignIn) -> Vec<String> {
    let here = ["http://127.0.0.1", "http://[::1]", "http://localhost"].map(str::to_owned);
    let named = server.origins().with_https().map(str::to_owned);
    let all = here.into_iter().chain(named);
    all.map(|origin| origin + CALLBACK).collect()
}

/// The realm of the people of this server, with the portal as its client.
fn realm(server: &Arc<SignIn>) -> anyhow::Result<OAuthEndpointsState> {
    let (realms, clients) = (RealmStore::new(), ClientStore::new());
    let new = RealmRequest {
        id: REALM.into(),
        display_name: None,
        enabled: None,
        ssl_required: None,
        registration_allowed: None,
        login_with_email_allowed: None,
        duplicate_emails_allowed: None,
        access_token_lifespan: None,
        sso_session_idle_timeout: None,
    };
    let portal = CreateClientRequest {
        client_id: PORTAL.into(),
        name: None,
        description: None,
        enabled: Some(true),
        public_client: Some(true),
        secret: None,
        redirect_uris: Some(callbacks(server)),
        web_origins: None,
        protocol: None,
    };
    let made = async {
        let realm = realms.create(new).await.map(drop);
        let realm = realm.map_err(|e| anyhow::anyhow!("the realm of the people: {e:?}"));
        let portal = clients.create(REALM, portal).await.map(drop);
        realm.and(portal.map_err(|e| anyhow::anyhow!("the portal as a client: {e:?}")))
    };
    // Nobody else has the stores yet, so there is nothing to wait for.
    let made = made.now_or_never();
    made.unwrap_or_else(|| anyhow::bail!("the realm of the people is not ready"))?;
    let endpoints = OAuthEndpointsState::new(realms, clients, UserStore::new());
    Ok(endpoints.with_users(server.clone()))
}

pub fn router(server: Arc<SignIn>) -> anyhow::Result<Router> {
    let endpoints = realm(&server)?;
    let back = middleware::from_fn_with_state(server.clone(), back_to_here);
    let realm = Realm {
        id_tokens: Arc::new(IdTokens::new(server.gate.key())),
        endpoints: endpoints.clone(),
        server,
    };
    let own = Router::new()
        .route(LOGIN, get(login))
        .route(CALLBACK, get(callback))
        .route(LOGOUT, post(logout))
        .route(ICON, get(no_icon))
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/realms/{realm}/protocol/openid-connect/certs", get(certs))
        .route("/realms/{realm}/protocol/openid-connect/token", post(token))
        .with_state(realm);
    Ok(own.merge(authorize::router(endpoints).layer(back)))
}

/// The realm leads a browser back to the address where it is: the portal is at
/// no other one.
async fn back_to_here(
    State(server): State<Arc<SignIn>>,
    mut request: Request,
    next: Next,
) -> Response {
    let here = origin(&server, request.uri(), request.headers());
    if let Some(here) = &here {
        request.extensions_mut().insert(Issuer(here.clone()));
    }
    let here = here.map(|here| format!("{here}{CALLBACK}?"));
    let answer = next.run(request).await;
    let to = answer.headers().get(header::LOCATION);
    let to = to.map(|to| to.to_str().unwrap_or_default());
    match to.is_none_or(|to| here.is_some_and(|here| to.starts_with(&here))) {
        true => answer,
        false => (StatusCode::BAD_REQUEST, "redirect_uri not allowed").into_response(),
    }
}

/// The scheme, the host and the port the browser has for this server, if it
/// keeps a cookie with `Secure` there: with `https`, and at this computer.
pub(super) fn origin(server: &SignIn, uri: &Uri, headers: &HeaderMap) -> Option<String> {
    let host = host(uri, headers)?;
    if server.origins().scheme_for(&host) == "https" {
        return Some(format!("https://{host}").to_ascii_lowercase());
    }
    let is_here = matches!(host.host(), "127.0.0.1" | "[::1]" | "localhost");
    is_here.then(|| format!("http://{host}"))
}

pub(super) fn nowhere() -> Response {
    let text = "Browsers keep a sign-in only for https, and for http://127.0.0.1 and \
                http://localhost on the computer of the server. Put a proxy with a certificate in \
                front of the server, and name its address, like https://portal.example.com, in \
                CAVE_ALLOWED_ORIGINS.";
    said(StatusCode::BAD_REQUEST, "Nobody can sign in here", text)
}

/// A small page. `text` is one of the server's own.
pub(super) fn said(status: StatusCode, title: &str, text: &str) -> Response {
    let page = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"UTF-8\"><title>{title}</title>\
         <style>body{{font-family:sans-serif;max-width:36em;margin:4em auto}}</style></head>\
         <body><h1>{title}</h1><p>{text}</p><p><a href=\"{LOGIN}\">Sign in</a></p></body></html>\n"
    );
    (status, Html(page)).into_response()
}

/// A page that goes to `to`, which is an address of this server that
/// [`login_for`] has made: nothing in it ends the attribute.
pub(super) fn ask_again(to: &str) -> Response {
    let page = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"UTF-8\">\
         <meta http-equiv=\"refresh\" content=\"0;url={to}\"><title>CAVE Runtime</title></head>\
         <body><p><a href=\"{to}\">Go on</a></p></body></html>\n"
    );
    ([(header::CACHE_CONTROL, "no-store")], Html(page)).into_response()
}

/// A redirect with the status that the ADR names.
pub fn found(to: &str) -> Response {
    let Ok(to) = HeaderValue::from_str(to) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

/// Whether `page` is one of this server that somebody can go to. A browser
/// takes `/\` and `//` for the beginning of another host.
pub fn is_a_page_here(page: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_graphic() && b != b'\\';
    let is_part_of = |path: &str| page.starts_with(path);
    page.starts_with('/')
        && !page.starts_with("//")
        && page.len() <= LONGEST_PAGE
        && page.bytes().all(is_plain)
        && !is_part_of("/auth/")
        && !is_part_of("/realms/")
}

/// Where somebody goes who has not asked for a page.
pub(super) fn own_page(claims: &JwtClaims) -> String {
    let tenant = claims.tenant_id.as_deref();
    let is_tenant_admin = claims.roles.iter().any(|role| role == "tenant_admin");
    match tenant.filter(|_| is_tenant_admin) {
        Some(tenant) => format!("/t/{}/dashboard", urlencode(tenant)),
        None => "/".into(),
    }
}

pub(super) fn urlencode(text: &str) -> String {
    let one = |byte: u8| match byte {
        b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => char::from(b).to_string(),
        b => format!("%{b:02X}"),
    };
    text.bytes().map(one).collect()
}

/// The address that begins the sign-in for `page`.
pub fn login_for(page: &str) -> String {
    format!("{LOGIN}?page={}", urlencode(page))
}

/// What a browser keeps while somebody signs in.
#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    pub origin: String,
    pub page: Option<String>,
    /// Who links an account at a provider with it ([`super::outside`]).
    #[serde(default)]
    pub link: Option<Holder>,
    until: i64,
}

impl Pending {
    pub fn new(
        verifier: PkceVerifier,
        origin: String,
        page: Option<String>,
        link: Option<Holder>,
    ) -> Self {
        Self {
            state: Uuid::new_v4().to_string(),
            nonce: Uuid::new_v4().to_string(),
            verifier: verifier.0,
            origin,
            page,
            link,
            until: Utc::now().timestamp() + TIME_TO_SIGN_IN,
        }
    }

    /// The one with `state`, if this browser has begun it and it is not too late.
    pub fn kept(kind: &str, state: &str, headers: &HeaderMap, keys: &Cookies) -> Option<Self> {
        let now = Utc::now().timestamp();
        let name = format!("{kind}{state}");
        let text = cookie(headers, &name).and_then(|value| keys.open(&name, value, now))?;
        let kept: Self = serde_json::from_str(&text).ok()?;
        (kept.until > now && kept.state == state).then_some(kept)
    }

    /// `Lax`: a realm elsewhere leads back to the callback from its own site.
    pub fn cookie(&self, kind: &str, keys: &Cookies) -> String {
        let name = format!("{kind}{}", self.state);
        let value = json!(self).to_string();
        let value = keys.seal(&name, &value, Utc::now().timestamp());
        format!("{name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={TIME_TO_SIGN_IN}")
    }

    pub fn forget(&self, kind: &str, answer: &mut Response) {
        forget(kind, &self.state, answer);
    }

    /// Takes the oldest ones out of the browser, so that there is room for one
    /// that has `kept` bytes.
    pub fn make_room(kind: &str, headers: &HeaderMap, mut kept: usize, answer: &mut Response) {
        // A browser sends the oldest first (RFC 6265, section 5.4).
        for (name, value) in session::cookies_in(headers).into_iter().rev() {
            let state = name.strip_prefix(kind).map(Uuid::parse_str);
            if let Some(Ok(state)) = state {
                kept += name.len() + value.len();
                if kept > ROOM {
                    forget(kind, state, answer);
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Asked {
    page: Option<String>,
}

/// Takes out of the browser what it keeps for the sign-in with `state`.
fn forget(kind: &str, state: impl Display, answer: &mut Response) {
    let over = format!("{kind}{state}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0");
    session::add_cookie(answer, &over);
}

async fn login(
    State(realm): State<Realm>,
    claims: Option<Extension<JwtClaims>>,
    uri: Uri,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    let page = asked.page.filter(|page| is_a_page_here(page));
    if let Some(Extension(claims)) = claims {
        return found(&page.unwrap_or_else(|| own_page(&claims)));
    }
    // A link on another site: the browser has left the cookie out. When the
    // server's own page asks once more, it sends it.
    let site = headers.get("sec-fetch-site").map(HeaderValue::as_bytes);
    if site == Some(b"cross-site") {
        let to = page.map_or_else(|| LOGIN.into(), |page| login_for(&page));
        return ask_again(&to);
    }
    let Some(origin) = origin(&realm.server, &uri, &headers) else {
        return nowhere();
    };
    let verifier = PkceVerifier::new();
    let callback = format!("{origin}{CALLBACK}");
    let challenge = verifier.challenge();
    let begun = Pending::new(verifier, origin.clone(), page, None);
    let request = AuthorizationRequest {
        state: begun.state.clone(),
        nonce: Some(begun.nonce.clone()),
        ..AuthorizationRequest::new(PORTAL.into(), callback, "openid".into(), &challenge)
    };
    let query = request.to_query_string();
    let mut answer = found(&format!(
        "{origin}/realms/{REALM}/protocol/openid-connect/auth?{query}"
    ));
    let cookie = begun.cookie(BEGUN, &realm.server.cookies);
    session::add_cookie(&mut answer, &cookie);
    Pending::make_room(BEGUN, &headers, cookie.len(), &mut answer);
    answer
}

#[derive(Deserialize)]
struct Answered {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    /// Whose answer it is (RFC 9207).
    #[serde(default)]
    iss: String,
}

async fn callback(
    State(realm): State<Realm>,
    from: Address,
    headers: HeaderMap,
    Query(answered): Query<Answered>,
) -> Response {
    let now = Utc::now().timestamp();
    let begun = Pending::kept(BEGUN, &answered.state, &headers, &realm.server.cookies);
    let again = |status| {
        let text = "This browser has not begun this sign-in, or it was too long ago.";
        said(status, "The sign-in begins again", text)
    };
    let Some(begun) = begun.filter(|begun| begun.origin == answered.iss) else {
        return again(StatusCode::BAD_REQUEST);
    };
    let callback = format!("{}{CALLBACK}", begun.origin);
    let redemption = CodeRedemption {
        code: &answered.code,
        realm: REALM,
        client_id: PORTAL,
        redirect_uri: &callback,
        code_verifier: Some(&begun.verifier),
    };
    let code = realm.endpoints.codes.redeem(&redemption, now).await;
    if code.is_err() {
        realm.used_again(&answered.code).await;
    }
    let code = code
        .ok()
        .filter(|code| code.nonce.as_ref() == Some(&begun.nonce));
    let Some(code) = code else {
        return again(StatusCode::BAD_REQUEST);
    };
    let session = match realm.begin(&code, from).await {
        Ok(session) => session,
        // The person has changed a moment ago.
        Err(Refused::Wrong) => return again(StatusCode::BAD_REQUEST),
        Err(refused) => {
            let title = "Nobody is signed in";
            return said(refused.status(), title, &refused.text());
        }
    };
    let page = begun.page.clone();
    let page = page.unwrap_or_else(|| own_page(&session.claims));
    let mut answer = found(&page);
    session::put(&realm.server.cookies, &session, &mut answer);
    begun.forget(BEGUN, &mut answer);
    answer
}

/// The portal has none. A browser asks again after a day.
async fn no_icon() -> Response {
    let kept = [(header::CACHE_CONTROL, "max-age=86400")];
    (StatusCode::NO_CONTENT, kept).into_response()
}

/// Ends the session, which is the one of the realm as well: the realm keeps
/// nobody signed in by itself.
async fn logout(State(realm): State<Realm>, mine: Option<Extension<Holder>>) -> Response {
    let session = mine.and_then(|Extension(holder)| holder.session);
    let ended = match (session, realm.server.gate.people()) {
        (Some(session), Some(people)) => people.end(session).await,
        _ => Ok(()),
    };
    let mut answer = match ended {
        Ok(()) => found(LOGIN),
        Err(error) => {
            tracing::error!(%error, "a session goes on that somebody has ended");
            let error = "The server could not end the session, and it goes on until its time is \
                         over; the reason is in the log of the server";
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            (status, Json(json!({ "error": error }))).into_response()
        }
    };
    session::take_away(&mut answer);
    answer
}

// ── The realm, for whoever asks with a request ──────────────────────────────

async fn discovery(State(realm): State<Realm>, uri: Uri, headers: HeaderMap) -> Response {
    match origin(&realm.server, &uri, &headers) {
        Some(origin) => Json(about(&origin, REALM)).into_response(),
        None => {
            let error = "the realm is at an address with https that CAVE_ALLOWED_ORIGINS names, \
                         and at the computer of the server";
            (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response()
        }
    }
}

async fn certs(State(realm): State<Realm>, Path(name): Path<String>) -> Response {
    match name == REALM {
        true => Json(realm.id_tokens.keys()).into_response(),
        false => StatusCode::NOT_FOUND.into_response(),
    }
}

/// RFC 6749, section 4.1.3.
#[derive(Deserialize)]
struct Grant {
    #[serde(default)]
    grant_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code: String,
    code_verifier: Option<String>,
}

async fn token(
    State(realm): State<Realm>,
    Path(name): Path<String>,
    from: Address,
    uri: Uri,
    headers: HeaderMap,
    Form(grant): Form<Grant>,
) -> Response {
    let answer = |status: StatusCode, body: serde_json::Value| {
        (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
    };
    let refused = |error: &str| answer(StatusCode::BAD_REQUEST, json!({ "error": error }));
    if grant.grant_type != "authorization_code" {
        return refused("unsupported_grant_type");
    }
    let Some(origin) = origin(&realm.server, &uri, &headers) else {
        return refused("invalid_request");
    };
    let now = Utc::now().timestamp();
    let redemption = CodeRedemption {
        code: &grant.code,
        realm: &name,
        client_id: &grant.client_id,
        redirect_uri: &grant.redirect_uri,
        code_verifier: grant.code_verifier.as_deref(),
    };
    let code = match realm.endpoints.codes.redeem(&redemption, now).await {
        Ok(code) => code,
        Err(error) => {
            realm.used_again(&grant.code).await;
            return refused(error);
        }
    };
    let session = match realm.begin(&code, from).await {
        Ok(session) => session,
        Err(Refused::Wrong) => return refused("invalid_grant"),
        Err(refused) => return refused.into_response(),
    };
    let lasts = session.ends() - now;
    let mut body = json!({
        "access_token": session.token,
        "token_type": "Bearer",
        "expires_in": lasts,
    });
    if !code.scope.is_empty() {
        body["scope"] = code.scope.clone().into();
    }
    if code.scope.split_whitespace().any(|scope| scope == "openid") {
        let mut claims = json!({
            "iss": origin,
            "sub": code.user_sub,
            "aud": code.client_id,
            "exp": now + lasts.min(5 * 60),
            "iat": now,
            "auth_time": code.signed_in(),
            "preferred_username": session.claims.sub,
            "email": session.claims.email,
        });
        // The page of the sign-in sends an empty one for none.
        if let Some(nonce) = code.nonce.filter(|nonce| !nonce.is_empty()) {
            claims["nonce"] = nonce.into();
        }
        body["id_token"] = realm.id_tokens.sign(&claims).into();
    }
    answer(StatusCode::OK, body)
}

impl SignIn {
    /// Begins the session for a code that was right.
    async fn session_for(&self, code: &AuthorizationCode, from: Address) -> Result<Begun, Refused> {
        let Some(holder) = &code.holder else {
            return self.session_of_developer(&code.user_sub);
        };
        session::begin(self, holder, from).await
    }

    #[cfg(feature = "developer-mode")]
    fn session_of_developer(&self, sub: &str) -> Result<Begun, Refused> {
        let claims = crate::portal::developers::claims(sub).ok_or(Refused::Nobody)?;
        let token = self.gate.key().sign(&claims).map_err(super::not_issued)?;
        Ok(Begun {
            session: None,
            key: claims.sub.clone(),
            claims,
            token,
        })
    }

    #[cfg(not(feature = "developer-mode"))]
    fn session_of_developer(&self, _: &str) -> Result<Begun, Refused> {
        Err(Refused::Nobody)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_one_of_this_server() {
        for page in [
            "/",
            "/admin/vault?tab=1",
            "/a%20b",
            "/authors",
            "/t/acme/dashboard#x",
        ] {
            assert!(is_a_page_here(page), "{page}");
        }
        for page in [
            "",
            "admin",
            "//www.example.org",
            "/\\www.example.org",
            "/\t/www.example.org",
            "/a b",
            "/a\r\nb",
            "/ä",
            "https://www.example.org/",
            "/auth/login",
            "/auth/callback?code=1",
            "/realms/x",
            &format!("/{}", "x".repeat(LONGEST_PAGE)),
        ] {
            assert!(!is_a_page_here(page), "{page}");
        }
    }
}
