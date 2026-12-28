// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The front door: what every request to the server goes through before a
//! module sees it.
//!
//! - [`table`] says who may use which route, and this asks it.
//! - [`origin`] looks at which page a request is from, and says to the browser
//!   what a page of the server may do.
//! - [`proxies`] says from which address a request is.
//! - [`registry`] is the way in for `docker` and the like.
//! - [`quiet`] writes who has done what, or was not let do it, into the log.
//!
//! A request to the store (`/s3`) can be signed for the store instead of having
//! a token; the store then looks at the signature.
//!
//! A browser has a cookie, and a change that comes with one has the token of the
//! page as well (`crate::sign_in::session`).
//!
//! Everything is counted, also what is refused ([`crate::metrics::http`]).
//!
//! What a handler gets has the `JwtClaims` of whoever asks in its
//! extensions, if there is anybody, and for a person the `Holder` with the
//! session.

mod origin;
mod proxies;
pub mod quiet;
mod registry;
mod table;
mod webhook;

#[cfg(test)]
mod routes;
#[cfg(test)]
mod tests;

pub use origin::{Allowed, host};

use crate::metrics::http::{self, Requests};
use crate::sign_in::{Address, SignIn, portal, session};
use axum::body::Body;
use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::{Extension, Router};
use cave_auth::access::{Access, bound_to, is_tenant};
use cave_auth::jwt_middleware::{JwtClaims, basic_password, token_of};
use cave_auth::people::{Gate, People, Somebody};
use cave_auth::signing_key::SigningKey;
use cave_auth::webhook_signature;
use cave_store::s3::Admitted;
use cave_store::s3::access::is_signed;
use chrono::Utc;
use proxies::Proxies;
use quiet::{Quiet, Said};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use webhook::{Bodies, NotRead};

/// Where the settings are from.
const ALLOWED_ORIGINS: &str = "CAVE_ALLOWED_ORIGINS";
const TRUSTED_PROXIES: &str = "CAVE_TRUSTED_PROXIES";
const WEBHOOK_SECRET: &str = "CAVE_WEBHOOK_SECRET";

/// The webhooks a program elsewhere sends, which signs them if it can.
const WEBHOOKS: [&str; 2] = ["/api/deploy/webhook", "/api/triggers/webhook"];

/// What the lines of the log are named that say who has done what.
pub const AUDIT: &str = "cave_runtime::audit";

