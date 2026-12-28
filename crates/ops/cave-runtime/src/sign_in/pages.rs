// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The pages of the portal about the people: `/admin/people` for the
//! administrator, `/account/password` and `/account/sessions` for everybody
//! who is signed in. What a form does ends with a redirect to a page, and what
//! is wrong with one is on the page that has it.

use super::api::no_such_session;
use super::portal::LOGIN;
use super::{Address, Mine, Problem, SignIn, people};
use axum::extract::{Form, Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::people::{Kind, NewPerson, PeopleError};
use cave_portal::admin::account::{password, sessions};
use cave_portal::admin::people::page as people_page;
use cave_portal::admin::session::of_whoever_is_signed_in as context;
use chrono::DateTime;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

type Server = State<Arc<SignIn>>;

const PEOPLE: &str = "/admin/people";
pub(super) const CHANGE_IT: &str = "/account/password";
const SESSIONS: &str = "/account/sessions";

pub fn router() -> Router<Arc<SignIn>> {
    Router::new()
        .route(PEOPLE, get(show_people).post(add))
        // What is wrong with a change is on a page of this address: whoever comes
        // back to it, with a reload or after a sign-in, gets the list.
        .route(
            "/admin/people/{name}/{what}",
            post(change).get(async || Redirect::to(PEOPLE)),
        )
        .route(CHANGE_IT, get(show_password).post(change_password))
        .route(SESSIONS, get(show_sessions))
        .route("/account/sessions/{id}/revoke", post(end))
        .route("/account/sessions/revoke-all", post(end_all))
}

// ── The administrator ───────────────────────────────────────────────────────

async fn show_people(State(server): Server, claims: JwtClaims) -> Response {
    all_people(&server, &claims, None)
}

/// The page with everybody, and what went wrong.
fn all_people(server: &SignIn, claims: &JwtClaims, wrong: Option<Problem>) -> Response {
    let list = people(server).and_then(|people| Ok(people.list()?));
    let (list, wrong) = match list {
        Ok(list) => (list, wrong),
        Err(problem) => (vec![], Some(problem)),
    };
    let (status, text) = match &wrong {
        Some(Problem(status, text)) => (*status, Some(text.as_str())),
        None => (StatusCode::OK, None),
    };
    let page = people_page(&context(claims), &list, text);
    (status, Html(page)).into_response()
}

/// The fields of a form, of which `role` can be there more than once.
struct Fields(Vec<(String, String)>);

impl Fields {
    fn one(&self, name: &str) -> String {
        let found = self.0.iter().find(|(of, _)| of == name);
        found.map(|(_, value)| value.clone()).unwrap_or_default()
    }

    fn roles(&self) -> Vec<String> {
        let roles = self.0.iter().filter(|(of, _)| of == "role");
        roles.map(|(_, value)| value.clone()).collect()
    }

    fn tenant(&self) -> Option<String> {
        Some(self.one("tenant")).filter(|tenant| !tenant.is_empty())
    }
}

async fn add(
    State(server): Server,
    claims: JwtClaims,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    let fields = Fields(fields);
    let new = NewPerson {
        name: fields.one("name"),
        email: fields.one("email"),
        roles: fields.roles(),
        tenant: fields.tenant(),
        password: fields.one("password"),
    };
    let name = new.name.clone();
    let added = async { Ok(people(&server)?.add(new).await?) }.await;
    done(&server, &claims, &name, "added", added)
}

async fn change(
    State(server): Server,
    claims: JwtClaims,
    Path((name, what)): Path<(String, String)>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    let fields = Fields(fields);
    let changed = async {
        let people = people(&server)?;
        match what.as_str() {
            "roles" => {
                let roles = fields.roles();
                people.set_roles(&name, roles, fields.tenant()).await?;
            }
            "password" => {
                people.set_password(&name, &fields.one("password")).await?;
            }
            "disable" => people.set_disabled(&name, true).await?,
            "enable" => people.set_disabled(&name, false).await?,
            "remove" => people.remove(&name).await?,
            "end" => people.end_all(&name).await?,
            "unlink" => people.unlink(&name).await?,
            _ => {
                let text = "there is no such change of a person";
                return Err(Problem(StatusCode::NOT_FOUND, text.into()));
            }
        }
        Ok(())
    };
    let changed = changed.await;
    done(&server, &claims, &name, &what, changed)
}

fn done(
    server: &SignIn,
    claims: &JwtClaims,
    name: &str,
    what: &str,
    changed: Result<(), Problem>,
) -> Response {
    match changed {
        Ok(()) => {
            tracing::info!(by = %claims.sub, person = name, what, "a change of the people");
            Redirect::to(PEOPLE).into_response()
        }
        Err(problem) => all_people(server, claims, Some(problem)),
    }
}

// ── Whoever is signed in ────────────────────────────────────────────────────

async fn show_password(State(server): Server, claims: JwtClaims, mine: Mine) -> Html<String> {
    Html(match mine {
        Some(_) => password_page(&server, &claims, None),
        None => sessions::page_for_a_program(&context(&claims), CHANGE_IT),
    })
}

/// The page with how somebody signs in, and what went wrong.
fn password_page(server: &SignIn, claims: &JwtClaims, wrong: Option<&str>) -> String {
    let list = people(server).and_then(|people| Ok(people.list()?));
    let list = list.unwrap_or_default();
    let me = list.iter().find(|person| person.name == claims.sub);
    let elsewhere = server.outside.as_ref().map(|outside| password::Elsewhere {
        name: &outside.name,
        subject: me.and_then(|me| Some(me.account.as_ref()?.subject.as_str())),
    });
    password::page(&context(claims), wrong, elsewhere)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Passwords {
    current_password: String,
    new_password: String,
    confirmation: String,
}

async fn change_password(
    State(server): Server,
    from: Address,
    claims: JwtClaims,
    mine: Mine,
    Form(form): Form<Passwords>,
) -> Response {
    let changed = async {
        if mine.is_none() {
            return Err(PeopleError::NoSuchPerson.into());
        }
        if form.new_password != form.confirmation {
            let text = "the new password is not the same in both fields";
            return Err(Problem(StatusCode::BAD_REQUEST, text.into()));
        }
        let (present, new) = (&form.current_password, &form.new_password);
        server
            .change_password(&claims.sub, present, new, from)
            .await
    };
    match changed.await {
        // It has ended this session as well.
        Ok(()) => Redirect::to(LOGIN).into_response(),
        Err(Problem(status, text)) => {
            let status = match status {
                StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
                status => status,
            };
            let page = password_page(&server, &claims, Some(&text));
            (status, Html(page)).into_response()
        }
    }
}

async fn show_sessions(State(server): Server, claims: JwtClaims, mine: Mine) -> Response {
    let ctx = context(&claims);
    let Some(Extension(holder)) = mine else {
        return Html(sessions::page_for_a_program(&ctx, SESSIONS)).into_response();
    };
    let list = people(&server).and_then(|people| Ok(people.sessions(&claims.sub)?));
    let list = match list {
        Ok(list) => list,
        Err(problem) => return problem.into_response(),
    };
    let time = |seconds| {
        let time = DateTime::from_timestamp(seconds, 0);
        time.map(|time| time.format("%Y-%m-%d %H:%M UTC").to_string())
    };
    let rows = list.iter().map(|session| sessions::Row {
        id: session.id.to_string(),
        kind: match session.kind {
            Kind::Portal => "the portal".into(),
            Kind::Registry => "the registry".into(),
        },
        from: session.from.clone(),
        began: time(session.began).unwrap_or_default(),
        ends: time(session.ends).unwrap_or_default(),
        here: holder.session == Some(session.id),
    });
    Html(sessions::page(&ctx, &rows.collect::<Vec<_>>())).into_response()
}

async fn end(State(server): Server, mine: Mine, Path(id): Path<Uuid>) -> Result<Redirect, Problem> {
    let Some(Extension(holder)) = mine else {
        return Err(no_such_session());
    };
    match people(&server)?.end_own(&holder, id).await? {
        true if holder.session == Some(id) => Ok(Redirect::to(LOGIN)),
        true => Ok(Redirect::to(SESSIONS)),
        false => Err(no_such_session()),
    }
}

async fn end_all(
    State(server): Server,
    claims: JwtClaims,
    mine: Mine,
) -> Result<Redirect, Problem> {
    if mine.is_none() {
        return Err(no_such_session());
    }
    people(&server)?.end_all(&claims.sub).await?;
    Ok(Redirect::to(LOGIN))
}
