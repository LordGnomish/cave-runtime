// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The tokens of the image registry.
//!
//! A client that asks the registry without one is told where to get one, for
//! which service and for what (RFC 6750, and the token authentication of the
//! Docker registry that the OCI distribution specification refers to). It goes
//! there with a name and a password or with a refresh token, and comes back
//! with a token for just that.
//!
//! They are signed with the key of the server's other tokens and are not
//! interchangeable with them: these have an audience and no `email`, which
//! those need.

use crate::access::Access;
use crate::jwt_middleware::JwtClaims;
use crate::signing_key::{SigningKey, SigningKeyError};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;

/// The name of the registry in `service` and in the audience of its tokens.
pub const SERVICE: &str = "cave-registry";
const REFRESH: &str = "cave-registry-refresh";
/// How long a token is good for at most, in seconds. The client asks for the
/// next one.
const LIFETIME: i64 = 5 * 60;
/// How long somebody stays signed in at most, in seconds.
const REFRESH_LIFETIME: i64 = 12 * 60 * 60;

/// Something in the registry and what is done with it, `type:name:actions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub actions: Vec<String>,
}

impl Scope {
    pub fn repository(name: &str, action: &str) -> Self {
        Self {
            kind: "repository".into(),
            name: name.into(),
            actions: vec![action.into()],
        }
    }

    /// The list of all repositories.
    pub fn catalog() -> Self {
        Self {
            kind: "registry".into(),
            name: "catalog".into(),
            actions: vec!["*".into()],
        }
    }

    /// The scopes in `text`, which are separated by spaces. The name can have
    /// colons: a repository can begin with the host and the port of another
    /// registry. What is not a scope is left out.
    pub fn read(text: &str) -> Vec<Self> {
        let scopes = text.split(' ').filter_map(|scope| {
            let (kind, rest) = scope.split_once(':')?;
            let (name, actions) = rest.rsplit_once(':')?;
            Some(Self {
                kind: kind.into(),
                name: name.into(),
                actions: actions.split(',').map(str::to_owned).collect(),
            })
        });
        scopes.collect()
    }

    /// Whether somebody with `claims` may do all of this.
    pub fn is_for(&self, claims: &JwtClaims) -> bool {
        let may = |action: &String| self.access(action).is_for(Some(claims));
        self.actions.iter().all(may)
    }

    /// What of this somebody with `claims` may do.
    fn for_somebody(mut self, claims: &JwtClaims) -> Self {
        let mut actions = std::mem::take(&mut self.actions);
        actions.retain(|action| self.access(action).is_for(Some(claims)));
        self.actions = actions;
        self
    }

    fn access(&self, action: &str) -> Access {
        match (self.kind.as_str(), action) {
            ("repository", "pull") => Access::Reader,
            ("registry", "*") if self.name == "catalog" => Access::Reader,
            ("repository", "push") => Access::Writer,
            _ => Access::PlatformAdmin,
        }
    }

    fn has(&self, wanted: &Self) -> bool {
        let has = |action| self.actions.contains(action);
        self.kind == wanted.kind && self.name == wanted.name && wanted.actions.iter().all(has)
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.kind, self.name, self.actions.join(","))
    }
}

#[derive(Serialize, Deserialize)]
struct RegistryClaims {
    sub: String,
    aud: String,
    iat: i64,
    exp: i64,
    access: Vec<Scope>,
}

#[derive(Serialize, Deserialize)]
struct RefreshClaims {
    sub: String,
    aud: String,
    iat: i64,
    exp: i64,
    roles: Vec<String>,
}

/// When something ends that is good for `lifetime` from `now` on: not after
/// what somebody has signed in with, which `claims` are of.
fn end(claims: &JwtClaims, lifetime: i64, now: i64) -> i64 {
    let sign_in = i64::try_from(claims.exp).unwrap_or(i64::MAX);
    sign_in.min(now + lifetime)
}

/// How many seconds a token is good for that [`issue`] makes for `claims`.
pub fn lifetime(claims: &JwtClaims, now: i64) -> i64 {
    end(claims, LIFETIME, now) - now
}

/// A token for what somebody with `claims` may do of `scopes`, good from
/// `now` on.
pub fn issue(
    key: &SigningKey,
    claims: &JwtClaims,
    scopes: Vec<Scope>,
    now: i64,
) -> Result<String, SigningKeyError> {
    let scopes = scopes.into_iter().map(|scope| scope.for_somebody(claims));
    key.sign(&RegistryClaims {
        sub: claims.sub.clone(),
        aud: SERVICE.into(),
        iat: now,
        exp: end(claims, LIFETIME, now),
        access: scopes.filter(|scope| !scope.actions.is_empty()).collect(),
    })
}

/// What a client keeps in the place of the password. One that is made for
/// another one ends with that one.
pub fn issue_refresh(
    key: &SigningKey,
    claims: &JwtClaims,
    now: i64,
) -> Result<String, SigningKeyError> {
    key.sign(&RefreshClaims {
        sub: claims.sub.clone(),
        aud: REFRESH.into(),
        iat: now,
        exp: end(claims, REFRESH_LIFETIME, now),
        roles: claims.roles.clone(),
    })
}

/// Who a refresh token is for.
pub fn read_refresh(key: &SigningKey, token: &str) -> Option<JwtClaims> {
    let refresh: RefreshClaims = read(key, token, REFRESH)?;
    Some(JwtClaims {
        sub: refresh.sub,
        email: String::new(),
        roles: refresh.roles,
        tenant_id: None,
        exp: refresh.exp as usize,
    })
}