/// Why something is refused. It goes with the answer, for the log.
#[derive(Clone, Copy)]
pub struct Why(pub &'static str);

/// The header the logs and the traces take the tenant from.
const TENANT: &str = "x-scope-orgid";

/// What the front door has to know.
pub struct Settings {
    sign_in: Arc<SignIn>,
    proxies: Proxies,
    webhook_secret: String,
    webhooks: Bodies,
    quiet: Arc<Quiet>,
}

impl Settings {
    /// The settings in the environment of the program.
    pub fn from_environment(key: SigningKey, people: Option<People>) -> anyhow::Result<Self> {
        let of = |name| std::env::var(name).unwrap_or_default();
        let settings = Self::new(key, people, &of(ALLOWED_ORIGINS), of(WEBHOOK_SECRET))?;
        Ok(Self {
            proxies: Proxies::read(&of(TRUSTED_PROXIES))?,
            ..settings
        })
    }

    fn new(
        key: SigningKey,
        people: Option<People>,
        origins: &str,
        webhook_secret: String,
    ) -> anyhow::Result<Self> {
        let origins = Allowed::read(origins)?;
        Ok(Self {
            sign_in: Arc::new(SignIn::new(key, people, origins)),
            proxies: Proxies::default(),
            webhook_secret,
            webhooks: Bodies::default(),
            quiet: Arc::default(),
        })
    }

    #[cfg(test)]
    pub fn for_tests(key: SigningKey) -> Self {
        Self::new(key, None, "", String::new()).expect("nothing in it can be wrong")
    }

    /// How people sign in here.
    pub fn sign_in(&self) -> Arc<SignIn> {
        self.sign_in.clone()
    }

    fn gate(&self) -> &Gate {
        &self.sign_in.gate
    }

    fn origins(&self) -> &Allowed {
        self.sign_in.origins()
    }
}

/// Puts the front door before `modules`.
pub fn before(modules: Router, settings: Settings, requests: &Requests) -> Router {
    let settings = Arc::new(Settings {
        quiet: requests.quiet.clone(),
        ..settings
    });
    let cors = settings.origins().cors();
    modules
        .merge(registry::router(settings.clone()))
        .layer(middleware::from_fn(http::reached))
        .layer(middleware::from_fn_with_state(settings.clone(), who))
        .layer(cors)
        .layer(middleware::from_fn_with_state(settings, origin::look))
        .layer(middleware::map_response(origin::headers))
        .layer(middleware::from_fn_with_state(
            requests.clone(),
            http::measure,
        ))
}

/// From where a request is.
fn address_of(settings: &Settings, request: &Request) -> Address {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>();
    let peer = peer.map(|ConnectInfo(address)| address.ip());
    Address(peer.map(|peer| settings.proxies.who_asks(peer, request.headers())))
}

/// Lets a request through if whoever sends it may use the route.
async fn who(State(settings): State<Arc<Settings>>, mut request: Request, next: Next) -> Response {
    let address = address_of(&settings, &request);
    request.extensions_mut().insert(address);
    let route = request.extensions().get::<MatchedPath>().cloned();
    // Where there is no route, the answer is the page that says so.
    let is_a_page = (route.as_ref()).is_none_or(|route| table::is_a_page(route.as_str()));
    let browser = Browser::of(&settings, &request);
    let mut line = Line::about(&settings, &request);
    line.by = browser
        .as_ref()
        .map(|browser| browser.who.claims.sub.clone());
    let mut response = match checked(&settings, route.as_ref(), browser.as_ref(), request).await {
        Ok(request) => {
            let token = browser.as_ref().map(|browser| browser.token.clone());
            let_in(
                &settings,
                route.as_ref(),
                token,
                &mut line.by,
                request,
                next,
            )
            .await
        }
        Err(refused) => refused,
    };
    line.write(&response);
    if let Some(browser) = browser {
        if is_a_page {
            let token = settings.sign_in.cookies.page_token(&browser.key);
            response = session::with_page_token(response, &token).await;
        }
        if let Some(holder) = &browser.who.holder {
            session::go_on(&settings.sign_in, holder, &mut response).await;
        }
    }
    if is_a_page {
        response.extensions_mut().insert(origin::Page);
    }
    response
}

/// The line of the log about a request: who has done what, and who was not let
/// do what, and why. It is written when this is dropped, so it is there as well
/// for a client that goes away: what it has asked for can be done all the same.
struct Line {
    quiet: Arc<Quiet>,
    from: Address,
    method: Method,
    route: Option<MatchedPath>,
    /// Not there for somebody who has not shown who they are, or with a signature
    /// only.
    by: Option<String>,
    answer: Option<(StatusCode, Option<Why>)>,
}

impl Line {
    fn about(settings: &Settings, request: &Request) -> Self {
        Self {
            quiet: settings.quiet.clone(),
            from: address_of(settings, request),
            method: request.method().clone(),
            route: request.extensions().get().cloned(),
            by: None,
            answer: None,
        }
    }

    fn write(mut self, answer: &Response) {
        let why = answer.extensions().get().copied();
        self.answer = Some((answer.status(), why));
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        let only_reads = matches!(self.method, Method::GET | Method::HEAD | Method::OPTIONS);
        let status = self.answer.map(|(status, _)| status);
        let why = self.answer.and_then(|(_, why)| Some(why?.0));
        let what = match status.map(|status| status.as_u16()) {
            _ if why.is_some() => "refused",
            Some(401 | 403) => "refused",
            _ if only_reads => return,
            Some(_) => "done",
            None => "gone",
        };
        let route = self.route.as_ref().map_or("", MatchedPath::as_str);
        let said = Said {
            what,
            method: self.method.clone(),
            route: route.to_owned(),
            status: status.map(|status| status.as_u16()),
            why,
        };
        let is_done = status.is_some_and(|status| status.is_success());
        match &self.by {
            None if !is_done => self.quiet.say(self.from, said),
            by => said.write(by.as_deref(), None),
        }
    }
}

/// A request with the cookie of a session that goes on.
struct Browser {
    token: String,
    who: Somebody,
    /// What the token of its pages belongs to.
    key: String,
}

impl Browser {
    /// `None` also for a request that has a token in a header: that one counts.
    /// A password that is no token of the server is for somebody else, for a
    /// proxy that asks for one itself.
    fn of(settings: &Settings, request: &Request) -> Option<Self> {
        let is_basic = |value: &HeaderValue| value.to_str().is_ok_and(is_password);
        let is_basic = request
            .headers()
            .get(header::AUTHORIZATION)
            .is_some_and(is_basic);
        let is_ours = |token: String| {
            let gate = settings.gate();
            !is_basic || gate.read(&token).is_ok() || gate.registry(&token, &[]).is_some()
        };
        if token_of(request).is_some_and(is_ours) {
            return None;
        }
        let cookie = session::cookie(request.headers(), session::SESSION)?;
        let now = Utc::now().timestamp();
        let token = settings
            .sign_in
            .cookies
            .open(session::SESSION, cookie, now)?;
        let who = settings.gate().read(&token).ok()?;
        let key = session::key_of(&who.claims, who.holder.as_ref());
        Some(Self { token, who, key })
    }
}

/// Lets a change of a browser through that has the token of the page.
async fn checked(
    settings: &Settings,
    route: Option<&MatchedPath>,
    browser: Option<&Browser>,
    request: Request,
) -> Result<Request, Response> {
    let Some(browser) = browser else {
        return Ok(request);
    };
    let only_reads = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    );
    // What is for everybody does nothing with the session, except to end it.
    let route = route.map_or("", MatchedPath::as_str);
    let access = table::who_may_use(request.method(), route);
    let uses_it = access != Access::Everybody || route == portal::LOGOUT;
    if only_reads || !uses_it {
        return Ok(request);
    }
    session::from_own_page(&settings.sign_in.cookies, &browser.key, request).await
}

