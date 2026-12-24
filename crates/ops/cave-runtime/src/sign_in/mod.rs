// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How people sign in, and what they do with the people of the server.
//!
//! - [`portal`] is how a browser gets a session, and [`session`] is what it
//!   keeps of it;
//! - this has what the sign-in page, the registry and the change of a password
//!   have in common: who it is, at the pace that [`cave_auth::pace`] allows;
//! - [`api`] is for programs, `cavectl user` first of all;
//! - [`outside`] is for an account at a provider elsewhere;
//! - [`numbers`] is what `/metrics` says about them;
//! - [`pages`] is the same for the portal.
//!
//! The people themselves are in [`cave_auth::people`]. In developer mode there
//! are none, and the sign-in page has the two users of that mode.

mod api;
mod numbers;
pub mod outside;
mod pages;
pub mod portal;
pub mod session;

use crate::front_door::{AUDIT, Allowed};
use async_trait::async_trait;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::{Extension, Router};
pub use cave_auth::address::Address;
use cave_auth::cookies::Cookies;
use cave_auth::oauth_endpoints::users::{Attempt, Checked, Users};
use cave_auth::pace::{LONGEST, Pace, TooMany};
use cave_auth::people::{Gate, Kind, People, PeopleError, SignedIn};
use cave_auth::signing_key::{SigningKey, SigningKeyError};
use numbers::Counts;
pub use outside::Outside;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

pub struct SignIn {
    pub gate: Gate,
    pub cookies: Cookies,
    pace: Pace,
    counts: Counts,
    origins: Allowed,
    outside: Option<Arc<Outside>>,
}

/// Why somebody is not signed in.
#[derive(Debug)]
pub enum Refused {
    /// The name or the password is not right.
    Wrong,
    /// There are no people here: there is no data folder, or it is developer
    /// mode.
    Nobody,
    /// The password is the one that the server has made for the first
    /// administrator.
    ChangeIt,
    TooMany,
    /// The reason is in the log.
    Failed,
}

impl SignIn {
    pub fn new(
        key: SigningKey,
        people: Option<People>,
        origins: Allowed,
        outside: Option<Outside>,
    ) -> Self {
        let has_people = people.is_some();
        Self {
            cookies: Cookies::new(&key),
            gate: Gate::new(key, people),
            pace: Pace::default(),
            counts: Counts::default(),
            origins,
            // Its accounts are of the people here.
            outside: outside.filter(|_| has_people).map(Arc::new),
        }
    }

    pub fn origins(&self) -> &Allowed {
        &self.origins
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
            Ok(session) => {
                let session = session.ok_or(Refused::Wrong)?;
                let (by, from) = (&session.claims.sub, from.text());
                tracing::info!(target: AUDIT, %by, %from, ?kind, "signed in");
                Ok(session)
            }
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

fn not_issued(error: SigningKeyError) -> Refused {
    tracing::error!(%error, "no session issued");
    Refused::Failed
}

/// The people are the users of the realm that the portal signs in at.
#[async_trait]
impl Users for SignIn {
    async fn check(&self, attempt: Attempt<'_>) -> Checked {
        let Attempt {
            username: name,
            password,
            new_password,
            from,
        } = attempt;
        #[cfg(feature = "developer-mode")]
        if crate::portal::auth::dev_mode_enabled() {
            let sub = crate::portal::developers::sub(name, password);
            return match sub {
                Some(sub) => Checked::Right {
                    sub: sub.into(),
                    holder: None,
                },
                None => Refused::Wrong.into(),
            };
        }
        let signed_in = match SignIn::check(self, name, password, from).await {
            Ok(signed_in) => signed_in,
            Err(refused) => return refused.into(),
        };
        if !signed_in.has_first_password {
            return right(signed_in);
        }
        // The one that the server has made, and that is in a file.
        let Some(new) = new_password else {
            return Checked::ChangeIt(None);
        };
        match self.change_password(name, password, new, from).await {
            Ok(()) => {}
            Err(Problem(status, text)) if status.is_client_error() => {
                return Checked::ChangeIt(Some(text));
            }
            Err(Problem(status, text)) => {
                return Checked::No {
                    status,
                    text,
                    again: None,
                };
            }
        }
        match SignIn::check(self, name, new, from).await {
            Ok(signed_in) => right(signed_in),
            Err(refused) => refused.into(),
        }
    }

    fn more(&self, hidden: &str, state: &str) -> String {
        #[cfg(feature = "developer-mode")]
        if crate::portal::auth::dev_mode_enabled() {
            return crate::portal::developers::buttons(hidden);
        }
        let _ = hidden;
        let outside = self.outside.as_ref();
        outside.map_or_else(String::new, |outside| outside.link(state))
    }
}

fn right(signed_in: SignedIn) -> Checked {
    Checked::Right {
        sub: signed_in.holder.person.to_string(),
        holder: Some(signed_in.holder),
    }
}

impl From<Refused> for Checked {
    fn from(refused: Refused) -> Self {
        let again = matches!(refused, Refused::TooMany).then(|| LONGEST.as_secs());
        Self::No {
            status: refused.status(),
            text: refused.text(),
            again,
        }
    }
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
            Self::Nobody | Self::ChangeIt => StatusCode::FORBIDDEN,
            Self::TooMany => StatusCode::TOO_MANY_REQUESTS,
            Self::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Wrong => "The name or the password is not right".into(),
            Self::Nobody => {
                "This server has no people: it keeps them in its data folder (--data-dir or \
                 CAVE_DATA_DIR), and the log says why it does not"
                    .into()
            }
            Self::ChangeIt => "This password is the one that the server has made. Sign in to the \
                               portal, which asks for another one"
                .into(),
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
            PeopleError::NameTaken | PeopleError::AccountTaken | PeopleError::LastAdministrator => {
                StatusCode::CONFLICT
            }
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

pub fn router(sign_in: Arc<SignIn>) -> anyhow::Result<Router> {
    let of_people = Router::new()
        .merge(api::router())
        .merge(pages::router())
        .merge(outside::router(&sign_in))
        .with_state(sign_in.clone());
    Ok(of_people.merge(portal::router(sign_in)?))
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
        let server = Arc::new(SignIn::new(key, Some(people), Allowed::default(), None));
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
