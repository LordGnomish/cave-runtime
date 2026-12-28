// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which page a request is from, and what a page of the server may do.
//!
//! A browser says in `Origin` (RFC 6454) which page sends a request that
//! changes something. It has to be a page of this server, or of an origin that
//! `CAVE_ALLOWED_ORIGINS` names. A page is of this server if its origin has
//! the host and the port of `Host`, and that is an IP address or `localhost`:
//! a name can lead here without anybody here knowing it, so a server that is
//! reached by a name has to be told. A program that is no browser sends no
//! `Origin`.

use super::Settings;
use anyhow::{bail, ensure};
use axum::Extension;
use axum::extract::{Request, State};
use axum::http::uri::{Authority, Uri};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use serde_json::json;
use std::net::IpAddr;
use std::sync::Arc;
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};

/// The origins of other pages that may use the server.
#[derive(Debug, Default)]
pub struct Allowed(Vec<String>);

impl Allowed {
    /// Origins with commas between them, `https://portal.example.com`.
    pub fn read(text: &str) -> anyhow::Result<Self> {
        let entries = text.split(',').map(str::trim);
        let origins = entries.filter(|entry| !entry.is_empty()).map(|entry| {
            let entry = entry.strip_suffix('/').unwrap_or(entry);
            let name = super::ALLOWED_ORIGINS;
            let Some((scheme, authority)) = entry.split_once("://") else {
                bail!("{name}: {entry:?} is not an origin like https://portal.example.com");
            };
            ensure!(
                matches!(scheme, "http" | "https") && authority.parse::<Authority>().is_ok(),
                "{name}: {entry:?} is not an origin like https://portal.example.com"
            );
            Ok(entry.to_ascii_lowercase())
        });
        Ok(Self(origins.collect::<Result<_, _>>()?))
    }

    fn has(&self, origin: &str) -> bool {
        self.0.iter().any(|allowed| allowed == origin)
    }

    /// The scheme somebody uses to get to `host`: a proxy with a certificate
    /// can be in front of the server, and then its origin is in the setting.
    pub fn scheme_for(&self, host: &Authority) -> &'static str {
        match self.has(&format!("https://{host}").to_ascii_lowercase()) {
            true => "https",
            false => "http",
        }
    }

    /// Those with `https`.
    pub fn with_https(&self) -> impl Iterator<Item = &str> {
        let all = self.0.iter().map(String::as_str);
        all.filter(|origin| origin.starts_with("https://"))
    }

    /// What a page of another origin may see: nothing, unless it is named. One
    /// that is named may do what a page of the server may.
    pub fn cors(&self) -> CorsLayer {
        let origins = self.0.iter().filter_map(|origin| origin.parse().ok());
        let origins: Vec<HeaderValue> = origins.collect();
        if origins.is_empty() {
            return CorsLayer::new();
        }
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods(AllowMethods::mirror_request())
            .allow_headers(AllowHeaders::mirror_request())
            .allow_credentials(true)
    }
}

/// The host and the port the client says it has asked. There is exactly one
/// (RFC 9112, section 3.2).
pub fn host(uri: &Uri, headers: &HeaderMap) -> Option<Authority> {
    if let Some(authority) = uri.authority() {
        return Some(authority.clone());
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = hosts.next()?.to_str().ok()?.parse().ok()?;
    hosts.next().is_none().then_some(host)
}

/// Whether nobody but this computer and its network decides what `host` is.
fn is_no_name(host: &Authority) -> bool {
    let host = host.host();
    let address = host.trim_start_matches('[').trim_end_matches(']');
    address.parse::<IpAddr>().is_ok()
        || host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
}

/// Lets a request through that no page of somebody else has sent.
pub async fn look(State(settings): State<Arc<Settings>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let Some(host) = host(request.uri(), headers) else {
        return refuse(StatusCode::BAD_REQUEST, "a request has one Host");
    };
    let only_reads = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    );
    // A browser lets every page open a WebSocket, and says from where.
    if (!only_reads || headers.contains_key(header::UPGRADE))
        && !is_ours(settings.origins(), &host, headers)
    {
        let refused = refuse(
            StatusCode::FORBIDDEN,
            "this is from a page of another origin; CAVE_ALLOWED_ORIGINS can name it",
        );
        super::Line::about(&request).write(&refused);
        return refused;
    }
    next.run(request).await
}

fn is_ours(allowed: &Allowed, host: &Authority, headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        // Every browser of today says at least this.
        let site = headers.get("sec-fetch-site");
        return site.is_none_or(|site| site == "same-origin" || site == "none");
    };
    let Ok(origin) = origin.to_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if origins.next().is_some() {
        return false;
    }
    let same = origin
        .split_once("://")
        .is_some_and(|(_, authority)| host.as_str().eq_ignore_ascii_case(authority));
    allowed.has(&origin) || (same && is_no_name(host))
}

fn refuse(status: StatusCode, error: &'static str) -> Response {
    let why = Extension(super::Why(error));
    (status, why, Json(json!({ "error": error }))).into_response()
}

/// The pages of the portal have their scripts and styles in them.
const FOR_A_PAGE: &str = "default-src 'self'; \
     script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data:; font-src 'self' data:; connect-src 'self'; object-src 'none'; \
     base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
/// Everything else is not a page of the server, also if somebody has put HTML
/// into the object store and it says so. It may look like something, and do
/// nothing.
const FOR_THE_REST: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; \
     base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox";

/// Marks an answer as a page of the portal.
#[derive(Clone, Copy)]
pub struct Page;

/// The headers a browser needs.
pub async fn headers(mut response: Response) -> Response {
    let is_a_page = response.extensions().get::<Page>().is_some();
    let headers = response.headers_mut();
    let policy = if is_a_page { FOR_A_PAGE } else { FOR_THE_REST };
    if is_a_page {
        // Whoever has opened the window has nothing to do with the page.
        let own = HeaderValue::from_static("same-origin");
        headers.insert("cross-origin-opener-policy", own);
    }
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        // `no-referrer` would take the `Origin` out of what a page sends.
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}
