// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is asked before a handler of the vault runs: is the vault open, is
//! there a token of this vault, and do its policies allow this request.

use crate::VaultState;
use crate::core::{Capability, PolicyRule};
use crate::error::{VaultError, Why};
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, MatchedPath, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::Response;
use serde::Deserialize;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

pub const VAULT_TOKEN_HEADER: &str = "X-Vault-Token";
pub const VAULT_NAMESPACE_HEADER: &str = "X-Vault-Namespace";

/// The largest body that is read to look at the names in it.
const LARGEST_BODY: usize = 32 * 1024 * 1024;

/// Answered whether the vault is sealed or not, and without a token.
const ABOUT_THE_SEAL: [&str; 5] = [
    "/v1/sys/health",
    "/v1/sys/init",
    "/v1/sys/seal-backends",
    "/v1/sys/seal-status",
    "/v1/sys/unseal",
];

/// Where a client brings something else than a token, and the handler checks
/// it: the logins, and the token of a wrapped answer.
const LOGINS: [&str; 8] = [
    "/v1/auth/approle/login",
    "/v1/auth/cert/login",
    "/v1/auth/jwt/login",
    "/v1/auth/kubernetes/login",
    "/v1/auth/ldap/login/{username}",
    "/v1/auth/oidc/login",
    "/v1/auth/userpass/login/{username}",
    "/v1/sys/wrapping/unwrap",
];

/// The routes whose GET answers with a list of names. It needs `list`.
const LISTS: [&str; 21] = [
    "/v1/auth/approle/role",
    "/v1/auth/cert/certs",
    "/v1/auth/jwt/role",
    "/v1/auth/kubernetes/role",
    "/v1/auth/ldap/groups",
    "/v1/auth/oidc/role",
    "/v1/auth/token/accessors",
    "/v1/auth/userpass/users",
    "/v1/aws/roles",
    "/v1/database/config",
    "/v1/database/roles",
    "/v1/identity/entity",
    "/v1/identity/entity-alias",
    "/v1/identity/group",
    "/v1/identity/group-alias",
    "/v1/pki/certs",
    "/v1/pki/roles",
    "/v1/ssh/roles",
    "/v1/sys/policies/acl",
    "/v1/totp/keys",
    "/v1/transit/keys",
];

/// The routes whose GET takes `?list=true`.
const LISTS_IF_ASKED: [&str; 2] = ["/v1/cubbyhole/{*path}", "/v1/secret/{*path}"];

/// The routes that touch what belongs to everybody. They need `sudo` besides
/// the capability of the method.
const NEEDS_SUDO: [&str; 8] = [
    "/v1/auth/token/accessors",
    "/v1/auth/token/create-orphan",
    "/v1/auth/token/revoke-orphan",
    "/v1/sys/audit",
    "/v1/sys/audit/{path}",
    "/v1/sys/auth/{path}",
    "/v1/sys/leases/lookup",
    "/v1/sys/seal",
];

/// Runs the handler if the vault is open and the token in `X-Vault-Token` may
/// do this. The policies are asked about the path that the handler gets.
pub async fn require_token(
    State(state): State<Arc<VaultState>>,
    route: MatchedPath,
    mut req: Request,
    next: Next,
) -> Result<Response, VaultError> {
    let route = route.as_str();
    if ABOUT_THE_SEAL.contains(&route) {
        return Ok(next.run(req).await);
    }
    if state.seal_state.read().await.is_sealed() {
        return Err(VaultError::Sealed);
    }
    if LOGINS.contains(&route) {
        let method = req.method().clone();
        // The name of a user is not in the log: it can be a password that was
        // typed in the wrong place.
        return Ok(looked_at(next.run(req).await, &method, route, &[]));
    }

    let id = token_of(req.headers())?;
    let from = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip());
    let token = state
        .token_store
        .write()
        .await
        .use_token(&id, from)
        .ok_or_else(|| {
            let reason = "no token of this vault that is good now and from this address";
            refused(req.method(), req.uri().path(), &[], reason);
            VaultError::BadToken
        })?;

    let path = path_of(req.uri(), route)?;
    let capability = needed(
        &state,
        route,
        &path,
        &token.accessor,
        req.method(),
        req.uri(),
    )
    .await?;
    let constrained: Vec<PolicyRule> = {
        let policies = state.policy_store.read().await;
        let may = |capability: &Capability| policies.check(&token.policies, &path, capability);
        let missing = [
            Some(&capability),
            NEEDS_SUDO.contains(&route).then_some(&Capability::Sudo),
        ];
        if let Some(missing) = missing.into_iter().flatten().find(|needed| !may(needed)) {
            let reason = format!("no policy gives `{}`", missing.name());
            refused(req.method(), &path, &token.policies, &reason);
            return Err(VaultError::PermissionDenied);
        }
        let rules = policies.rules_for(&token.policies, &path, &capability);
        if rules.iter().any(|rule| rule.is_unconstrained()) {
            Vec::new()
        } else {
            let mut rules: Vec<PolicyRule> = rules.into_iter().cloned().collect();
            for rule in &mut rules {
                let names = [
                    &mut rule.allowed_parameters,
                    &mut rule.denied_parameters,
                    &mut rule.required_parameters,
                ];
                for name in names.into_iter().flatten() {
                    *name = one_name(&path, name).to_owned();
                }
            }
            rules
        }
    };
    if !constrained.is_empty() {
        req = with_allowed_names(req, &capability, &constrained, &path, &token.policies).await?;
    }

    req.extensions_mut().insert(id);
    let method = req.method().clone();
    let answer = next.run(req).await;
    Ok(looked_at(answer, &method, &path, &token.policies))
}

