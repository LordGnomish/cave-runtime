// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How people sign in, and what they do with the people of the server.
//!
//! - this has what the sign-in page, the registry and the change of a password
//!   have in common: who it is, at the pace that [`cave_auth::pace`] allows;
//! - [`api`] is for programs, `cavectl user` first of all;
//! - [`numbers`] is for whoever watches the server;
//! - [`pages`] is the same for the portal.
//!
//! The people themselves are in [`cave_auth::people`]. In developer mode there
//! are none, and the sign-in page has the two users of that mode.

mod api;
mod numbers;
mod pages;

use crate::front_door::Allowed;
use axum::http::{HeaderMap, StatusCode, Uri, header, request::Parts};
use axum::response::{IntoResponse, Json, Response};
use axum::{Extension, Router, extract::FromRequestParts};
use cave_auth::pace::{LONGEST, Pace, TooMany};
use cave_auth::people::{Gate, Kind, People, PeopleError, SignedIn};
use cave_auth::signing_key::SigningKey;
use numbers::Counts;
use serde_json::json;
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

pub struct SignIn {
    pub gate: Gate,
    pace: Pace,
    counts: Counts,
    origins: Allowed,
}

/// Why somebody is not signed in.
#[derive(Debug)]
pub enum Refused {
    /// The name or the password is not right.
    Wrong,
    /// There are no people here: there is no data folder, or it is developer
    /// mode.
    Nobody,
    TooMany,
    /// The reason is in the log.
    Failed,
}

/// The address of whoever asks, if it is known. The front door puts it into the
/// request.
#[derive(Clone, Copy)]
pub struct Address(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Address {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let address = parts.extensions.get::<Self>();
        Ok(address.copied().unwrap_or(Self(None)))
    }
}

impl Address {
    fn text(self) -> String {
        self.0.map(|ip| ip.to_string()).unwrap_or_default()
    }
}

impl SignIn {
    pub fn new(key: SigningKey, people: Option<People>, origins: Allowed) -> Self {
        Self {
            gate: Gate::new(key, people),
            pace: Pace::default(),
            counts: Counts::default(),
            origins,
        }
    }

    pub fn origins(&self) -> &Allowed {
        &self.origins
    }

    /// Whether the browser is at a page with `https`. The server itself has no
    /// certificate for this port: a proxy in front of it has, and
    /// `CAVE_ALLOWED_ORIGINS` names it. Nobody gets here from another origin.
    pub fn is_over_https(&self, uri: &Uri, headers: &HeaderMap) -> bool {
        let origin = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok());
        let by_origin = origin.is_some_and(|origin| origin.starts_with("https://"));
        let host = crate::front_door::host(uri, headers);
        by_origin || host.is_some_and(|host| self.origins.scheme_for(&host) == "https")
    }

    /// Who has this name and this password. It counts how often that was not
    /// right, for the address `from`.
    pub async fn check(
        &self,
        name: &str,
        password: &str,
        from: Address,
    ) -> Result<SignedIn, Refused> {
        let looked = self.look(name, password, from).await;
        self.counts.count(looked.as_ref().err());
        looked
    }

    async fn look(&self, name: &str, password: &str, from: Address) -> Result<SignedIn, Refused> {
        let people = self.gate.people().ok_or(Refused::Nobody)?;
        let signed_in = async {
            people
                .sign_in(name, password)
                .await?
                .ok_or(PeopleError::Wrong)
        };
        self.tried(from, signed_in).await
    }

    /// Changes the password of somebody who has the present one, at the same
    /// pace.
    async fn change_password(
        &self,
        name: &str,
        present: &str,
        new: &str,
        from: Address,
    ) -> Result<(), Problem> {
        // The place is free when this comes back: the change can take longer.
        let signed_in = self.look(name, present, from).await?;
        let people = self.gate.people().ok_or(Refused::Nobody)?;
        people.replace_password(&signed_in, present, new).await?;
        tracing::info!("a person has changed their password");
        Ok(())
    }

    /// Begins a session for somebody whose password was right.
    pub async fn begin(
        &self,
        signed_in: &SignedIn,
        kind: Kind,
        lifetime: Duration,
        from: Address,
    ) -> Result<SignedIn, Refused> {
        let people = self.gate.people().ok_or(Refused::Nobody)?;
        let begun = people.begin(signed_in, kind, lifetime, &from.text()).await;
        match begun {
            // The person has changed a moment ago.
            Ok(session) => session.ok_or(Refused::Wrong),
            Err(error) => {
                tracing::error!(%error, "nobody can sign in");
                Err(Refused::Failed)
            }
        }
    }

    async fn tried<T>(
        &self,
        from: Address,
        work: impl Future<Output = Result<T, PeopleError>>,
    ) -> Result<T, Refused> {
        let one = self.pace.begin(from.0).await?;
        match work.await {
            Ok(done) => {
                one.right();
                Ok(done)
            }
            Err(PeopleError::Wrong) => {
                log_wrong(from);
                Err(Refused::Wrong)
            }
            // Nobody has looked at the password, so it was not wrong.
            Err(PeopleError::Busy) => {
                one.right();
                Err(Refused::TooMany)
            }
            Err(error) => {
                tracing::error!(%error, "nobody can sign in");
                one.right();
                Err(Refused::Failed)
            }
        }
    }
}

