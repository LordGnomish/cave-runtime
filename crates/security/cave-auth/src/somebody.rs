// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Whoever a token is of.

use crate::jwt_middleware::JwtClaims;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Whose a token of a person is. The server looks at every request whether it
/// still is: a token alone says how things were when it was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub person: Uuid,
    /// How often the password, the roles or the like of the person had changed
    /// when the token was made.
    pub changes: u64,
    /// The session the token goes with. There is none when a program has sent
    /// the name and the password for one token of the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Uuid>,
}

/// Whoever sends a request: a person whom the server keeps, or a program with
/// a token that is good until it ends (no `holder`).
#[derive(Debug, Clone)]
pub struct Somebody {
    pub claims: JwtClaims,
    pub holder: Option<Holder>,
}

impl From<JwtClaims> for Somebody {
    fn from(claims: JwtClaims) -> Self {
        Self {
            claims,
            holder: None,
        }
    }
}