/// Says in the log if a handler has refused the request.
fn looked_at(answer: Response, method: &Method, path: &str, policies: &[String]) -> Response {
    if answer.status() == StatusCode::FORBIDDEN {
        let why = answer.extensions().get::<Why>();
        let reason = why.map_or("the handler has refused it", |Why(reason)| reason);
        refused(method, path, policies, reason);
    }
    answer
}

/// Says in the log why a request is not answered. The client hears only that
/// it is not, and the token is not in the log.
fn refused(method: &Method, path: &str, policies: &[String], reason: &str) {
    tracing::debug!(%method, ?path, ?policies, reason, "refused");
}

fn token_of(headers: &HeaderMap) -> Result<String, VaultError> {
    headers
        .get(VAULT_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .ok_or(VaultError::BadToken)
}

/// The path without `/v1/`, decoded as the handler gets it.
fn path_of(uri: &Uri, route: &str) -> Result<String, VaultError> {
    let raw = uri.path().strip_prefix("/v1/").unwrap_or(uri.path());
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    let mut has_slash = false;
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let digits = [bytes.next(), bytes.next()].map(|digit| {
                let digit = char::from(digit.unwrap_or(b' ')).to_digit(16);
                digit.and_then(|digit| u8::try_from(digit).ok())
            });
            let [Some(high), Some(low)] = digits else {
                return Err(unreadable());
            };
            let byte = high * 16 + low;
            has_slash |= byte == b'/';
            byte
        } else {
            byte
        };
        decoded.push(byte);
    }
    // A name in the middle of a route does not become two.
    if has_slash && !route.ends_with("{*path}") {
        return Err(unreadable());
    }
    String::from_utf8(decoded).map_err(|_| unreadable())
}

fn unreadable() -> VaultError {
    VaultError::InvalidRequest("the path cannot be read".into())
}

#[derive(Deserialize)]
struct Asked {
    list: Option<String>,
}

async fn needed(
    state: &VaultState,
    route: &str,
    path: &str,
    accessor: &str,
    method: &Method,
    uri: &Uri,
) -> Result<Capability, VaultError> {
    Ok(match *method {
        Method::GET | Method::HEAD => {
            let asked = || {
                Query::<Asked>::try_from_uri(uri)
                    .is_ok_and(|Query(asked)| asked.list.as_deref() == Some("true"))
            };
            if LISTS.contains(&route) || (LISTS_IF_ASKED.contains(&route) && asked()) {
                Capability::List
            } else {
                Capability::Read
            }
        }
        Method::POST | Method::PUT => {
            if is_there(state, path, accessor).await {
                Capability::Update
            } else {
                Capability::Create
            }
        }
        Method::PATCH => Capability::Patch,
        Method::DELETE => Capability::Delete,
        _ => return Err(VaultError::PermissionDenied),
    })
}

/// Whether a write changes something. Only the stores of secrets tell a new
/// entry from a changed one; every other write is an `update`.
async fn is_there(state: &VaultState, path: &str, accessor: &str) -> bool {
    if let Some(path) = path.strip_prefix("secret/") {
        let store = state.kv1_store.read().await;
        let mount = store.data.get("secret");
        mount.is_some_and(|mount| mount.contains_key(path))
    } else if let Some(path) = path.strip_prefix("kv/data/") {
        let store = state.kv2_store.read().await;
        let mount = store.data.get("kv");
        mount.is_some_and(|mount| mount.contains_key(path))
    } else if let Some(path) = path.strip_prefix("cubbyhole/") {
        let store = state.cubbyhole_store.read().await;
        let own = store.data.get(accessor);
        own.is_some_and(|own| own.contains_key(path))
    } else {
        true
    }
}