/// Without the name: it can be the password, in the wrong field.
fn log_wrong(from: Address) {
    tracing::warn!(from = %from.text(), "a wrong try to sign in");
}

impl From<TooMany> for Refused {
    fn from(_: TooMany) -> Self {
        Self::TooMany
    }
}

impl Refused {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Wrong => StatusCode::UNAUTHORIZED,
            Self::Nobody => StatusCode::FORBIDDEN,
            Self::TooMany => StatusCode::TOO_MANY_REQUESTS,
            Self::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Wrong => "The name or the password is not right".into(),
            Self::Nobody => {
                "Dev login disabled, and this server has no people: it keeps them in its data \
                 folder (--data-dir or CAVE_DATA_DIR), and the log says why it does not"
                    .into()
            }
            Self::TooMany => TooMany.to_string(),
            Self::Failed => "The server cannot look who it is; the reason is in its log".into(),
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let body = Json(json!({ "error": self.text() }));
        let mut answer = (self.status(), body).into_response();
        if matches!(self, Self::TooMany) {
            let seconds = LONGEST.as_secs().into();
            answer.headers_mut().insert(header::RETRY_AFTER, seconds);
        }
        answer
    }
}

/// Why a change is not made: the status, and the words for whoever asked.
#[derive(Debug)]
struct Problem(StatusCode, String);

impl From<PeopleError> for Problem {
    fn from(error: PeopleError) -> Self {
        let status = match &error {
            PeopleError::NoSuchPerson => StatusCode::NOT_FOUND,
            PeopleError::NameTaken | PeopleError::LastAdministrator => StatusCode::CONFLICT,
            PeopleError::Invalid(_) => StatusCode::BAD_REQUEST,
            // Not 401: whoever asks can have a good session.
            PeopleError::Wrong => StatusCode::UNPROCESSABLE_ENTITY,
            PeopleError::Busy => StatusCode::SERVICE_UNAVAILABLE,
            _ => {
                tracing::error!(%error, "a change of the people is not made");
                let text = "the change is not made; the reason is in the log of the server";
                return Self(StatusCode::INTERNAL_SERVER_ERROR, text.into());
            }
        };
        Self(status, error.to_string())
    }
}

impl From<Refused> for Problem {
    fn from(refused: Refused) -> Self {
        if matches!(refused, Refused::Nobody) {
            let text = "this server keeps no people: it is in developer mode, or it has no data \
                        folder, or the log says why";
            return Self(StatusCode::CONFLICT, text.into());
        }
        if matches!(refused, Refused::Wrong) {
            return PeopleError::Wrong.into();
        }
        Self(refused.status(), refused.text())
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let Self(status, error) = self;
        let mut answer = (status, Json(json!({ "error": error }))).into_response();
        let goes_by = [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ];
        if goes_by.contains(&status) {
            let seconds = LONGEST.as_secs().into();
            answer.headers_mut().insert(header::RETRY_AFTER, seconds);
        }
        answer
    }
}

/// The people of the server, for whoever may change them.
fn people(sign_in: &SignIn) -> Result<&People, Problem> {
    let people = sign_in.gate.people();
    people.ok_or_else(|| Refused::Nobody.into())
}

/// Whose session it is that asks, if it is one of a person.
type Mine = Option<Extension<cave_auth::people::Holder>>;

pub fn router(sign_in: Arc<SignIn>) -> Router {
    Router::new()
        .merge(api::router())
        .merge(numbers::router())
        .merge(pages::router())
        .with_state(sign_in)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It is not the fault of whoever asks, and goes by.
    #[test]
    fn too_many_at_once_is_said_with_when_to_come_again() {
        let answer = Problem::from(PeopleError::Busy).into_response();
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(answer.headers().contains_key(header::RETRY_AFTER));
        let answer = Problem::from(Refused::TooMany).into_response();
        assert_eq!(answer.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(answer.headers().contains_key(header::RETRY_AFTER));
    }

    /// The place of whoever changes a password is free as soon as the present
    /// one was right: the change can wait for another server.
    #[tokio::test]
    async fn nobody_waits_for_the_change_of_a_password() {
        use nix::fcntl::{Flock, FlockArg};
        let folder = tempfile::tempdir().unwrap();
        let (people, file) = People::open(folder.path()).await.unwrap();
        let password = std::fs::read_to_string(file.unwrap()).unwrap();
        let password = password.trim_end().to_owned();
        let (key, _) = cave_auth::signing_key::in_folder(folder.path()).unwrap();
        let server = Arc::new(SignIn::new(key, Some(people), Allowed::default()));
        let lock = std::fs::File::create(folder.path().join("people.lock")).unwrap();
        let lock = Flock::lock(lock, FlockArg::LockExclusive).unwrap();
        let changes: Vec<_> = (0..cave_auth::passwords::at_once())
            .map(|_| {
                let (server, password) = (server.clone(), password.clone());
                let new = "another password, as long";
                let change = async move {
                    server
                        .change_password("admin", &password, new, Address(None))
                        .await
                };
                tokio::spawn(change)
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let looked = server.check("admin", &password, Address(None));
        let looked = tokio::time::timeout(Duration::from_secs(5), looked).await;
        assert!(looked.expect("there is a place").is_ok());
        drop(lock);
        let done = futures::future::join_all(changes).await;
        assert!(done.into_iter().any(|change| change.unwrap().is_ok()));
    }
}
