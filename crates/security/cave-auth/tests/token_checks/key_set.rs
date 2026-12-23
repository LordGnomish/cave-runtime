// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The keys of a provider: which of them verify a token, and when the set
//! is fetched.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use cave_auth::jwks::{JwksCache, TokenRefusal, verification_keys, verify_token};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, Header, Validation};
use serde_json::{Value, json};

use crate::{AUDIENCE, ISSUER, KeySetServer, claims, header, key};

fn set(keys: Vec<Value>) -> JwkSet {
    serde_json::from_value(json!({ "keys": keys })).expect("a key set")
}

fn validation() -> Validation {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[AUDIENCE]);
    validation.set_issuer(&[ISSUER]);
    validation
}

/// How many keys of `keys` may verify a token with `header`.
fn candidates(keys: Vec<Value>, header: &Header) -> usize {
    verification_keys(&set(keys).keys, header).len()
}

fn verdict(keys: Vec<Value>, header: &Header) -> Result<(), TokenRefusal> {
    let token = key(0).token(header, &claims());
    verify_token::<Value>(&token, &set(keys).keys, &validation()).map(|_| ())
}

#[test]
fn a_token_is_verified_with_the_key_its_kid_names() {
    let keys = vec![
        key(0).jwk(json!({"kid": "a"})),
        key(1).jwk(json!({"kid": "b"})),
    ];
    assert_eq!(verdict(keys.clone(), &header(Some("a"))), Ok(()));
    assert_eq!(
        verdict(keys.clone(), &header(Some("b"))),
        Err(TokenRefusal::NotVerified)
    );
    assert_eq!(
        verdict(keys.clone(), &header(Some("c"))),
        Err(TokenRefusal::NoKey)
    );
    assert_eq!(verdict(keys, &header(None)), Ok(()));
}

#[test]
fn a_key_without_a_kid_stays_a_candidate() {
    assert_eq!(
        verdict(vec![key(0).jwk(json!({}))], &header(Some("a"))),
        Ok(())
    );
}

#[test]
fn a_key_for_something_else_than_signatures_is_not_used() {
    for extra in [
        json!({"use": "enc"}),
        json!({"use": "other"}),
        json!({"key_ops": ["encrypt"]}),
        json!({"key_ops": []}),
        json!({"alg": "RS512"}),
        json!({"alg": "RSA-OAEP"}),
        json!({"alg": "PS256"}),
        json!({"alg": "of-another-time"}),
    ] {
        assert_eq!(
            verdict(vec![key(0).jwk(extra.clone())], &header(None)),
            Err(TokenRefusal::NoKey),
            "{extra}"
        );
    }
    for extra in [
        json!({"use": "sig"}),
        json!({"key_ops": ["verify"]}),
        json!({"alg": "RS256"}),
    ] {
        assert_eq!(
            verdict(vec![key(0).jwk(extra.clone())], &header(None)),
            Ok(()),
            "{extra}"
        );
    }
}

