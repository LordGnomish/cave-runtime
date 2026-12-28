// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The key set (JWKS) of an identity provider: fetching, caching, and the
//! choice of the key a token is verified with.
//!
//! ## What the cache keeps
//!
//! Every entry of the document is read by itself (RFC 7517 section 5): one
//! of a type or curve this crate does not know is left out, and the others
//! stay. A public set has public keys only, so an entry with a private or
//! symmetric key is left out as well.
//!
//! ## When the document is fetched
//!
//! With the first token, every five minutes by
//! [`JwksCache::start_background_refresh`], and when no key verifies a
//! token, as a provider may have changed its keys. One fetch runs at a time,
//! and whoever waits for it gets its outcome; the next one starts ten seconds
//! after its end or later, like in Keycloak (`minTimeBetweenJwksRequests`). A
//! fetch that fails leaves the keys as they are; without a successful one
//! for 24 hours (Keycloak: `maxCacheTime`) they are not used any more.
//!
//! ## Which key verifies a token
//!
//! See [`verification_keys`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::{
    AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyOperations, PublicKeyUse,
};
use jsonwebtoken::{Algorithm, DecodingKey, Header, TokenData, Validation, decode, decode_header};
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

/// The shortest RSA modulus for RS256 and PS256 (RFC 7518 sections 3.3 and
/// 3.5), in bits.
pub(crate) const RSA_MIN_MODULUS_BITS: usize = 2048;

const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest document that is read, in octets.
const MAX_DOCUMENT: usize = 1024 * 1024;

/// JWK members that only a private or a symmetric key has (RFC 7518
/// sections 6.2.2, 6.3.2 and 6.4, RFC 8037 section 2).
const SECRET_MEMBERS: [&str; 8] = ["d", "p", "q", "dp", "dq", "qi", "oth", "k"];

/// JWKS cache with automatic refresh.
pub struct JwksCache {
    jwks_uri: String,
    client: Client,
    min_refresh_interval: Duration,
    max_age: Duration,
    keys: RwLock<Option<Fetched>>,
    /// The last fetch. Held while one runs, so that there is one at a time.
    last_fetch: Mutex<Option<LastFetch>>,
}

struct Fetched {
    keys: JwkSet,
    at: Instant,
}

struct LastFetch {
    ended: Instant,
    error: Option<String>,
}

impl JwksCache {
    pub fn new(jwks_uri: String) -> Self {
        Self {
            jwks_uri,
            client: http_client(),
            min_refresh_interval: MIN_REFRESH_INTERVAL,
            max_age: MAX_AGE,
            keys: RwLock::new(None),
            last_fetch: Mutex::new(None),
        }
    }

    /// Sets the time from the end of a fetch to the next one; ten seconds
    /// without this.
    pub fn with_min_refresh_interval(mut self, interval: Duration) -> Self {
        self.min_refresh_interval = interval;
        self
    }

    /// Sets how long keys are used after they were fetched; 24 hours
    /// without this.
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    /// The keys of the provider, from the cache if it has them.
    pub async fn get_keys(&self) -> Result<JwkSet, String> {
        match self.cached().await {
            Some(keys) => Ok(keys),
            None => self.refresh().await,
        }
    }

    async fn cached(&self) -> Option<JwkSet> {
        let cache = self.keys.read().await;
        cache
            .as_ref()
            .filter(|fetched| fetched.at.elapsed() <= self.max_age)
            .map(|fetched| fetched.keys.clone())
    }

    /// Fetches the key set and returns it. While another fetch runs, and
    /// shortly after it, this returns the outcome of that one.
    pub async fn refresh(&self) -> Result<JwkSet, String> {
        let asked = Instant::now();
        let mut last = self.last_fetch.lock().await;
        if let Some(last) = last.as_ref() {
            if last.ended >= asked || last.ended.elapsed() < self.min_refresh_interval {
                if let Some(error) = &last.error {
                    return Err(error.clone());
                }
                if let Some(keys) = self.cached().await {
                    return Ok(keys);
                }
            }
        }

        info!(uri = %self.jwks_uri, "Fetching JWKS");
        let outcome = self.fetch().await;
        let ended = Instant::now();
        if let Ok(keys) = &outcome {
            info!(keys = keys.keys.len(), "JWKS refreshed");
            *self.keys.write().await = Some(Fetched {
                keys: keys.clone(),
                at: ended,
            });
        }
        *last = Some(LastFetch {
            ended,
            error: outcome.as_ref().err().cloned(),
        });
        outcome
    }

