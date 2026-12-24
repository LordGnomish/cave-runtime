// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! People sign in with an account at a provider elsewhere, which three settings
//! name: section 1, point 2, of `docs/adr/ADR-PORTAL-AUTH-001.md`.
//!
//! The account of a person is an issuer and a subject. The person links it, on
//! `/account/password`, and an account that nobody has linked is nobody: neither
//! its name nor its mail address says who somebody is here, and the provider
//! says nothing about what they may do.

use super::pages::CHANGE_IT;
use super::portal::{LOGIN, Pending, ask_again, found, is_a_page_here, origin, own_page, said};
use super::session::{self, begin};
use super::{Address, Mine, Problem, SignIn, people};
use anyhow::{Context, ensure};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::oidc::PkceVerifier;
use cave_auth::outside::{Answer, Provider, Sent};
use cave_auth::people::{Holder, PeopleError};
use cave_portal::admin::render::escape;
use serde::Deserialize;
use std::sync::Arc;

const ISSUER: &str = "CAVE_OIDC_ISSUER";
const CLIENT_ID: &str = "CAVE_OIDC_CLIENT_ID";
const CLIENT_SECRET: &str = "CAVE_OIDC_CLIENT_SECRET";
const NAME: &str = "CAVE_OIDC_NAME";

pub const BEGIN: &str = "/auth/outside";
pub const CALLBACK: &str = "/auth/outside/callback";
pub const LINK: &str = "/account/provider/link";
pub const UNLINK: &str = "/account/provider/unlink";

/// What the browser keeps until it comes back.
const BEGUN: &str = "__Host-cave_outside_";

/// The provider of this server.
#[derive(Debug)]
pub struct Outside {
    provider: Provider,
    /// What the pages call it.
    pub name: String,
}

impl Outside {
    pub fn from_environment() -> anyhow::Result<Option<Self>> {
        let of = |name| std::env::var(name).unwrap_or_default();
        let (issuer, client_id, secret) = (of(ISSUER), of(CLIENT_ID), of(CLIENT_SECRET));
        if issuer.is_empty() {
            ensure!(
                client_id.is_empty() && secret.is_empty(),
                "{CLIENT_ID} and {CLIENT_SECRET} are for a provider, and {ISSUER} names none"
            );
            return Ok(None);
        }
        let secret = Some(secret.as_str()).filter(|secret| !secret.is_empty());
        let provider = Provider::new(&issuer, &client_id, secret);
        let provider = provider.with_context(|| format!("{ISSUER} and {CLIENT_ID}"))?;
        let name = match of(NAME) {
            name if name.is_empty() => host_of(&issuer),
            name => name,
        };
        Ok(Some(Self { provider, name }))
    }

    /// The link on the page of the sign-in that `state` belongs to.
    pub fn link(&self, state: &str) -> String {
        format!(
            r#"<p style="text-align:center;margin:0 0 18px"><a style="color:var(--accent)" href="{BEGIN}?state={}">Sign in with {}</a></p>"#,
            super::portal::urlencode(state),
            escape(&self.name)
        )
    }
}

fn host_of(issuer: &str) -> String {
    let uri = issuer.parse::<Uri>().ok();
    let host = uri.as_ref().and_then(Uri::host);
    host.unwrap_or(issuer).into()
}

type Server = State<Arc<SignIn>>;

pub fn router(server: &Arc<SignIn>) -> Router<Arc<SignIn>> {
    let there = middleware::from_fn_with_state(server.clone(), if_there_is_one);
    Router::new()
        .route(BEGIN, get(sign_in))
        .route(CALLBACK, get(callback))
        .route(LINK, post(link))
        .route(UNLINK, post(unlink))
        .layer(there)
}

async fn if_there_is_one(State(server): Server, mut request: Request, next: Next) -> Response {
    let Some(outside) = &server.outside else {
        return StatusCode::NOT_FOUND.into_response();
    };
    request.extensions_mut().insert(outside.clone());
    next.run(request).await
}

type Ours = Extension<Arc<Outside>>;

/// Where the browser goes to sign in at the provider, and the cookie with which
/// it comes back.
async fn begun(
    server: &SignIn,
    outside: &Outside,
    origin: Option<String>,
    page: Option<String>,
    link: Option<Holder>,
) -> Result<(String, String), Response> {
    let origin = origin.ok_or_else(super::portal::nowhere)?;
    let verifier = PkceVerifier::new();
    let challenge = verifier.challenge().0;
    let pending = Pending::new(verifier, origin, page, link);
    let callback = format!("{}{CALLBACK}", pending.origin);
    let address = outside
        .provider
        .address(&callback, &pending.state, &pending.nonce, &challenge);
    match address.await {
        Ok(address) => Ok((address, pending.cookie(BEGUN, &server.cookies))),
        Err(error) => {
            tracing::error!(%error, "nobody can sign in at the provider");
            Err(not_now(outside))
        }
    }
}

fn not_now(outside: &Outside) -> Response {
    let text = format!(
        "{} does not answer as it has to; the reason is in the log of this server. A sign-in with \
         a password does not need it.",
        escape(&outside.name)
    );
    said(
        StatusCode::BAD_GATEWAY,
        "Nobody can sign in there now",
        &text,
    )
}

#[derive(Deserialize)]
struct From {
    #[serde(default)]
    state: String,
}

