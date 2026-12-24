// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which tokens the server takes.

use super::{Holder, People, SignedIn, Somebody};
use crate::jwt_middleware::{JwtClaims, read_token};
use crate::registry_token::{self, Scope};
use crate::signing_key::{SigningKey, SigningKeyError};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// Reads tokens: with the key they are signed with, and with the people whose
/// sessions some of them are of.
#[derive(Clone)]
pub struct Gate {
    key: SigningKey,
    people: Option<People>,
}

/// What a token of a person says beside the rest.
#[derive(Serialize, Deserialize)]
struct WithHolder<T> {
    #[serde(flatten)]
    rest: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cave_holder: Option<Holder>,
}

impl Gate {
    pub fn new(key: SigningKey, people: Option<People>) -> Self {
        Self { key, people }
    }

    pub fn key(&self) -> &SigningKey {
        &self.key
    }

    pub fn people(&self) -> Option<&People> {
        self.people.as_ref()
    }

    /// The token of a session.
    pub fn token(&self, signed_in: &SignedIn) -> Result<String, SigningKeyError> {
        self.key.sign(&WithHolder {
            rest: &signed_in.claims,
            cave_holder: Some(signed_in.holder.clone()),
        })
    }

    /// Who has this token. For a person that is what the server knows of them
    /// now. The error is for the log and has nothing of the token in it.
    pub fn read(&self, token: &str) -> Result<Somebody, String> {
        let claims = read_token(self.key.as_str(), token)?;
        // The signature is good, so this is what the server has written.
        let Some(holder) = holder_in(token)? else {
            return Ok(claims.into());
        };
        let now = self.now(&holder, claims.exp as i64);
        Ok(Somebody {
            claims: now.ok_or("the session has ended")?,
            holder: Some(holder),
        })
    }

    /// Whether `token` is one of the registry that is good, and if so, whether
    /// it is for all of `wanted`.
    pub fn registry(&self, token: &str, wanted: &[Scope]) -> Option<bool> {
        let good = |holder: &Holder| self.now(holder, 0).is_some();
        registry_token::allows(&self.key, token, wanted, good)
    }

    /// Who a refresh token of the registry is for. What a person may do is
    /// looked up again.
    pub fn refresh(&self, token: &str) -> Option<Somebody> {
        let mut who = registry_token::read_refresh(&self.key, token)?;
        if let Some(holder) = &who.holder {
            who.claims = self.now(holder, who.claims.exp as i64)?;
        }
        Some(who)
    }

    fn now(&self, holder: &Holder, until: i64) -> Option<JwtClaims> {
        self.people.as_ref()?.now(holder, until)
    }
}

fn holder_in(token: &str) -> Result<Option<Holder>, String> {
    #[derive(Deserialize)]
    struct Nothing {}
    let said = token.split('.').nth(1).unwrap_or_default();
    let said = URL_SAFE_NO_PAD.decode(said).map_err(|e| e.to_string())?;
    let said: Result<WithHolder<Nothing>, _> = serde_json::from_slice(&said);
    // One that cannot be read is not the same as none.
    said.map(|said| said.cave_holder)
        .map_err(|_| "it does not say whose it is".into())
}