    async fn fetch(&self) -> Result<JwkSet, String> {
        let mut response = self
            .client
            .get(&self.jwks_uri)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| format!("JWKS fetch failed: {e}"))?;
        let mut document = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("JWKS fetch failed: {e}"))?
        {
            if document.len() + chunk.len() > MAX_DOCUMENT {
                return Err(format!("JWKS longer than {MAX_DOCUMENT} octets"));
            }
            document.extend_from_slice(&chunk);
        }
        read_key_set(&document)
    }

    /// Start background refresh task (every 5 minutes).
    pub fn start_background_refresh(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(300));
            loop {
                interval.tick().await;
                if let Err(e) = self.refresh().await {
                    warn!(error = %e, "Background JWKS refresh failed");
                }
            }
        });
    }
}

/// A client that gives up after ten seconds and does not leave HTTPS for a
/// redirect.
fn http_client() -> Client {
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        let secure = |url: &reqwest::Url| url.scheme() == "https";
        let leaves_https = attempt.previous().iter().any(secure) && !secure(attempt.url());
        if leaves_https {
            attempt.error("a redirect from https to http")
        } else if attempt.previous().len() > 5 {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    });
    Client::builder()
        .timeout(FETCH_TIMEOUT)
        .redirect(redirects)
        .build()
        .expect("the TLS backend starts, as for `Client::new`")
}

/// Reads a JWK Set (RFC 7517 section 5), entry by entry.
fn read_key_set(document: &[u8]) -> Result<JwkSet, String> {
    let document: Value =
        serde_json::from_slice(document).map_err(|e| format!("JWKS parse failed: {e}"))?;
    let entries = document
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("JWKS parse failed: no array `keys`")?;
    let mut keys = Vec::with_capacity(entries.len());
    for entry in entries {
        let kid = entry.get("kid").and_then(Value::as_str).unwrap_or("-");
        if SECRET_MEMBERS.iter().any(|name| entry.get(name).is_some()) {
            warn!(kid, "JWKS entry with a private or symmetric key left out");
            continue;
        }
        match serde_json::from_value::<Jwk>(entry.clone()) {
            // Of a type or with a curve that nothing here verifies with.
            Ok(key) if matches!(key.algorithm, AlgorithmParameters::Other(_)) => {
                debug!(kid, "JWKS entry left out");
            }
            Ok(key) => keys.push(key),
            Err(error) => debug!(kid, %error, "JWKS entry left out"),
        }
    }
    Ok(JwkSet { keys })
}

/// The keys of `keys` that may verify a token with `header`:
///
/// * the type and curve are the ones of `alg` (RFC 7518 section 3.1, RFC
///   8037 section 3.1), an RSA modulus has 2048 bits or more, and an Ed25519
///   key is not of small order; there is no key for the HMAC algorithms,
///   whose keys are not public;
/// * `alg` of the key, if it is there, is the one of the token;
/// * `use`, if it is there, is `sig`, and `key_ops`, if it is there, has
///   `verify` (RFC 7517 sections 4.2 and 4.3);
/// * `kid` of the key is the one of the token, unless one of them has none
///   (RFC 7515 section 4.1.4).
///
/// Keys in the header of the token (`jwk`, `jku`, `x5c`, `x5u`) are not
/// looked at.
pub fn verification_keys<'k>(keys: &'k [Jwk], header: &Header) -> Vec<&'k Jwk> {
    keys.iter().filter(|key| may_verify(key, header)).collect()
}

fn may_verify(key: &Jwk, header: &Header) -> bool {
    let common = &key.common;
    let named = match (&header.kid, &common.key_id) {
        (Some(wanted), Some(kid)) => wanted == kid,
        _ => true,
    };
    let for_algorithm = common
        .key_algorithm
        .is_none_or(|algorithm| algorithm.to_string() == format!("{:?}", header.alg));
    let for_signatures = common
        .public_key_use
        .as_ref()
        .is_none_or(|usage| *usage == PublicKeyUse::Signature)
        && common
            .key_operations
            .as_ref()
            .is_none_or(|operations| operations.contains(&KeyOperations::Verify));
    named && for_algorithm && for_signatures && fits(&key.algorithm, header.alg)
}

