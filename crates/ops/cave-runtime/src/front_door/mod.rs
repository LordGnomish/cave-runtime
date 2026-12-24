// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The front door: what every request to the server goes through before a
//! module sees it.
//!
//! - [`table`] says who may use which route, and this asks it.
//! - [`origin`] looks at which page a request is from, and says to the browser
//!   what a page of the server may do.
//! - [`registry`] is the way in for `docker` and the like.
//!
//! A request to the store (`/s3`) can be signed for the store instead of having
//! a token; the store then looks at the signature.
//!
//! Everything is counted, also what is refused ([`crate::metrics::http`]).
//!
//! What a handler gets has the `JwtClaims` of whoever asks in its
//! extensions, if there is anybody.

mod origin;
mod registry;
mod table;

#[cfg(test)]
mod routes;
#[cfg(test)]
mod tests;

use crate::metrics::http::{self, Requests};
use axum::Router;
use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Redirect, Response};
use cave_auth::access::{Access, bound_to, is_tenant};
use cave_auth::jwt_middleware::{JwtClaims, read_token, token_of};
use cave_auth::signing_key::SigningKey;
use cave_auth::webhook_signature;
use cave_store::s3::Admitted;
use cave_store::s3::access::is_signed;
use serde_json::json;
use std::sync::Arc;

/// Where the settings are from.
const ALLOWED_ORIGINS: &str = "CAVE_ALLOWED_ORIGINS";
const WEBHOOK_SECRET: &str = "CAVE_WEBHOOK_SECRET";

/// The webhooks a program elsewhere sends, which signs them if it can.
const WEBHOOKS: [&str; 2] = ["/api/deploy/webhook", "/api/triggers/webhook"];
/// The longest webhook GitHub sends has 25 MB.
const LONGEST_WEBHOOK: usize = 25 * 1024 * 1024;

/// The header the logs and the traces take the tenant from.
const TENANT: &str = "x-scope-orgid";

/// What the front door has to know.
pub struct Settings {
    key: SigningKey,
    origins: origin::Allowed,
    webhook_secret: String,
}

impl Settings {
    /// The settings in the environment of the program.
    pub fn from_environment(key: SigningKey) -> anyhow::Result<Self> {
        let of = |name| std::env::var(name).unwrap_or_default();
        Self::new(key, &of(ALLOWED_ORIGINS), of(WEBHOOK_SECRET))
    }

    fn new(key: SigningKey, origins: &str, webhook_secret: String) -> anyhow::Result<Self> {
        Ok(Self {
            key,
            origins: origin::Allowed::read(origins)?,
            webhook_secret,
        })
    }

    #[cfg(test)]
    pub fn for_tests(key: SigningKey) -> Self {
        Self::new(key, "", String::new()).unwrap()
    }
}

/// Puts the front door before `modules`.
pub fn before(modules: Router, settings: Settings, requests: &Requests) -> Router {
    let settings = Arc::new(settings);
    let cors = settings.origins.cors();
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
async fn who(State(settings): State<Arc<Settings>>, request: Request, next: Next) -> Response {
    let route = request.extensions().get::<MatchedPath>().cloned();
    let mut response = let_in(&settings, route.as_ref(), request, next).await;
    // Where there is no route, the answer is the page that says so.
    if route.is_none_or(|route| table::is_a_page(route.as_str())) {
        response.extensions_mut().insert(origin::Page);
    }
    response
}

async fn let_in(
    settings: &Settings,
    route: Option<&MatchedPath>,
    mut request: Request,
    next: Next,
) -> Response {
    let access = match route {
        Some(route) => table::who_may_use(request.method(), route.as_str()),
        // There is nothing there, and who has no token does not hear of it.
        None => Access::SignedIn,
    };
    let route = route.map_or("", MatchedPath::as_str);
    if registry::is_part(route) {
        return registry::enter(settings, request, next).await;
    }
    // The store checks what is signed for it, and refuses the rest.
    let is_store = route == "/s3" || route.starts_with("/s3/");
    if is_store && is_signed(request.headers(), request.uri()) {
        return next.run(request).await;
    }
    if WEBHOOKS.contains(&route) && webhook_signature::is_there(request.headers()) {
        return webhook(settings, request, next).await;
    }

    let token = token_of(&request);
    let said = token.map(|token| read_token(settings.key.as_str(), &token));
    let (claims, wrong) = match said {
        None => (None, false),
        Some(Ok(claims)) => (Some(claims), false),
        Some(Err(error)) => {
            tracing::debug!(%error, "a token that does not count");
            (None, true)
        }
    };
    if !access.is_for(claims.as_ref()) {
        return match claims {
            None => sign_in(&request, wrong),
            Some(claims) => not_enough(access, &claims),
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
    }
    if is_store {
        request.extensions_mut().insert(Admitted);
    }
    next.run(request).await
}

/// The answer to somebody without a token that counts (RFC 6750, section 3).
/// A browser that shows the answer goes to the page for signing in.
fn sign_in(request: &Request, wrong_token: bool) -> Response {
    let accepts = request.headers().get(header::ACCEPT);
    let for_a_person = accepts
        .and_then(|accepts| accepts.to_str().ok())
        .is_some_and(|accepts| accepts.contains("text/html"));
    if for_a_person && request.method() == Method::GET {
        return Redirect::to("/login").into_response();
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
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, LONGEST_WEBHOOK).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    if !webhook_signature::is_good(&settings.webhook_secret, &parts.headers, &body) {
        let error = "the signature does not fit the body and CAVE_WEBHOOK_SECRET";
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": error }))).into_response();
    }
    next.run(Request::from_parts(parts, Body::from(body))).await
}
