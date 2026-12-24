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
mod registry;
mod table;

#[cfg(test)]
mod routes;
#[cfg(test)]
mod tests;

pub use origin::{Allowed, host};

use crate::metrics::http::{self, Requests};
use crate::sign_in::{Address, SignIn, portal, session};
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use cave_auth::access::{Access, bound_to, is_tenant};
use cave_auth::jwt_middleware::{JwtClaims, token_of};
use cave_auth::people::{Gate, People, Somebody};
use cave_auth::signing_key::SigningKey;
use cave_auth::webhook_signature;
use cave_store::s3::Admitted;
use cave_store::s3::access::is_signed;
use chrono::Utc;
use proxies::Proxies;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;

/// Where the settings are from.
const ALLOWED_ORIGINS: &str = "CAVE_ALLOWED_ORIGINS";
const TRUSTED_PROXIES: &str = "CAVE_TRUSTED_PROXIES";
const WEBHOOK_SECRET: &str = "CAVE_WEBHOOK_SECRET";

/// The webhooks a program elsewhere sends, which signs them if it can.
const WEBHOOKS: [&str; 2] = ["/api/deploy/webhook", "/api/triggers/webhook"];
/// The longest webhook GitHub sends has 25 MB.
const LONGEST_WEBHOOK: usize = 25 * 1024 * 1024;

/// What the lines of the log are named that say who has done what.
const AUDIT: &str = "cave_runtime::audit";

/// The header the logs and the traces take the tenant from.
const TENANT: &str = "x-scope-orgid";

/// What the front door has to know.
pub struct Settings {
    sign_in: Arc<SignIn>,
    proxies: Proxies,
    webhook_secret: String,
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
    let settings = Arc::new(settings);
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

/// Lets a request through if whoever sends it may use the route.
async fn who(State(settings): State<Arc<Settings>>, mut request: Request, next: Next) -> Response {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>();
    let peer = peer.map(|ConnectInfo(address)| address.ip());
    let address = peer.map(|peer| settings.proxies.who_asks(peer, request.headers()));
    request.extensions_mut().insert(Address(address));
    let route = request.extensions().get::<MatchedPath>().cloned();
    // Where there is no route, the answer is the page that says so.
    let is_a_page = (route.as_ref()).is_none_or(|route| table::is_a_page(route.as_str()));
    let browser = Browser::of(&settings, &request);
    let mut response = match checked(&settings, route.as_ref(), browser.as_ref(), request).await {
        Ok(request) => {
            let token = browser.as_ref().map(|browser| browser.token.clone());
            let_in(&settings, route.as_ref(), token, request, next).await
        }
        Err(refused) => refused,
    };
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

/// A request with the cookie of a session that goes on.
struct Browser {
    token: String,
    who: Somebody,
    /// What the token of its pages belongs to.
    key: String,
}

impl Browser {
    /// `None` also for a request that has a token in a header: that one counts.
    fn of(settings: &Settings, request: &Request) -> Option<Self> {
        if token_of(request).is_some() {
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
    mut request: Request,
    next: Next,
) -> Response {
    let token = token_of(&request).or(by_cookie);
    let access = match route {
        Some(route) => table::who_may_use(request.method(), route.as_str()),
        // There is nothing there, and who has no token does not hear of it.
        None => Access::SignedIn,
    };
    let route = route.map_or("", MatchedPath::as_str);
    if registry::is_part(route) {
        return registry::enter(settings, token, request, next).await;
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
                let (sub, method) = (&claims.sub, request.method());
                tracing::info!(target: AUDIT, by = %sub, %method, route, ?access, "refused");
                not_enough(access, &claims)
            }
        };
    }
    if let Some(claims) = claims {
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
    // Who has done what. What only reads is not in the log.
    let change = (claims_of(&request)).filter(|_| *request.method() != Method::GET);
    let method = request.method().clone();
    let response = next.run(request).await;
    if let Some(by) = change {
        let status = response.status().as_u16();
        tracing::info!(target: AUDIT, %by, %method, route, status, "done");
    }
    response
}

fn claims_of(request: &Request) -> Option<String> {
    let claims = request.extensions().get::<JwtClaims>();
    claims.map(|claims| claims.sub.clone())
}

/// The answer to somebody without a token that counts (RFC 6750, section 3).
/// A browser that shows the answer goes to the page for signing in, and comes
/// back from there.
fn sign_in(request: &Request, wrong_token: bool) -> Response {
    let accepts = request.headers().get(header::ACCEPT);
    let for_a_person = accepts
        .and_then(|accepts| accepts.to_str().ok())
        .is_some_and(|accepts| accepts.contains("text/html"));
    if for_a_person && request.method() == Method::GET {
        let page = request.uri().path_and_query();
        return portal::found(&portal::login_for(page.map_or("/", |page| page.as_str())));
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

fn refuse(status: StatusCode, challenge: &'static str, error: &str) -> Response {
    let headers = [(header::WWW_AUTHENTICATE, challenge)];
    (status, headers, Json(json!({ "error": error }))).into_response()
}

/// Lets a webhook through that is from somebody who has the secret. Without a
/// signature it needs a token like everything else.
async fn webhook(settings: &Settings, request: Request, next: Next) -> Response {
    let refused = || {
        let error = "the signature does not fit the body and CAVE_WEBHOOK_SECRET";
        (StatusCode::UNAUTHORIZED, Json(json!({ "error": error }))).into_response()
    };
    if !webhook_signature::can_be_good(&settings.webhook_secret, request.headers()) {
        return refused();
    }
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, LONGEST_WEBHOOK).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    if !webhook_signature::is_good(&settings.webhook_secret, &parts.headers, &body) {
        return refused();
    }
    next.run(Request::from_parts(parts, Body::from(body))).await
}