/// Whether `key` is of the type and size `algorithm` asks for.
fn fits(key: &AlgorithmParameters, algorithm: Algorithm) -> bool {
    use Algorithm as A;
    match (algorithm, key) {
        (
            A::RS256 | A::RS384 | A::RS512 | A::PS256 | A::PS384 | A::PS512,
            AlgorithmParameters::RSA(key),
        ) => URL_SAFE_NO_PAD
            .decode(&key.n)
            .is_ok_and(|n| bits(&n) >= RSA_MIN_MODULUS_BITS),
        (A::ES256, AlgorithmParameters::EllipticCurve(key)) => key.curve == EllipticCurve::P256,
        (A::ES384, AlgorithmParameters::EllipticCurve(key)) => key.curve == EllipticCurve::P384,
        (A::EdDSA, AlgorithmParameters::OctetKeyPair(key)) => {
            key.curve == EllipticCurve::Ed25519 && is_ed25519_key(&key.x)
        }
        _ => false,
    }
}

/// Whether `x` is an Ed25519 public key that is not of small order. A key of
/// small order has signatures that are valid for any message.
fn is_ed25519_key(x: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(x)
        .ok()
        .and_then(|x| <[u8; 32]>::try_from(x).ok())
        .and_then(|x| ed25519_dalek::VerifyingKey::from_bytes(&x).ok())
        .is_some_and(|key| !key.is_weak())
}

/// The length of a big-endian number in bits.
pub(crate) fn bits(big_endian: &[u8]) -> usize {
    match big_endian.iter().position(|octet| *octet != 0) {
        Some(first) => (big_endian.len() - first) * 8 - big_endian[first].leading_zeros() as usize,
        None => 0,
    }
}

/// Why a token is refused. The text is for the log.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TokenRefusal {
    #[error("the header cannot be read: {0}")]
    Header(String),
    /// `crit` of RFC 7515 section 4.1.11: no extension is understood here.
    #[error("the header has critical parameters, and none is supported")]
    CriticalHeader,
    #[error("the algorithm is not one of the configured ones")]
    Algorithm,
    #[error("the key set has no key for the header of the token")]
    NoKey,
    #[error("no key of the set verifies the signature")]
    NotVerified,
    #[error("the claims are refused: {0}")]
    Claims(String),
}

/// Verifies `token` with the [`verification_keys`] among `keys` and checks
/// its claims with `validation`.
///
/// [`TokenRefusal::NoKey`] and [`TokenRefusal::NotVerified`] may mean that
/// the provider has changed its keys.
pub fn verify_token<T: DeserializeOwned>(
    token: &str,
    keys: &[Jwk],
    validation: &Validation,
) -> Result<TokenData<T>, TokenRefusal> {
    use jsonwebtoken::errors::ErrorKind;

    let header = decode_header(token).map_err(|e| TokenRefusal::Header(e.to_string()))?;
    if header.crit.is_some() {
        return Err(TokenRefusal::CriticalHeader);
    }
    if !validation.algorithms.contains(&header.alg) {
        return Err(TokenRefusal::Algorithm);
    }
    let candidates = verification_keys(keys, &header);
    if candidates.is_empty() {
        return Err(TokenRefusal::NoKey);
    }
    for key in candidates {
        let Ok(key) = DecodingKey::from_jwk(key) else {
            continue;
        };
        match decode::<T>(token, &key, validation) {
            Ok(data) => return Ok(data),
            // The signature comes first in `decode`: every other error is
            // about the claims of a token this key has signed.
            Err(error) => match error.kind() {
                ErrorKind::InvalidSignature
                | ErrorKind::InvalidKeyFormat
                | ErrorKind::InvalidEcdsaKey
                | ErrorKind::InvalidEddsaKey
                | ErrorKind::InvalidRsaKey(_)
                | ErrorKind::InvalidAlgorithm
                | ErrorKind::Provider(_) => {}
                _ => return Err(TokenRefusal::Claims(error.to_string())),
            },
        }
    }
    Err(TokenRefusal::NotVerified)
}

/// [`verify_token`] with the keys of `cache`, which are fetched again if
/// none of them verifies the token. The outer error is for a key set that
/// is not available.
pub(crate) async fn verify_with_cache<T: DeserializeOwned>(
    token: &str,
    cache: &JwksCache,
    validation: &Validation,
) -> Result<Result<TokenData<T>, TokenRefusal>, String> {
    let keys = cache.get_keys().await?;
    let first = verify_token(token, &keys.keys, validation);
    if !matches!(first, Err(TokenRefusal::NoKey | TokenRefusal::NotVerified)) {
        return Ok(first);
    }
    match cache.refresh().await {
        Ok(fresh) if fresh != keys => Ok(verify_token(token, &fresh.keys, validation)),
        _ => Ok(first),
    }
}
