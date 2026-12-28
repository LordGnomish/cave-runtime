// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which key a token is verified with, and which claims it has to carry.
//!
//! * `key_set`: the key set of an identity provider: RFC 7517 (JWK),
//!   RFC 7515 sections 4.1.4 and 4.1.11, RFC 8725.
//! * `bearer_claims`: `aud`, `nbf`, `typ` and `cnf` of an access token.
//! * `outside`: a provider elsewhere, from its document to the account.
//! * `session`: the HS256 session token.
//! * `id_token`: OpenID Connect Core 1.0, section 3.1.3.7, and the code
//!   flow around it.
//!
//! Keys are generated when a test asks for them.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};

mod bearer_claims;
mod id_token;
mod key_set;
mod outside;
mod session;

pub const ISSUER: &str = "https://idp.example.com";
pub const AUDIENCE: &str = "cave";

pub struct TestKey {
    pub signing: EncodingKey,
    n: String,
    e: String,
}

impl TestKey {
    fn generate() -> Self {
        let key = rsa::PrivateKey::new(&mut getrandom::SysRng, 2048).expect("an RSA key");
        let der = key.to_pkcs1_der().expect("PKCS#1");
        Self {
            signing: EncodingKey::from_rsa_der(der.as_bytes()),
            n: URL_SAFE_NO_PAD.encode(key.n_bytes()),
            e: URL_SAFE_NO_PAD.encode(key.e_bytes()),
        }
    }

    /// The public key as a JWK, with the members of `extra`.
    pub fn jwk(&self, extra: Value) -> Value {
        let mut jwk = json!({"kty": "RSA", "n": self.n, "e": self.e});
        for (name, value) in extra.as_object().expect("an object") {
            jwk[name] = value.clone();
        }
        jwk
    }

    pub fn token(&self, header: &Header, claims: &Value) -> String {
        encode(header, claims, &self.signing).expect("a token")
    }
}

/// One of two keys that differ.
pub fn key(index: usize) -> &'static TestKey {
    static KEYS: [OnceLock<TestKey>; 2] = [OnceLock::new(), OnceLock::new()];
    KEYS[index].get_or_init(TestKey::generate)
}

pub fn header(kid: Option<&str>) -> Header {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = kid.map(str::to_owned);
    header
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The claims of an access token that is accepted.
pub fn claims() -> Value {
    json!({
        "iss": ISSUER,
        "aud": AUDIENCE,
        "sub": "user-1",
        "cave_uid": "550e8400-e29b-41d4-a716-446655440000",
        "exp": now() + 300,
    })
}

/// `claims` with the members of `other` in place of its own; a member that
/// is `null` in `other` is removed.
pub fn with(mut claims: Value, other: Value) -> Value {
    let members = claims.as_object_mut().expect("an object");
    for (name, value) in other.as_object().expect("an object") {
        if value.is_null() {
            members.remove(name);
        } else {
            members.insert(name.clone(), value.clone());
        }
    }
    claims
}

/// A server for a key set that can be changed and counts its requests.
#[derive(Clone)]
pub struct KeySetServer {
    pub uri: String,
    answer: Arc<Mutex<(StatusCode, Value)>>,
    requests: Arc<AtomicUsize>,
}

impl KeySetServer {
    pub async fn start(keys: Vec<Value>) -> Self {
        let answer = Arc::new(Mutex::new((StatusCode::OK, json!({ "keys": keys }))));
        let requests = Arc::new(AtomicUsize::new(0));
        let (served, counted) = (answer.clone(), requests.clone());
        let app = Router::new().route(
            "/jwks",
            get(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                let (status, body) = served.lock().expect("the answer").clone();
                async move { (status, Json(body)).into_response() }
            }),
        );
        Self {
            uri: format!("{}/jwks", serve(app).await),
            answer,
            requests,
        }
    }

    pub fn answer(&self, status: StatusCode, body: Value) {
        *self.answer.lock().expect("the answer") = (status, body);
    }

    pub fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

/// Serves `app` on a loopback port and returns the base address.
pub async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let address = listener.local_addr().expect("the bound address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("the server runs");
    });
    format!("http://{address}")
}
