// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `/api/auth/users` for the administrator, and what everybody does with their
//! own password and sessions.

use super::{Address, Mine, Problem, SignIn, people};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Router};
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::people::NewPerson;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

type Server = State<Arc<SignIn>>;
type Done = Result<StatusCode, Problem>;

pub fn router() -> Router<Arc<SignIn>> {
    Router::new()
        .route("/api/auth/users", get(list).post(add))
        .route("/api/auth/users/{name}", delete(remove))
        .route("/api/auth/users/{name}/password", post(set_password))
        .route("/api/auth/users/{name}/roles", post(set_roles))
        .route("/api/auth/users/{name}/disable", post(disable))
        .route("/api/auth/users/{name}/enable", post(enable))
        .route("/api/auth/users/{name}/sessions", delete(end_all_of))
        .route("/api/auth/password", post(change_password))
        .route("/api/auth/sessions", get(sessions).delete(end_all))
        .route("/api/auth/sessions/{id}", delete(end))
}

/// What the administrator has done, for the log. The name is one that the
/// server has.
fn log(by: &JwtClaims, person: &str, what: &str) {
    tracing::info!(by = %by.sub, person, what, "a change of the people");
}

async fn list(State(server): Server) -> Result<Response, Problem> {
    Ok(Json(people(&server)?.list()?).into_response())
}

#[derive(Deserialize)]
struct Added {
    name: String,
    #[serde(default)]
    email: String,
    roles: Vec<String>,
    #[serde(default)]
    tenant: Option<String>,
    password: String,
}

async fn add(State(server): Server, by: JwtClaims, Json(new): Json<Added>) -> Done {
    let name = new.name.clone();
    let new = NewPerson {
        name: new.name,
        email: new.email,
        roles: new.roles,
        tenant: new.tenant,
        password: new.password,
    };
    people(&server)?.add(new).await?;
    log(&by, &name, "added");
    Ok(StatusCode::CREATED)
}

async fn remove(State(server): Server, by: JwtClaims, Path(name): Path<String>) -> Done {
    people(&server)?.remove(&name).await?;
    log(&by, &name, "removed");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Password {
    password: String,
}

async fn set_password(
    State(server): Server,
    by: JwtClaims,
    Path(name): Path<String>,
    Json(Password { password }): Json<Password>,
) -> Done {
    people(&server)?.set_password(&name, &password).await?;
    log(&by, &name, "has another password");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Roles {
    roles: Vec<String>,
    #[serde(default)]
    tenant: Option<String>,
}

async fn set_roles(
    State(server): Server,
    by: JwtClaims,
    Path(name): Path<String>,
    Json(Roles { roles, tenant }): Json<Roles>,
) -> Done {
    people(&server)?.set_roles(&name, roles, tenant).await?;
    log(&by, &name, "has other roles");
    Ok(StatusCode::NO_CONTENT)
}

async fn disable(State(server): Server, by: JwtClaims, Path(name): Path<String>) -> Done {
    people(&server)?.set_disabled(&name, true).await?;
    log(&by, &name, "disabled");
    Ok(StatusCode::NO_CONTENT)
}

async fn enable(State(server): Server, by: JwtClaims, Path(name): Path<String>) -> Done {
    people(&server)?.set_disabled(&name, false).await?;
    log(&by, &name, "enabled");
    Ok(StatusCode::NO_CONTENT)
}

async fn end_all_of(State(server): Server, by: JwtClaims, Path(name): Path<String>) -> Done {
    people(&server)?.end_all(&name).await?;
    log(&by, &name, "signed out everywhere");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Change {
    name: String,
    present: String,
    new: String,
}

/// Whoever is signed in names the person, and has their present password.
async fn change_password(State(server): Server, from: Address, Json(change): Json<Change>) -> Done {
    let Change { name, present, new } = change;
    server.change_password(&name, &present, &new, from).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The sessions of whoever asks. A program has none.
async fn sessions(
    State(server): Server,
    claims: JwtClaims,
    mine: Mine,
) -> Result<Json<Value>, Problem> {
    let Some(Extension(holder)) = mine else {
        return Ok(Json(json!([])));
    };
    let sessions = people(&server)?.sessions(&claims.sub)?;
    let shown = sessions.iter().map(|session| {
        json!({
            "id": session.id,
            "kind": session.kind,
            "from": session.from,
            "began": session.began,
            "ends": session.ends,
            "here": holder.session == Some(session.id),
        })
    });
    Ok(Json(shown.collect()))
}

async fn end(State(server): Server, mine: Mine, Path(id): Path<Uuid>) -> Done {
    let ended = match mine {
        Some(Extension(holder)) => people(&server)?.end_own(&holder, id).await?,
        None => false,
    };
    match ended {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(no_such_session()),
    }
}

async fn end_all(State(server): Server, claims: JwtClaims, mine: Mine) -> Done {
    if mine.is_none() {
        return Err(no_such_session());
    }
    people(&server)?.end_all(&claims.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn no_such_session() -> Problem {
    Problem(StatusCode::NOT_FOUND, "you have no such session".into())
}