async fn let_in(
    settings: &Settings,
    route: Option<&MatchedPath>,
    by_cookie: Option<String>,
    by: &mut Option<String>,
    mut request: Request,
    next: Next,
) -> Response {
    let token = by_cookie.or_else(|| token_of(&request));
    let access = match route {
        Some(route) => table::who_may_use(request.method(), route.as_str()),
        // There is nothing there, and who has no token does not hear of it.
        None => Access::SignedIn,
    };
    let route = route.map_or("", MatchedPath::as_str);
    if registry::is_part(route) {
        return registry::enter(settings, token, by, request, next).await;
    }
    // The store checks what is signed for it, and refuses the rest.
    let is_store = route == "/s3" || route.starts_with("/s3/");
    if is_store && is_signed(request.headers(), request.uri()) {
        return next.run(request).await;
    }
    if WEBHOOKS.contains(&route) && webhook_signature::is_there(request.headers()) {
        return webhook(settings, request, next).await;
    }

    let said = token.map(|token| settings.gate().read(&token));
    let (claims, holder, wrong) = match said {
        None => (None, None, false),
        Some(Ok(who)) => (Some(who.claims), who.holder, false),
        Some(Err(error)) => {
            tracing::debug!(%error, "a token that does not count");
            (None, None, true)
        }
    };
    if !access.is_for(claims.as_ref()) {
        return match claims {
            None => sign_in(&request, wrong),
            Some(claims) => {
                *by = Some(claims.sub.clone());
                not_enough(access, &claims)
            }
        };
    }
    if let Some(claims) = claims {
        *by = Some(claims.sub.clone());
        if let Some(tenant) = bound_to(&claims) {
            let Ok(tenant) = HeaderValue::from_str(tenant) else {
                return no_tenant();
            };
            request.headers_mut().insert(TENANT, tenant);
        }
        request.extensions_mut().insert(claims);
        if let Some(holder) = holder {
            request.extensions_mut().insert(holder);
        }
    }
    if is_store {
        request.extensions_mut().insert(Admitted);
    }
    next.run(request).await
}

/// Whether this is the value of `Authorization` with a name and a password.
fn is_password(value: &str) -> bool {
    basic_password(value).is_some()
}

/// Whether a browser shows the answer.
fn is_for_a_person(request: &Request) -> bool {
    let accepts = request.headers().get(header::ACCEPT);
    accepts
        .and_then(|accepts| accepts.to_str().ok())
        .is_some_and(|accepts| accepts.contains("text/html"))
}

/// The page of this server that has sent a form.
fn page_of_form(request: &Request) -> Option<String> {
    let referer = request.headers().get(header::REFERER)?;
    let referer: Uri = referer.to_str().ok()?.parse().ok()?;
    let is_here = host(request.uri(), request.headers()).as_ref() == referer.authority();
    let page = referer.path_and_query().filter(|_| is_here)?;
    Some(page.to_string())
}

