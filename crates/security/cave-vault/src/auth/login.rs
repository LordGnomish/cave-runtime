// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What all logins have in common: who may say which policies one gives, and
//! how the token is made.

use crate::VaultState;
use crate::core::Capability;
use crate::error::{VaultError, VaultResult};
use crate::response::VaultResponse;
use crate::token::CreateTokenParams;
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

/// Somebody who has signed in. The times are in seconds, and 0 is none.
#[derive(Default)]
pub(crate) struct SignedIn {
    pub policies: Vec<String>,
    pub ttl: i64,
    pub max_ttl: i64,
    pub period: i64,
    pub bound_cidrs: Vec<String>,
    pub metadata: Vec<(&'static str, String)>,
    pub display_name: Option<String>,
}

impl SignedIn {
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
        let token = state.token_store.write().await.create(&params, None)?;
        Ok(VaultResponse::new().with_auth(token.to_auth_info()))
    }
}