/// Whether `token` is one of the registry, and if so, whether it is for all of
/// `wanted`.
pub fn allows(key: &SigningKey, token: &str, wanted: &[Scope]) -> Option<bool> {
    let claims: RegistryClaims = read(key, token, SERVICE)?;
    let is_in = |wanted| claims.access.iter().any(|scope| scope.has(wanted));
    Some(wanted.iter().all(is_in))
}

fn read<T: DeserializeOwned>(key: &SigningKey, token: &str, audience: &str) -> Option<T> {
    let mut rules = Validation::new(Algorithm::HS256);
    rules.set_audience(&[audience]);
    rules.set_required_spec_claims(&["exp", "aud"]);
    let key = DecodingKey::from_secret(key.as_str().as_bytes());
    Some(decode(token, &key, &rules).ok()?.claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jwt_middleware::read_token;
    use crate::signing_key::in_folder;
    use chrono::Utc;

    fn key() -> SigningKey {
        let folder = tempfile::tempdir().unwrap();
        in_folder(folder.path()).unwrap().0
    }

    fn somebody(role: &str) -> JwtClaims {
        JwtClaims {
            sub: "somebody".into(),
            email: "somebody@example.com".into(),
            roles: vec![role.into()],
            tenant_id: None,
            exp: Utc::now().timestamp() as usize + 60,
        }
    }

    #[test]
    fn a_scope_is_read_and_written() {
        let text = "repository:127.0.0.1:5000/a/b:pull,push registry:catalog:*";
        let scopes = Scope::read(text);
        assert_eq!(scopes[0].name, "127.0.0.1:5000/a/b");
        assert_eq!(scopes[0].actions, ["pull", "push"]);
        assert_eq!(scopes[1], Scope::catalog());
        assert_eq!(format!("{} {}", scopes[0], scopes[1]), text);
        assert_eq!(Scope::read("repository repository:a"), []);
    }

    #[test]
    fn a_token_is_for_what_the_role_may_do_of_what_was_asked() {
        let key = key();
        let asked = "repository:a/b:pull,push,delete";
        for (role, may) in [
            ("viewer", &["pull"][..]),
            ("developer", &["pull", "push"]),
            ("platform_admin", &["pull", "push", "delete"]),
            ("tenant_admin", &[]),
            ("nobody", &[]),
        ] {
            let now = Utc::now().timestamp();
            let token = issue(&key, &somebody(role), Scope::read(asked), now).unwrap();
            for action in ["pull", "push", "delete"] {
                let allows = |name| allows(&key, &token, &[Scope::repository(name, action)]);
                assert_eq!(
                    allows("a/b"),
                    Some(may.contains(&action)),
                    "{role} {action}"
                );
                assert_eq!(allows("a"), Some(false), "{role} {action}");
            }
        }
    }

    #[test]
    fn each_token_is_for_one_purpose() {
        let key = key();
        let admin = somebody("platform_admin");
        let now = Utc::now().timestamp();
        let session = key.sign(&admin).unwrap();
        let refresh = issue_refresh(&key, &admin, now).unwrap();
        let token = issue(&key, &admin, vec![Scope::catalog()], now).unwrap();
        for other in [&session, &refresh] {
            assert_eq!(allows(&key, other, &[]), None);
        }
        for other in [&session, &token] {
            assert!(read_refresh(&key, other).is_none());
        }
        for other in [&refresh, &token] {
            assert!(read_token(key.as_str(), other).is_err());
        }
        assert!(read_token(key.as_str(), &session).is_ok());
        assert_eq!(read_refresh(&key, &refresh).unwrap().roles, admin.roles);
        assert_eq!(allows(&key, &token, &[Scope::catalog()]), Some(true));
    }

    /// Somebody who signs in with a token is signed in for as long as that.
    #[test]
    fn nothing_outlives_the_sign_in() {
        let key = key();
        let now = Utc::now().timestamp();
        let mut admin = somebody("platform_admin");
        for (left, token_left, refresh_left) in [
            (2, 2, 2),
            (LIFETIME + 1, LIFETIME, LIFETIME + 1),
            (2 * REFRESH_LIFETIME, LIFETIME, REFRESH_LIFETIME),
        ] {
            admin.exp = (now + left) as usize;
            let ends = |token: &str, audience| -> i64 {
                let claims: serde_json::Value = read(&key, token, audience).unwrap();
                claims["exp"].as_i64().unwrap() - now
            };
            let token = issue(&key, &admin, vec![], now).unwrap();
            assert_eq!(ends(&token, SERVICE), token_left);
            let refresh = issue_refresh(&key, &admin, now).unwrap();
            assert_eq!(ends(&refresh, REFRESH), refresh_left);
            // The next one is not good for longer.
            let again = read_refresh(&key, &refresh).unwrap();
            let refresh = issue_refresh(&key, &again, now + 1).unwrap();
            assert_eq!(ends(&refresh, REFRESH), refresh_left);
        }
    }

    #[test]
    fn a_token_ends() {
        let key = key();
        let admin = somebody("platform_admin");
        let long_ago = Utc::now().timestamp() - 2 * REFRESH_LIFETIME;
        let refresh = issue_refresh(&key, &admin, long_ago).unwrap();
        assert!(read_refresh(&key, &refresh).is_none());
        let token = issue(&key, &admin, vec![], long_ago).unwrap();
        assert_eq!(allows(&key, &token, &[]), None);
    }
}