/// Reads the body to compare the names in it with the rules. One rule that is
/// content is enough. The handler gets the same body.
async fn with_allowed_names(
    req: Request,
    capability: &Capability,
    rules: &[PolicyRule],
    path: &str,
    policies: &[String],
) -> Result<Request, VaultError> {
    let writes = matches!(
        capability,
        Capability::Create | Capability::Update | Capability::Patch
    );
    let (parts, body) = req.into_parts();
    let (names, body) = if writes {
        let body: Bytes = to_bytes(body, LARGEST_BODY)
            .await
            .map_err(|_| VaultError::InvalidRequest("the body cannot be read".into()))?;
        let names = names_in(&body)?;
        let names = names.iter().map(|name| one_name(path, name).to_owned());
        (names.collect(), Body::from(body))
    } else {
        (Vec::new(), body)
    };
    let mut reason = String::new();
    for rule in rules {
        // Answers are not wrapped here, so a rule that asks for it is not met.
        let met = if rule.min_wrapping_ttl_seconds > 0 {
            Err("the answer would have to be wrapped".to_owned())
        } else if writes {
            rule.check_parameters(&names)
        } else {
            Ok(())
        };
        match met {
            Ok(()) => return Ok(Request::from_parts(parts, body)),
            Err(why) => reason = why,
        }
    }
    refused(&parts.method, path, policies, &reason);
    Err(VaultError::PermissionDenied)
}

/// The name that a parameter of `path` is compared by. Some have an earlier one
/// as well (`alias` in the bodies of `auth::userpass` and `auth::approle`).
fn one_name<'a>(path: &str, name: &'a str) -> &'a str {
    let has_two = path.starts_with("auth/userpass/") || path.starts_with("auth/approle/");
    match name {
        "policies" if has_two => "token_policies",
        "token_period" if has_two => "period",
        _ => name,
    }
}

fn names_in(body: &[u8]) -> Result<Vec<String>, VaultError> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(body)
        .map(|body| body.into_iter().map(|(name, _)| name).collect())
        .map_err(|_| VaultError::InvalidRequest("the body is not a JSON object".into()))
}

/// Whether every address of `inner` is in `outer`, each an address or a network.
/// None if one is neither.
pub(crate) fn lies_in(inner: &str, outer: &str) -> Option<bool> {
    let length = |range: &str| match range.split_once('/') {
        Some((_, length)) => length.parse::<u32>().ok(),
        None if range.contains(':') => Some(128),
        None => Some(32),
    };
    let first = inner.split('/').next()?.trim().parse().ok()?;
    is_in(first, inner)?;
    Some(is_in(first, outer)? && length(inner)? >= length(outer)?)
}

/// Whether `address` is in `range`: an address, or a network like
/// `192.0.2.0/24`. None if `range` is neither.
pub(crate) fn is_in(address: IpAddr, range: &str) -> Option<bool> {
    let (network, length) = match range.split_once('/') {
        Some((network, length)) => (network, Some(length.parse::<u32>().ok()?)),
        None => (range, None),
    };
    let network: IpAddr = network.trim().parse().ok()?;
    let bits = |address: IpAddr| match address {
        IpAddr::V4(address) => (u128::from(u32::from(address)), 32),
        IpAddr::V6(address) => (u128::from(address), 128),
    };
    let address = address.to_canonical();
    let ((network_bits, size), (address_bits, address_size)) = (bits(network), bits(address));
    let length = length.unwrap_or(size);
    if length > size {
        return None;
    }
    let differs = (network_bits ^ address_bits)
        .checked_shr(size - length)
        .unwrap_or(0);
    Some(size == address_size && differs == 0)
}

#[cfg(test)]
mod tests {
    use super::{is_in, lies_in};

    #[test]
    fn a_range_is_an_address_or_a_network() {
        for (address, range, expected) in [
            ("192.0.2.7", "192.0.2.7", Some(true)),
            ("192.0.2.7", "192.0.2.0/24", Some(true)),
            ("192.0.2.7", "192.0.2.8/31", Some(false)),
            ("192.0.2.7", "0.0.0.0/0", Some(true)),
            ("::ffff:192.0.2.7", "192.0.2.0/24", Some(true)),
            ("2001:db8::1", "2001:db8::/32", Some(true)),
            ("2001:db8::1", "::/0", Some(true)),
            ("2001:db8::1", "0.0.0.0/0", Some(false)),
            ("192.0.2.7", "::/0", Some(false)),
            ("192.0.2.7", "192.0.2.0/33", None),
            ("192.0.2.7", "192.0.2.0/", None),
            ("192.0.2.7", "example.com", None),
        ] {
            let address = address.parse().unwrap();
            assert_eq!(is_in(address, range), expected, "{address} {range}");
        }
    }

    #[test]
    fn a_range_is_a_part_of_another() {
        for (inner, outer, expected) in [
            ("192.0.2.7", "192.0.2.7", Some(true)),
            ("192.0.2.7/32", "192.0.2.7", Some(true)),
            ("192.0.2.7", "192.0.2.0/24", Some(true)),
            ("192.0.2.0/25", "192.0.2.0/24", Some(true)),
            ("192.0.2.0/24", "192.0.2.0/25", Some(false)),
            ("192.0.2.0/24", "192.0.2.0", Some(false)),
            ("2001:db8::1/128", "2001:db8::1", Some(true)),
            ("2001:db8::/32", "192.0.2.0/24", Some(false)),
            ("192.0.2.0/33", "192.0.2.0/24", None),
            ("192.0.2.7", "example.com", None),
        ] {
            assert_eq!(lies_in(inner, outer), expected, "{inner} {outer}");
        }
    }
}