/// `state` is the one of the sign-in whose page has the link: the browser has
/// the page that was asked for with it.
async fn sign_in(
    State(server): Server,
    Extension(outside): Ours,
    uri: Uri,
    headers: HeaderMap,
    Query(from): Query<From>,
) -> Response {
    let of_the_page = Pending::kept(super::portal::BEGUN, &from.state, &headers, &server.cookies);
    let page = of_the_page.and_then(|pending| pending.page);
    let origin = origin(&server, &uri, &headers);
    match begun(&server, &outside, origin, page, None).await {
        Ok((address, cookie)) => {
            let mut answer = found(&address);
            session::add_cookie(&mut answer, &cookie);
            Pending::make_room(BEGUN, &headers, cookie.len(), &mut answer);
            answer
        }
        Err(answer) => answer,
    }
}

/// Whoever is signed in links their account. The answer is no redirect: the
/// policy of the page lets its forms lead nowhere else.
async fn link(
    State(server): Server,
    Extension(outside): Ours,
    mine: Mine,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(Extension(holder)) = mine else {
        return Problem::from(PeopleError::NoSuchPerson).into_response();
    };
    let origin = origin(&server, &uri, &headers);
    let page = Some(CHANGE_IT.into());
    match begun(&server, &outside, origin, page, Some(holder)).await {
        Ok((address, cookie)) => {
            let mut answer = ask_again(&escape(&address));
            session::add_cookie(&mut answer, &cookie);
            answer
        }
        Err(answer) => answer,
    }
}

async fn unlink(State(server): Server, claims: JwtClaims, mine: Mine) -> Result<Redirect, Problem> {
    if mine.is_none() {
        return Err(PeopleError::NoSuchPerson.into());
    }
    people(&server)?.unlink(&claims.sub).await?;
    tracing::info!(by = %claims.sub, "a person has no account at the provider any more");
    // It has ended this session as well.
    Ok(Redirect::to(LOGIN))
}

#[derive(Deserialize)]
struct Answered {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    iss: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(server): Server,
    Extension(outside): Ours,
    from: Address,
    headers: HeaderMap,
    Query(answered): Query<Answered>,
) -> Response {
    let name = escape(&outside.name);
    let Some(begun) = Pending::kept(BEGUN, &answered.state, &headers, &server.cookies) else {
        return again();
    };
    let answer = came_back(&server, &outside, &begun, &answered, from).await;
    let mut answer = answer.unwrap_or_else(|why| match why {
        Why::Not(error) => {
            tracing::warn!(%error, "nobody has come from the provider");
            let text =
                format!("{name} has not said who you are. The log of this server says more.");
            said(StatusCode::BAD_REQUEST, "The sign-in begins again", &text)
        }
        Why::Nobody => {
            let text = format!(
                "Nobody here has this account at {name}. Sign in with your name and your \
                 password once, and link it on the page <a href=\"{CHANGE_IT}\">{CHANGE_IT}</a>."
            );
            said(StatusCode::FORBIDDEN, "The account is not linked", &text)
        }
        Why::Late => again(),
        Why::Problem(problem) => said(problem.0, "The account is not linked", &escape(&problem.1)),
        Why::Refused(refused) => said(refused.status(), "Nobody is signed in", &refused.text()),
    });
    begun.forget(BEGUN, &mut answer);
    answer
}

fn again() -> Response {
    let text = "This browser has not begun this sign-in, or it was too long ago.";
    said(StatusCode::BAD_REQUEST, "The sign-in begins again", text)
}

/// Why somebody who comes back is not signed in, or has no account linked.
enum Why {
    Not(String),
    Nobody,
    /// Whoever wanted to link the account is not signed in any more.
    Late,
    Problem(Problem),
    Refused(super::Refused),
}

async fn came_back(
    server: &SignIn,
    outside: &Outside,
    begun: &Pending,
    answered: &Answered,
    from: Address,
) -> Result<Response, Why> {
    if let Some(error) = &answered.error {
        // As it is in the address, so with nothing in it that ends a line.
        return Err(Why::Not(format!("it says {error:?}")));
    }
    let answer = Answer {
        code: &answered.code,
        iss: answered.iss.as_deref(),
    };
    let callback = format!("{}{CALLBACK}", begun.origin);
    let sent = Sent {
        callback: &callback,
        nonce: &begun.nonce,
        verifier: &begun.verifier,
    };
    let account = outside.provider.redeem(answer, sent).await;
    let account = account.map_err(|error| Why::Not(error.to_string()))?;
    let people = people(server).map_err(Why::Problem)?;
    if let Some(holder) = &begun.link {
        return match people.link(holder, account).await {
            Ok(()) => {
                tracing::info!(person = %holder.person, "a person has an account at the provider");
                Ok(found(CHANGE_IT))
            }
            Err(PeopleError::NoSuchPerson) => Err(Why::Late),
            Err(error) => Err(Why::Problem(error.into())),
        };
    }
    let who = people.with_account(&account);
    let who = who.map_err(|error| Why::Problem(error.into()))?;
    let who = who.ok_or(Why::Nobody)?;
    let session = begin(server, &who.holder, from).await;
    let session = session.map_err(Why::Refused)?;
    let page = begun.page.clone().filter(|page| is_a_page_here(page));
    let mut answer = found(&page.unwrap_or_else(|| own_page(&session.claims)));
    session::put(&server.cookies, &session, &mut answer);
    Ok(answer)
}
