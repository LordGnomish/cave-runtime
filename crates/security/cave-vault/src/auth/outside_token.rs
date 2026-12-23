// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Tokens that another party has signed, for the logins `jwt`, `oidc` and
//! `kubernetes`.

use crate::error::{VaultError, VaultResult};
use jsonwebtoken::{Algorithm, AlgorithmFamily, DecodingKey, Validation, decode, decode_header};
use serde_json::Value;

/// The claims of `jwt`, if one of `keys` (public keys as PEM) has signed it
/// and it is in its time. `exp` is required. `algorithms` are the names of the
/// ones that are allowed; an empty list allows all that have a public key.
///
/// The refusal does not say what is wrong with the token.
pub(super) fn claims(jwt: &str, keys: &[String], algorithms: &[String]) -> VaultResult<Value> {
    let header = decode_header(jwt).map_err(|_| VaultError::PermissionDenied)?;
    let name = format!("{:?}", header.alg);
    if !algorithms.is_empty() && !algorithms.contains(&name) {
        return Err(VaultError::PermissionDenied);
    }
    let mut validation = Validation::new(header.alg);
    validation.validate_nbf = true;
    // An audience belongs to a role, and the caller has it.
    validation.validate_aud = false;
    keys.iter()
        .filter_map(|pem| public_key(pem.as_bytes(), header.alg))
        .find_map(|key| decode::<Value>(jwt, &key, &validation).ok())
        .map(|token| token.claims)
        .ok_or(VaultError::PermissionDenied)
}

/// Whether `aud`, a text or a list of them (RFC 7519, section 4.1.3), has
/// `audience`.
pub(super) fn is_for(claims: &Value, audience: &str) -> bool {
    match &claims["aud"] {
        Value::Array(several) => several.iter().any(|one| one == audience),
        one => one == audience,
    }
}

/// Refuses a list for the setting `name` that has something else than public
/// keys in it.
pub(super) fn check_keys(name: &str, keys: &[String]) -> VaultResult<()> {
    let kinds = [Algorithm::RS256, Algorithm::ES256, Algorithm::EdDSA];
    let is_key = |pem: &String| {
        kinds
            .iter()
            .any(|kind| public_key(pem.as_bytes(), *kind).is_some())
    };
    match keys.iter().position(|pem| !is_key(pem)) {
        None => Ok(()),
        Some(i) => Err(VaultError::InvalidRequest(format!(
            "number {} of {name} is not a public key as PEM",
            i + 1
        ))),
    }
}

/// `None` if the key is not one for `algorithm`, and for HMAC, which has no
/// public key.
fn public_key(pem: &[u8], algorithm: Algorithm) -> Option<DecodingKey> {
    let is_one_of = |family: AlgorithmFamily| family.algorithms().contains(&algorithm);
    if is_one_of(AlgorithmFamily::Rsa) {
        DecodingKey::from_rsa_pem(pem).ok()
    } else if is_one_of(AlgorithmFamily::Ec) {
        DecodingKey::from_ec_pem(pem).ok()
    } else if is_one_of(AlgorithmFamily::Ed) {
        DecodingKey::from_ed_pem(pem).ok()
    } else {
        None
    }
}
