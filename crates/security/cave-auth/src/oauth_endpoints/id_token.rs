// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a realm tells its clients: an ID token (OpenID Connect Core 1.0,
//! section 2), the key it is signed with, and where its endpoints are.
//!
//! The signature is Ed25519 (RFC 8037). `docs/adr/ADR-PORTAL-AUTH-001.md` asks
//! for one with ML-DSA beside it; no library that clients of OpenID Connect use
//! reads that yet.

use crate::signing_key::SigningKey;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::Signer;
use ring::hmac;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub struct IdTokens {
    key: ed25519_dalek::SigningKey,
    name: String,
}

impl IdTokens {
    /// With a key that is made from the signing key of the server.
    pub fn new(key: &SigningKey) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_str().as_bytes());
        let seed = hmac::sign(&key, b"cave-runtime \0id token\0");
        let seed = seed.as_ref().try_into().expect("32 bytes");
        let key = ed25519_dalek::SigningKey::from_bytes(&seed);
        // RFC 7638, section 3.
        let public = URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes());
        let members = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{public}"}}"#);
        Self {
            key,
            name: URL_SAFE_NO_PAD.encode(Sha256::digest(members)),
        }
    }

    /// The JWK set.
    pub fn keys(&self) -> Value {
        let public = URL_SAFE_NO_PAD.encode(self.key.verifying_key().as_bytes());
        json!({ "keys": [{
            "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig",
            "kid": self.name, "x": public,
        }] })
    }

    pub fn sign(&self, claims: &Value) -> String {
        let header = json!({ "typ": "JWT", "alg": "EdDSA", "kid": self.name });
        let part = |part: &Value| URL_SAFE_NO_PAD.encode(part.to_string());
        let signed = format!("{}.{}", part(&header), part(claims));
        let signature = self.key.sign(signed.as_bytes());
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
    }
}

/// The document of OpenID Connect Discovery 1.0, section 3, for the realm
/// `realm` of a server at `origin`, which is the issuer.
pub fn about(origin: &str, realm: &str) -> Value {
    let base = format!("{origin}/realms/{realm}/protocol/openid-connect");
    json!({
        "issuer": origin,
        "authorization_endpoint": format!("{base}/auth"),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/certs"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA"],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
        "scopes_supported": ["openid"],
        "claims_supported": ["sub", "iss", "aud", "exp", "iat", "auth_time", "nonce",
            "preferred_username", "email"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, jwk::Jwk};

    #[test]
    fn a_client_reads_the_token_with_the_key_set() {
        let folder = tempfile::tempdir().unwrap();
        let tokens = IdTokens::new(&crate::signing_key::in_folder(folder.path()).unwrap().0);
        let claims = json!({ "sub": "1", "aud": "portal", "exp": 4_102_444_800_i64 });
        let token = tokens.sign(&claims);
        let key: Jwk = serde_json::from_value(tokens.keys()["keys"][0].clone()).unwrap();
        let key = DecodingKey::from_jwk(&key).unwrap();
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&["portal"]);
        let read = decode::<Value>(&token, &key, &validation).unwrap();
        assert_eq!(read.claims, claims);
        assert_eq!(read.header.kid.unwrap(), tokens.name);
    }
}
