// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The way into the image registry, for `docker login`, `push` and `pull`.
//!
//! A request without a token that is good for it gets 401 and a challenge that
//! names [`TOKEN_PATH`], what to ask for there, and for which service. There
//! the client says who it is:
//!
//! - with a token of the server as the password; the name does not count;
//! - with the name and the password of a person, in developer mode of a user of
//!   the sign-in page;
//! - with the refresh token of an earlier answer, which is what `docker` keeps
//!   after `docker login`.
//!
//! A token of the server is also good for the registry itself.
//!
//! A person who gets a refresh token has a session for that, which ends like
//! any other one. What the registry gives for a token is not good for longer
//! than that token.

use super::{Settings, Why, origin};
use crate::sign_in::{Address, Refused};
use axum::body::Body;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::{Extension, Form, Router};
use cave_artifacts::harbor::Writer;
use cave_artifacts::harbor::models::{V2Op, classify_v2_path};
use cave_auth::jwt_middleware::{JwtClaims, basic_password};
use cave_auth::people::{Kind, Somebody};
use cave_auth::registry_token::{self, SERVICE, Scope};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Where Harbor has it.
pub const TOKEN_PATH: &str = "/service/token";

/// Whether `route` is one of the registry.
pub fn is_part(route: &str) -> bool {
    route == "/v2" || route.starts_with("/v2/")
}

/// Lets a request to the registry through if its token is good for it.
pub async fn enter(
    settings: &Settings,
    token: Option<String>,
    by: &mut Option<String>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    // The name as the handler gets it, with nothing left to decode.
    let path = Path::<String>::from_request_parts(&mut parts, &()).await;
    let path = path.map(|Path(path)| path).unwrap_or_default();
    let query = Query::<Asked>::try_from_uri(&parts.uri);
    let query = query.map(|Query(query)| query).unwrap_or_default();
    let mut request = Request::from_parts(parts, body);

    let wanted = wanted(request.method(), request.uri().path(), &path, &query);
    let wrong = match &token {
        None => "",
        Some(token) => match allows(settings, token, &wanted) {
            Ok(claims) => {
                let writer = match claims {
                    Some(claims) => {
                        let writer = claims.sub.clone();
                        request.extensions_mut().insert(claims);
                        writer
                    }
                    None => {
                        registry_token::subject(settings.gate().key(), token).unwrap_or_default()
                    }
                };
                *by = Some(writer.clone());
                request.extensions_mut().insert(Writer(writer));
                return next.run(request).await;
            }
            Err(wrong) => wrong,
        },
    };
    let Some(host) = origin::host(request.uri(), request.headers()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    challenge(settings, &host, &wanted, wrong)
}

/// What the query says, read as the handler reads it. It asks to mount a blob
/// (`mount`) of another repository (`from`).
type Asked = HashMap<String, String>;

/// What a request does in the registry.
fn wanted(method: &Method, whole: &str, path: &str, query: &Asked) -> Vec<Scope> {
    if path.is_empty() {
        return match whole {
            "/v2/_catalog" => vec![Scope::catalog()],
            // It asks whether the token is one at all.
            _ => vec![],
        };
    }
    let action = match *method {
        Method::GET | Method::HEAD => "pull",
        Method::DELETE => "delete",
        _ => "push",
    };
    match classify_v2_path(path) {
        // To give up what one has begun to send is no deletion.
        V2Op::BlobUploadInitiate(name) | V2Op::BlobUploadSession(name, _) => {
            let mut wanted = vec![Scope::repository(&name, "push")];
            if let (Some(_), Some(from)) = (query.get("mount"), query.get("from")) {
                wanted.push(Scope::repository(from, "pull"));
            }
            wanted
        }
        V2Op::TagsList(name)
        | V2Op::Manifest(name, _)
        | V2Op::Blob(name, _)
        | V2Op::Referrers(name, _) => vec![Scope::repository(&name, action)],
        // There is nothing there.
        V2Op::Unknown => vec![],
    }
}

/// Whose token it is, if that is known, or what is wrong with it.
fn allows(
    settings: &Settings,
    token: &str,
    wanted: &[Scope],
) -> Result<Option<JwtClaims>, &'static str> {
    match settings.gate().registry(token, wanted) {
        Some(true) => return Ok(None),
        Some(false) => return Err("insufficient_scope"),
        None => {}
    }
    let Ok(Somebody { claims, .. }) = settings.gate().read(token) else {
        return Err("invalid_token");
    };
    match wanted.iter().all(|scope| scope.is_for(&claims)) {
        true => Ok(Some(claims)),
        false => Err("insufficient_scope"),
    }
}

