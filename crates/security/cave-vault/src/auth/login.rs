// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What all logins have in common: who may say which policies one gives, and
//! how the token is made.

use crate::VaultState;
use crate::core::Capability;
use crate::error::{VaultError, VaultResult};
use crate::response::VaultResponse;
use crate::token::{CreateTokenParams, Origin};
use axum::http::HeaderMap;
use std::collections::HashMap;

/// Whether the token in `headers` may give `policies` to whoever signs in.
///
/// It gives the ones it has, and `default`, which every token has. More than
/// that needs `sudo` on `auth/token/create`, as it does for a new token. No
/// login gives `root`, and it is refused when it is written.
pub(crate) async fn may_give(
    state: &VaultState,
    headers: &HeaderMap,
    policies: &[String],
) -> VaultResult<()> {
    refuse_root(policies)?;
    let id = super::token::extract_token(headers)?;
    let held = {
        let tokens = state.token_store.read().await;
        let token = tokens.lookup(&id);
        token.map_or_else(Vec::new, |token| token.policies.clone())
    };
    let is_more = |name: &&String| *name != "default" && !held.contains(name);
    let Some(missing) = policies.iter().find(is_more) else {
        return Ok(());
    };
    let store = state.policy_store.read().await;
    if store.check(&held, "auth/token/create", &Capability::Sudo) {
        return Ok(());
    }
    Err(VaultError::NotAllowed(format!(
        "to give the policy {missing:?} it takes that policy, or `sudo` on auth/token/create"
    )))
}

fn refuse_root(policies: &[String]) -> VaultResult<()> {
    if policies.iter().any(|name| name == "root") {
        return Err(VaultError::InvalidRequest(
            "a login does not give the policy `root`".into(),
        ));
    }
    Ok(())
}

/// Looks at the user or the role that the token `id` is from before it is
/// renewed. It has to be there, a user with the same policies, and the token
/// gets the times that they have now. A token from no login passes.
pub(crate) async fn may_renew(state: &VaultState, id: &str) -> VaultResult<()> {
    let (origin, policies) = {
        let tokens = state.token_store.read().await;
        let Some(origin) = tokens.origin(id).cloned() else {
            return Ok(());
        };
        let held = tokens.lookup(id).map(|token| token.policies.clone());
        (origin, held.unwrap_or_default())
    };
    let times = match &origin {
        Origin::Approle(name) => {
            let store = state.approle_store.read().await;
            let role = store.roles.get(name);
            role.map(|role| (role.token_ttl, role.token_max_ttl, role.period))
        }
        Origin::Jwt(name) => {
            let store = state.oidc_store.read().await;
            let role = store.roles.get(name);
            role.map(|role| (role.token_ttl, role.token_max_ttl, 0))
        }
        Origin::Kubernetes(name) => {
            let store = state.kubernetes_store.read().await;
            let role = store.roles.get(name);
            role.map(|role| (role.token_ttl, role.token_max_ttl, 0))
        }
        Origin::Userpass(name) => {
            let store = state.userpass_store.read().await;
            let user = store.users.get(name);
            if user.is_some_and(|user| !are_same(&user.policies, &policies)) {
                return Err(VaultError::InvalidRequest(
                    "the policies of the user have changed: sign in again".into(),
                ));
            }
            user.map(|user| (user.token_ttl, user.token_max_ttl, 0))
        }
    };
    let Some((ttl, max_ttl, period)) = times else {
        return Err(VaultError::InvalidRequest(
            "the user or the role that the token is from is not there any more".into(),
        ));
    };
    let mut tokens = state.token_store.write().await;
    tokens.set_times(id, ttl, max_ttl, period);
    Ok(())
}

/// Whether both name the same policies. `default` is in every token.
fn are_same(one: &[String], other: &[String]) -> bool {
    let is_in = |all: &[String], name: &String| name == "default" || all.contains(name);
    one.iter().all(|name| is_in(other, name)) && other.iter().all(|name| is_in(one, name))
}

/// Somebody who has signed in. The times are in seconds, and 0 is none.
pub(crate) struct SignedIn {
    pub origin: Origin,
    pub policies: Vec<String>,
    pub ttl: i64,
    pub max_ttl: i64,
    pub period: i64,
    pub bound_cidrs: Vec<String>,
    pub metadata: Vec<(&'static str, String)>,
    pub display_name: Option<String>,
}

impl SignedIn {
    pub fn by(origin: Origin) -> Self {
        Self {
            origin,
            policies: Vec::new(),
            ttl: 0,
            max_ttl: 0,
            period: 0,
            bound_cidrs: Vec::new(),
            metadata: Vec::new(),
            display_name: None,
        }
    }

    /// Answers with a new token.
    pub async fn answer(self, state: &VaultState) -> VaultResult<VaultResponse> {
        refuse_root(&self.policies)?;
        let metadata = self.metadata.into_iter();
        let metadata: HashMap<_, _> = metadata.map(|(name, v)| (name.to_owned(), v)).collect();
        let params = CreateTokenParams {
            policies: Some(self.policies),
            ttl: Some(self.ttl.to_string()),
            max_ttl: self.max_ttl,
            period: Some(self.period.to_string()),
            renewable: Some(true),
            no_parent: Some(true),
            bound_cidrs: Some(self.bound_cidrs),
            metadata: Some(metadata),
            display_name: self.display_name,
            ..Default::default()
        };
        let mut store = state.token_store.write().await;
        let token = store.create(&params, None)?;
        store.set_origin(&token.id, self.origin);
        drop(store);
        Ok(VaultResponse::new().with_auth(token.to_auth_info()))
    }
}