/// The answer to somebody without a token that counts (RFC 6750, section 3).
/// A browser that shows the answer goes to the page for signing in, and comes
/// back from there.
fn sign_in(request: &Request, wrong_token: bool) -> Response {
    let shown = is_for_a_person(request);
    if shown && request.method() == Method::GET {
        let page = request.uri().path_and_query();
        return portal::found(&portal::login_for(page.map_or("/", |page| page.as_str())));
    }
    // A form that comes after the session has ended. What was typed is gone; the
    // page that had it is there again after the sign-in.
    let kind = request.headers().get(header::CONTENT_TYPE);
    let is_form = |kind: &HeaderValue| {
        kind.as_bytes()
            .starts_with(b"application/x-www-form-urlencoded")
    };
    if shown && kind.is_some_and(is_form) {
        let page = page_of_form(request).map(|page| portal::login_for(&page));
        let page = Redirect::to(page.as_deref().unwrap_or(portal::LOGIN));
        return (Extension(Why("a form without a session")), page).into_response();
    }
    let (challenge, error) = match wrong_token {
        false => (
            r#"Bearer realm="cave-runtime""#,
            "Missing or invalid Authorization header / session cookie",
        ),
        true => (
            r#"Bearer realm="cave-runtime", error="invalid_token""#,
            "Authentication failed: the token is not good or has ended",
        ),
    };
    refuse(StatusCode::UNAUTHORIZED, challenge, error)
}

/// Whether `access` would be for somebody with these roles in a tenant.
fn could_be(access: Access, claims: &JwtClaims) -> bool {
    let mut claims = claims.clone();
    claims.tenant_id = Some("a-tenant".into());
    access.is_for(Some(&claims))
}

/// The answer to somebody whose tenant has a name that no tenant can have.
fn no_tenant() -> Response {
    let challenge = r#"Bearer realm="cave-runtime", error="insufficient_scope""#;
    let error = "the tenant in the token has no name that counts: `anonymous`, `default` and \
                 `fake` are reserved, and the others are visible characters of ASCII with no \
                 blanks around them";
    refuse(StatusCode::FORBIDDEN, challenge, error)
}

/// The answer to somebody whose roles are not enough.
fn not_enough(access: Access, claims: &JwtClaims) -> Response {
    let name = claims.tenant_id.as_deref();
    // With another name it could be enough.
    if name.is_some_and(|name| !is_tenant(name)) && could_be(access, claims) {
        return no_tenant();
    }
    let needs = match access {
        Access::PlatformAdmin => "this needs the role platform_admin",
        Access::TenantAdmin => {
            "this needs the role platform_admin, or tenant_admin and the tenant in the token"
        }
        Access::Writer => "this needs the role developer, module_admin or platform_admin",
        Access::TenantWriter => {
            "this needs the role developer, module_admin or platform_admin, or tenant_developer \
             or tenant_admin and the tenant in the token"
        }
        Access::TenantReader => {
            "this needs a role that reads: viewer, or tenant_viewer and the tenant in the token, \
             or more"
        }
        Access::Auditor => "this needs a role that reads: auditor, viewer or more",
        Access::Reader => "this needs a role that reads: viewer or more",
        Access::Everybody | Access::SignedIn => "this is not for the token",
    };
    let challenge = r#"Bearer realm="cave-runtime", error="insufficient_scope""#;
    refuse(StatusCode::FORBIDDEN, challenge, needs)
}

fn refuse(status: StatusCode, challenge: &'static str, error: &'static str) -> Response {
    let headers = [(header::WWW_AUTHENTICATE, challenge)];
    let error = (Extension(Why(error)), Json(json!({ "error": error })));
    (status, headers, error).into_response()
}

/// Lets a webhook through that is from somebody who has the secret. Without a
/// signature it needs a token like everything else.
async fn webhook(settings: &Settings, request: Request, next: Next) -> Response {
    let refused = |status: StatusCode, error: &'static str| {
        let error = (Extension(Why(error)), Json(json!({ "error": error })));
        (status, error).into_response()
    };
    let wrong = "the signature does not fit the body and CAVE_WEBHOOK_SECRET";
    // With no secret nothing can be good.
    if !webhook_signature::can_be_good(&settings.webhook_secret, request.headers()) {
        return refused(StatusCode::UNAUTHORIZED, wrong);
    }
    let (parts, body) = request.into_parts();
    let held = match settings.webhooks.read(body).await {
        Ok(held) => held,
        Err(NotRead::TooLong) => {
            return refused(StatusCode::PAYLOAD_TOO_LARGE, "the body is too long");
        }
        Err(NotRead::TooSlow | NotRead::Broken) => {
            return refused(StatusCode::REQUEST_TIMEOUT, "the body has not come");
        }
        Err(NotRead::Full) => {
            let error = "too many webhooks come at once, try again";
            let mut answer = refused(StatusCode::SERVICE_UNAVAILABLE, error);
            let headers = answer.headers_mut();
            headers.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return answer;
        }
    };
    if !webhook_signature::is_good(&settings.webhook_secret, &parts.headers, &held.body) {
        return refused(StatusCode::UNAUTHORIZED, wrong);
    }
    let body = Body::from(held.body.clone());
    next.run(Request::from_parts(parts, body)).await
}
