// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@26.8.4 services/.../protocol/oidc/tokenexchange/StandardTokenExchangeProvider.java + RFC 8693 §4
//
//! Exchange policy — which clients may exchange to which audiences, and which
//! scopes they may have.
//!
//! In Keycloak a client has both by its scopes and their mappers. Here they are
//! two lists, and what is in none of them is not allowed.

use std::collections::HashSet;
use std::sync::Mutex;

#[derive(Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Deny,
}

pub struct ExchangePolicy {
    /// `(client_id, aud)` pairs that are explicitly allowed.
    grants: Mutex<HashSet<(String, String)>>,
    /// `client_id`s that may exchange to ANY audience (super-admin role).
    wildcard_clients: Mutex<HashSet<String>>,
    /// `(client_id, scope)` pairs that are allowed.
    scopes: Mutex<HashSet<(String, String)>>,
}

impl Default for ExchangePolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl ExchangePolicy {
    pub fn new() -> Self {
        Self {
            grants: Mutex::new(HashSet::new()),
            wildcard_clients: Mutex::new(HashSet::new()),
            scopes: Mutex::new(HashSet::new()),
        }
    }

    pub fn allow(&self, client_id: &str, audience: &str) {
        self.grants
            .lock()
            .unwrap()
            .insert((client_id.to_string(), audience.to_string()));
    }

    pub fn allow_any_audience(&self, client_id: &str) {
        self.wildcard_clients
            .lock()
            .unwrap()
            .insert(client_id.to_string());
    }

    /// Lets a client ask for `scope`. This is about the client alone: the scope
    /// need not be one of the subject token.
    pub fn allow_scope(&self, client_id: &str, scope: &str) {
        self.scopes
            .lock()
            .unwrap()
            .insert((client_id.to_string(), scope.to_string()));
    }

    /// Whether a client may have `scope`. Every client may ask for `openid`.
    pub fn has_scope(&self, client_id: &str, scope: &str) -> bool {
        let pair = (client_id.to_string(), scope.to_string());
        scope == "openid" || self.scopes.lock().unwrap().contains(&pair)
    }

    pub fn revoke(&self, client_id: &str, audience: &str) {
        self.grants
            .lock()
            .unwrap()
            .remove(&(client_id.to_string(), audience.to_string()));
    }

    pub fn decide(&self, client_id: &str, audience: &str) -> PolicyDecision {
        if self.wildcard_clients.lock().unwrap().contains(client_id) {
            return PolicyDecision::Allow;
        }
        if self
            .grants
            .lock()
            .unwrap()
            .contains(&(client_id.to_string(), audience.to_string()))
        {
            return PolicyDecision::Allow;
        }
        PolicyDecision::Deny
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_pair_denied() {
        let p = ExchangePolicy::new();
        assert_eq!(p.decide("c1", "aud-x"), PolicyDecision::Deny);
    }

    #[test]
    fn explicit_grant_allows() {
        let p = ExchangePolicy::new();
        p.allow("c1", "aud-x");
        assert_eq!(p.decide("c1", "aud-x"), PolicyDecision::Allow);
    }

    #[test]
    fn grant_is_pair_specific() {
        let p = ExchangePolicy::new();
        p.allow("c1", "aud-x");
        assert_eq!(p.decide("c1", "aud-y"), PolicyDecision::Deny);
        assert_eq!(p.decide("c2", "aud-x"), PolicyDecision::Deny);
    }

    #[test]
    fn wildcard_client_allows_any_audience() {
        let p = ExchangePolicy::new();
        p.allow_any_audience("super");
        assert_eq!(p.decide("super", "anything"), PolicyDecision::Allow);
        assert_eq!(p.decide("super", "other"), PolicyDecision::Allow);
    }

    #[test]
    fn revoke_removes_grant() {
        let p = ExchangePolicy::new();
        p.allow("c1", "aud-x");
        p.revoke("c1", "aud-x");
        assert_eq!(p.decide("c1", "aud-x"), PolicyDecision::Deny);
    }
}