#[test]
fn a_key_belongs_to_the_algorithm_of_the_token() {
    let coordinate = "A".repeat(43);
    let ec = |curve: &str| json!({"kty": "EC", "crv": curve, "x": coordinate, "y": coordinate});
    let ed25519 = ed25519_dalek::SigningKey::from_bytes(&rand::random()).verifying_key();
    let ed25519 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ed25519.as_bytes());
    let okp = json!({"kty": "OKP", "crv": "Ed25519", "x": ed25519});
    let oct = json!({"kty": "oct", "k": coordinate});
    let rsa = key(0).jwk(json!({}));
    let all = || {
        vec![
            ec("P-256"),
            ec("P-384"),
            okp.clone(),
            oct.clone(),
            rsa.clone(),
        ]
    };
    let kinds = |algorithm| {
        verification_keys(&set(all()).keys, &Header::new(algorithm))
            .iter()
            .map(|key| {
                let key = serde_json::to_value(key).expect("JSON");
                key["crv"].as_str().unwrap_or("RSA").to_owned()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(Algorithm::RS256), ["RSA"]);
    assert_eq!(kinds(Algorithm::PS512), ["RSA"]);
    assert_eq!(kinds(Algorithm::ES256), ["P-256"]);
    assert_eq!(kinds(Algorithm::ES384), ["P-384"]);
    assert_eq!(kinds(Algorithm::EdDSA), ["Ed25519"]);
    // A symmetric key is no key of a public set (RFC 7518 section 6.4).
    assert!(kinds(Algorithm::HS256).is_empty());
}

#[test]
fn an_rsa_key_has_2048_bits_or_more() {
    let modulus = |octets: Vec<u8>| {
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(octets);
        json!({"kty": "RSA", "n": n, "e": "AQAB"})
    };
    let of_bits = |bits: usize| {
        let mut octets = vec![0xff; bits.div_ceil(8)];
        octets[0] = 0xff >> (octets.len() * 8 - bits);
        octets
    };
    for (octets, usable) in [
        (of_bits(1024), 0),
        (of_bits(2047), 0),
        (of_bits(2048), 1),
        (of_bits(4096), 1),
        // Zero octets in front do not make a number longer.
        ([vec![0; 128], of_bits(1024)].concat(), 0),
    ] {
        let len = octets.len();
        assert_eq!(
            candidates(vec![modulus(octets)], &header(None)),
            usable,
            "{len}"
        );
    }
    let no_number = json!({"kty": "RSA", "n": "*", "e": "AQAB"});
    assert_eq!(candidates(vec![no_number], &header(None)), 0);
}

#[test]
fn a_critical_header_parameter_is_refused() {
    // RFC 7515 section 4.1.11: none is understood here.
    let mut critical = header(None);
    critical.crit = Some(vec!["b64".into()]);
    assert_eq!(
        verdict(vec![key(0).jwk(json!({}))], &critical),
        Err(TokenRefusal::CriticalHeader)
    );
}

#[test]
fn a_key_in_the_header_of_the_token_is_not_used() {
    let mut own_key = header(Some("a"));
    own_key.jwk = Some(serde_json::from_value(key(0).jwk(json!({}))).expect("a JWK"));
    own_key.jku = Some("https://keys.example.org/jwks".into());
    assert_eq!(
        verdict(vec![key(1).jwk(json!({"kid": "a"}))], &own_key),
        Err(TokenRefusal::NotVerified)
    );
}

#[tokio::test]
async fn entries_that_are_not_public_keys_are_left_out_of_the_set() {
    let mut private = key(1).jwk(json!({"kid": "private"}));
    private["d"] = json!("AQAB");
    let server = KeySetServer::start(vec![
        json!({"kty": "oct", "kid": "symmetric", "k": "A".repeat(43)}),
        private,
        json!({"kty": "EC", "kid": "curve", "crv": "secp256k1", "x": "AA", "y": "AA"}),
        json!({"kty": "AKP", "kid": "type", "pub": "AA"}),
        json!("text"),
        key(0).jwk(json!({"kid": "a"})),
    ])
    .await;
    let keys = JwksCache::new(server.uri)
        .get_keys()
        .await
        .expect("the other entries are read")
        .keys;
    let kids: Vec<_> = keys.iter().map(|key| key.common.key_id.clone()).collect();
    assert_eq!(kids, [Some("a".to_owned())]);
}

#[tokio::test]
async fn an_answer_that_is_not_a_key_set_is_an_error() {
    let server = KeySetServer::start(vec![]).await;
    for (status, body) in [
        (StatusCode::INTERNAL_SERVER_ERROR, json!({"keys": []})),
        (StatusCode::NOT_FOUND, json!({"keys": []})),
        (StatusCode::OK, json!({"error": "maintenance"})),
        (StatusCode::OK, json!({"keys": {}})),
        (StatusCode::OK, json!([])),
        (
            StatusCode::OK,
            json!({"keys": [], "padding": " ".repeat(2 * 1024 * 1024)}),
        ),
    ] {
        server.answer(status, body);
        assert!(JwksCache::new(server.uri.clone()).get_keys().await.is_err());
    }
}

#[tokio::test]
async fn a_failed_fetch_keeps_the_keys_until_they_are_too_old() {
    let server = KeySetServer::start(vec![key(0).jwk(json!({"kid": "a"}))]).await;
    let cache = JwksCache::new(server.uri.clone())
        .with_min_refresh_interval(Duration::ZERO)
        .with_max_age(Duration::from_millis(300));
    cache.get_keys().await.expect("the first fetch");
    server.answer(StatusCode::BAD_GATEWAY, json!({}));
    assert!(cache.refresh().await.is_err());
    assert_eq!(cache.get_keys().await.expect("still young").keys.len(), 1);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(cache.get_keys().await.is_err());
}

#[tokio::test]
async fn a_key_that_leaves_the_set_is_gone_after_the_next_fetch() {
    let server = KeySetServer::start(vec![
        key(0).jwk(json!({"kid": "a"})),
        key(1).jwk(json!({"kid": "b"})),
    ])
    .await;
    let cache = JwksCache::new(server.uri.clone()).with_min_refresh_interval(Duration::ZERO);
    assert_eq!(cache.get_keys().await.expect("keys").keys.len(), 2);
    server.answer(
        StatusCode::OK,
        json!({"keys": [key(1).jwk(json!({"kid": "b"}))]}),
    );
    assert_eq!(cache.refresh().await.expect("keys").keys.len(), 1);
    assert_eq!(cache.get_keys().await.expect("keys").keys.len(), 1);
}

/// A provider that takes `delay` for an answer, and the number of requests.
async fn slow_provider(status: StatusCode, delay: Duration) -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let app = Router::new().route(
        "/jwks",
        get(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async move {
                tokio::time::sleep(delay).await;
                (status, Json(json!({"keys": [key(0).jwk(json!({}))]})))
            }
        }),
    );
    (format!("{}/jwks", crate::serve(app).await), requests)
}

