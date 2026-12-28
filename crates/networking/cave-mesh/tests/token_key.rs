// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The key that HS256 tokens are checked with: `CAVE_MESH_JWT_SECRET`, and
//! without it no token is accepted.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cave_mesh::{AuthEngine, MeshError, MeshState};
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::json;
use std::process::{Command, Output};

const VARIABLE: &str = "CAVE_MESH_JWT_SECRET";

fn signed_with(key: &[u8]) -> String {
    let claims = json!({ "sub": "someone", "exp": 4_102_444_800_u64 });
    let Ok(signer) = EncodingKey::from_secret(key) else {
        // The library does not sign with an empty key. Others do.
        let part = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let text = format!("{}.{}", part(json!(Header::default())), part(claims));
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
        let signature = ring::hmac::sign(&key, text.as_bytes());
        return format!("{text}.{}", URL_SAFE_NO_PAD.encode(signature));
    };
    encode(&Header::default(), &claims, &signer).unwrap()
}

fn refusal(engine: &AuthEngine, token: &str) -> String {
    match engine.validate_jwt(token) {
        Err(MeshError::Jwt(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn an_engine_without_a_key_accepts_no_token_and_says_why() {
    // An empty text is not a key.
    for engine in [AuthEngine::default(), AuthEngine::new("")] {
        for key in ["", "secret", "another-key"] {
            let reason = refusal(&engine, &signed_with(key.as_bytes()));
            assert!(reason.contains(VARIABLE), "{reason}");
        }
    }
}

/// Also run by the two tests below, with a value.
#[test]
fn the_mesh_takes_its_key_from_the_environment() {
    let state = MeshState::new();
    match std::env::var(VARIABLE) {
        Ok(value) => {
            let claims = state.auth.validate_jwt(&signed_with(value.as_bytes()));
            assert_eq!(claims.unwrap()["sub"], "someone");
            refusal(&state.auth, &signed_with(b"another-key"));
        }
        Err(_) => {
            let reason = refusal(&state.auth, &signed_with(b"another-key"));
            assert!(reason.contains(VARIABLE), "{reason}");
        }
    }
}

fn with_value(value: &str) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["the_mesh_takes_its_key", "--nocapture"])
        .env(VARIABLE, value)
        .output()
        .unwrap()
}

#[test]
fn a_value_of_32_bytes_is_taken() {
    let output = with_value(&"v".repeat(32));
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn a_short_value_stops_the_start() {
    let output = with_value("xyzxyz");
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("CAVE_MESH_JWT_SECRET has 6 bytes"), "{text}");
    assert!(!text.contains("xyzxyz"), "{text}");
}

#[test]
fn an_engine_does_not_show_its_key() {
    let shown = format!("{:?}", AuthEngine::new("not-to-be-seen"));
    assert!(!shown.contains("not-to-be-seen"), "{shown}");
}