/// Where to get a token, and for what. It is 401 also for a token that is not
/// enough: the client gets one for what it wants and comes back.
fn challenge(settings: &Settings, host: &Authority, wanted: &[Scope], wrong: &str) -> Response {
    let scheme = settings.origins().scheme_for(host);
    let mut challenge =
        format!(r#"Bearer realm="{scheme}://{host}{TOKEN_PATH}",service="{SERVICE}""#);
    // A name with a quotation mark would end the text here. No repository has
    // one (OCI distribution specification, "Pulling manifests").
    let wanted: Vec<_> = wanted.iter().map(Scope::to_string).collect();
    let wanted = wanted.join(" ");
    if !wanted.is_empty() && !wanted.contains(['"', '\\']) {
        challenge += &format!(r#",scope="{wanted}""#);
    }
    if !wrong.is_empty() {
        challenge += &format!(r#",error="{wrong}""#);
    }
    let headers = [
        ("docker-distribution-api-version", "registry/2.0".to_owned()),
        (header::WWW_AUTHENTICATE.as_str(), challenge),
    ];
    let (code, message) = match wrong {
        "insufficient_scope" => ("DENIED", "the token is not for this"),
        _ => ("UNAUTHORIZED", "authentication required"),
    };
    let error = json!({ "errors": [{ "code": code, "message": message }] });
    let error = (Extension(Why(message)), Json(error));
    (StatusCode::UNAUTHORIZED, headers, error).into_response()
}

pub fn router(settings: Arc<Settings>) -> Router {
    Router::new()
        .route(TOKEN_PATH, get(by_get).post(by_post))
        .with_state(settings)
}

/// `GET`: who it is stands in `Authorization: Basic`. There can be a `scope`
/// more than once.
async fn by_get(
    State(settings): State<Arc<Settings>>,
    from: Address,
    Query(query): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> Response {
    let all = |name| query.iter().filter(move |(of, _)| of == name);
    let scopes = all("scope").flat_map(|(_, scope)| Scope::read(scope));
    let offline = all("offline_token").any(|(_, value)| value == "true");
    let who = headers.get(header::AUTHORIZATION);
    let who = who.and_then(|value| basic_password(value.to_str().ok()?));
    let who = match who {
        Some((name, password)) => somebody(&settings, &name, &password, offline, from).await,
        None => Err(Refused::Wrong),
    };
    answer(&settings, who, scopes.collect(), offline)
}

/// `POST`, the same in the words of OAuth 2.
#[derive(Deserialize)]
struct Grant {
    grant_type: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    access_type: String,
}

async fn by_post(
    State(settings): State<Arc<Settings>>,
    from: Address,
    Form(grant): Form<Grant>,
) -> Response {
    let offline = grant.access_type == "offline";
    let who = match grant.grant_type.as_str() {
        "password" => {
            let (name, password) = (&grant.username, &grant.password);
            somebody(&settings, name, password, offline, from).await
        }
        "refresh_token" => {
            let who = settings.gate().refresh(&grant.refresh_token);
            who.ok_or(Refused::Wrong)
        }
        _ => {
            let error = json!({ "error": "unsupported_grant_type" });
            return (StatusCode::BAD_REQUEST, Json(error)).into_response();
        }
    };
    answer(&settings, who, Scope::read(&grant.scope), offline)
}

/// How long a person stays signed in at the registry.
const SIGNED_IN: Duration = Duration::from_secs(12 * 60 * 60);

/// Who has this name and this password. Whoever wants to stay signed in gets
/// a session for it.
async fn somebody(
    settings: &Settings,
    name: &str,
    password: &str,
    stays: bool,
    from: Address,
) -> Result<Somebody, Refused> {
    if let Ok(who) = settings.gate().read(password) {
        return Ok(who);
    }
    #[cfg(feature = "developer-mode")]
    if let Some(sub) = crate::portal::developers::sub(name, password) {
        let claims = crate::portal::developers::claims(sub);
        return claims.map(Somebody::from).ok_or(Refused::Wrong);
    }
    let server = &settings.sign_in;
    let signed_in = match server.check(name, password, from).await {
        // It was no token either.
        Err(Refused::Nobody) => return Err(Refused::Wrong),
        checked => checked?,
    };
    if signed_in.has_first_password {
        return Err(Refused::ChangeIt);
    }
    Ok(match stays {
        true => {
            let session = server.begin(&signed_in, Kind::Registry, SIGNED_IN, from);
            session.await?.into()
        }
        false => signed_in.into(),
    })
}

fn answer(
    settings: &Settings,
    who: Result<Somebody, Refused>,
    scopes: Vec<Scope>,
    offline: bool,
) -> Response {
    let who = match who {
        Ok(who) => who,
        Err(refused) => {
            // The codes of the OCI distribution specification.
            let (code, message) = match refused {
                Refused::Wrong | Refused::Nobody => (
                    "UNAUTHORIZED",
                    "this is neither the name and the password of a person nor a token of the \
                     server that counts"
                        .to_owned(),
                ),
                Refused::ChangeIt => ("DENIED", refused.text()),
                Refused::TooMany => ("TOOMANYREQUESTS", refused.text()),
                Refused::Failed => ("UNKNOWN", refused.text()),
            };
            let mut answer = refused.into_response();
            let error = json!({ "errors": [{ "code": code, "message": message }] });
            *answer.body_mut() = Body::from(error.to_string());
            answer.headers_mut().remove(header::CONTENT_LENGTH);
            return answer;
        }
    };
    let now = Utc::now();
    let key = settings.gate().key();
    let token = registry_token::issue(key, &who, scopes, now.timestamp());
    let refresh = offline.then(|| registry_token::issue_refresh(key, &who, now.timestamp()));
    let (Ok(token), Ok(refresh)) = (token, refresh.transpose()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Clients read one name or the other.
    let mut answer = json!({
        "token": token,
        "access_token": token,
        "expires_in": registry_token::lifetime(&who.claims, now.timestamp()),
        "issued_at": now.to_rfc3339(),
    });
    if let Some(refresh) = refresh {
        answer["refresh_token"] = refresh.into();
    }
    Json(answer).into_response()
}