#[tokio::test]
async fn whoever_waits_for_a_fetch_gets_its_outcome() {
    key(0);
    for (status, fetched) in [(StatusCode::OK, true), (StatusCode::BAD_GATEWAY, false)] {
        let (uri, requests) = slow_provider(status, Duration::from_millis(200)).await;
        let cache = Arc::new(JwksCache::new(uri).with_min_refresh_interval(Duration::ZERO));
        let waiting: Vec<_> = (0..6)
            .map(|_| {
                let cache = cache.clone();
                tokio::spawn(async move { cache.get_keys().await.is_ok() })
            })
            .collect();
        for caller in waiting {
            assert_eq!(caller.await.expect("an outcome"), fetched);
        }
        assert_eq!(requests.load(Ordering::SeqCst), 1, "{status}");
    }
}

#[tokio::test]
async fn the_time_between_two_fetches_counts_from_the_end_of_the_first() {
    let (uri, requests) = slow_provider(StatusCode::BAD_GATEWAY, Duration::from_millis(600)).await;
    let cache = JwksCache::new(uri).with_min_refresh_interval(Duration::from_millis(500));
    assert!(cache.refresh().await.is_err());
    assert!(cache.refresh().await.is_err());
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(cache.refresh().await.is_err());
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_set_is_not_fetched_again_right_away() {
    let server = KeySetServer::start(vec![key(0).jwk(json!({"kid": "a"}))]).await;
    let cache = JwksCache::new(server.uri.clone());
    for _ in 0..5 {
        assert_eq!(cache.refresh().await.expect("keys").keys.len(), 1);
    }
    assert_eq!(server.requests(), 1);

    // The same holds for a fetch that failed.
    server.answer(StatusCode::BAD_GATEWAY, json!({}));
    let cache = JwksCache::new(server.uri.clone());
    for _ in 0..5 {
        assert!(cache.get_keys().await.is_err());
    }
    assert_eq!(server.requests(), 2);
}
