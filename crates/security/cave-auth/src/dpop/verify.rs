// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@v22.0.0 services/.../protocol/oidc/grants/+ RFC 9449 §4.3, §6
//
//! Full DPoP proof verification per RFC 9449 §4.3.
//!
//! After `proof::DpopProof::parse()` succeeds the receiver MUST:
//!   1. Verify the proof's signature using the `jwk` embedded in the header.
//!   2. Check `htm` matches the HTTP method.
//!   3. Check `htu` matches the request URL, after the normalization of
//!      RFC 3986 and without query and fragment.
//!   4. Check `iat` is within the configured clock-skew window.
//!   5. If the request carries a DPoP-bound access token, check
//!      `cnf.jkt == jkt_thumbprint(jwk)` and `ath == SHA-256(access_token)`.
//!   6. Check `jti` is unique for as long as `iat` is accepted. This comes
//!      last, so that a proof that is refused does not use up a `jti`.
//!
//! [`verify_proof`] does all of them.

use base64::Engine;
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::binding::{Jwk, jkt_thumbprint};
use super::proof::DpopProof;
use super::replay_guard::{ReplayGuard, ReplayResult};
use crate::checks::ct_eq;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DpopVerifyError {
    #[error("DPoP htm {actual:?} does not match request method {expected:?}")]
    HtmMismatch { expected: String, actual: String },
    #[error("DPoP htu {actual:?} does not match request URL {expected:?}")]
    HtuMismatch { expected: String, actual: String },
    #[error("DPoP proof iat {iat} is outside acceptance window (now={now}, skew={skew}s)")]
    IatOutOfWindow { iat: i64, now: i64, skew: i64 },
    #[error("DPoP proof jti {0:?} replayed within window")]
    ReplayedJti(String),
    #[error("DPoP proof jwk thumbprint does not match access-token cnf.jkt")]
    JktMismatch,
    #[error("DPoP proof ath does not match SHA-256 of bound access token")]
    AthMismatch,
    #[error("DPoP proof signature verification failed")]
    BadSignature,
    #[error("DPoP proof carries an `ath` but no access token was supplied")]
    UnexpectedAth,
    #[error("Access-token has cnf.jkt but the proof carries no `ath` claim")]
    MissingAth,
    #[error("an access token was supplied without the cnf.jkt it is bound to")]
    MissingJkt,
}

#[derive(Clone, Debug)]
pub struct VerifyConfig<'a> {
    /// HTTP method of the protected resource request, e.g. "POST".
    pub http_method: &'a str,
    /// Full URL of the protected resource request — fragment + query stripped before compare.
    pub http_uri: &'a str,
    /// Current epoch seconds.
    pub now_seconds: i64,
    /// Maximum allowed `|now - iat|` in seconds. RFC 9449 default is 60.
    pub clock_skew_seconds: i64,
    /// If `Some`, the proof MUST bind to this access-token's `cnf.jkt`, which
    /// is `expected_jkt`, and carry an `ath` claim equal to
    /// `b64u(SHA-256(access_token))`.
    pub bound_access_token: Option<&'a str>,
    /// If `Some`, MUST equal `jkt_thumbprint(proof.header.jwk)`.
    pub expected_jkt: Option<&'a str>,
}

/// Verifies a DPoP proof against the request context: its signature, the
/// request it was made for, its time, the access token, and that it is used
/// once.
pub fn verify_proof(
    proof: &DpopProof,
    cfg: &VerifyConfig<'_>,
    replay: &ReplayGuard,
) -> Result<(), DpopVerifyError> {
    // Step 1: the signature
    verify_signature(proof)?;
    // Step 2: htm
    if !proof.payload.htm.eq_ignore_ascii_case(cfg.http_method) {
        return Err(DpopVerifyError::HtmMismatch {
            expected: cfg.http_method.to_string(),
            actual: proof.payload.htm.clone(),
        });
    }
    // Step 3: htu
    let expected = normalise_htu(cfg.http_uri);
    let actual = normalise_htu(&proof.payload.htu);
    if expected.is_none() || expected != actual {
        return Err(DpopVerifyError::HtuMismatch {
            expected: cfg.http_uri.to_string(),
            actual: proof.payload.htu.clone(),
        });
    }
    // Step 4: iat
    let distance = i128::from(cfg.now_seconds) - i128::from(proof.payload.iat);
    if distance.abs() > i128::from(cfg.clock_skew_seconds) {
        return Err(DpopVerifyError::IatOutOfWindow {
            iat: proof.payload.iat,
            now: cfg.now_seconds,
            skew: cfg.clock_skew_seconds,
        });
    }
    // Step 5: cnf.jkt + ath
    if let Some(jkt) = cfg.expected_jkt {
        if !ct_eq(jkt.as_bytes(), jkt_thumbprint(&proof.header.jwk).as_bytes()) {
            return Err(DpopVerifyError::JktMismatch);
        }
    }
    match (cfg.bound_access_token, &proof.payload.ath) {
        (Some(token), Some(ath_in_proof)) => {
            if !ct_eq(expected_ath(token).as_bytes(), ath_in_proof.as_bytes()) {
                return Err(DpopVerifyError::AthMismatch);
            }
            if cfg.expected_jkt.is_none() {
                return Err(DpopVerifyError::MissingJkt);
            }
        }
        (Some(_), None) => return Err(DpopVerifyError::MissingAth),
        (None, Some(_)) => return Err(DpopVerifyError::UnexpectedAth),
        (None, None) => {}
    }
    // Step 6: jti uniqueness, for as long as step 4 accepts the proof
    let until = proof.payload.iat.saturating_add(cfg.clock_skew_seconds);
    if replay.record_until(&proof.payload.jti, cfg.now_seconds, until) == ReplayResult::Replayed {
        return Err(DpopVerifyError::ReplayedJti(proof.payload.jti.clone()));
    }
    Ok(())
}

/// Verifies the signature of the proof with the key in its header: ES256
/// with a point of P-256, RS256 with a modulus of 2048 bits or more.
fn verify_signature(proof: &DpopProof) -> Result<(), DpopVerifyError> {
    let message = proof.signing_input.as_bytes();
    let valid = match (proof.header.alg.as_str(), &proof.header.jwk) {
        ("ES256", Jwk::Ec { crv, x, y }) if crv == "P-256" => es256(x, y)
            .zip(p256::ecdsa::Signature::from_slice(&proof.signature).ok())
            .is_some_and(|(key, signature)| {
                use p256::ecdsa::signature::Verifier as _;
                key.verify(message, &signature).is_ok()
            }),
        ("RS256", Jwk::Rsa { n, e }) => decode(n).zip(decode(e)).is_some_and(|(n, e)| {
            use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
            // `ring` refuses zero octets in front: they would give one key
            // several thumbprints.
            RsaPublicKeyComponents { n, e }
                .verify(&RSA_PKCS1_2048_8192_SHA256, message, &proof.signature)
                .is_ok()
        }),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(DpopVerifyError::BadSignature)
    }
}

fn es256(x: &str, y: &str) -> Option<p256::ecdsa::VerifyingKey> {
    let coordinate = |text| <[u8; 32]>::try_from(decode(text)?).ok();
    let (x, y) = (coordinate(x)?, coordinate(y)?);
    let point = p256::Sec1Point::from_affine_coordinates(&x.into(), &y.into(), false);
    p256::ecdsa::VerifyingKey::from_sec1_point(&point).ok()
}

fn decode(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .ok()
}

/// `uri` without query and fragment, with the scheme and the host in lower
/// case and without a default port (RFC 9449 section 4.3).
fn normalise_htu(uri: &str) -> Option<String> {
    let mut uri = reqwest::Url::parse(uri).ok()?;
    uri.set_fragment(None);
    uri.set_query(None);
    Some(uri.into())
}

/// Computes the value the proof's `ath` claim must carry for the given token.
pub fn expected_ath(access_token: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(access_token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::super::proof::b64url_encode;
    use super::*;

    /// A proof with these claims, signed with a new key.
    fn build_proof(htm: &str, htu: &str, iat: i64, jti: &str, ath: Option<&str>) -> DpopProof {
        use p256::ecdsa::signature::Signer as _;
        use p256::elliptic_curve::Generate as _;
        let key = p256::ecdsa::SigningKey::generate();
        let point = key.verifying_key().to_sec1_point(false);
        let h = serde_json::json!({
            "alg": "ES256", "typ": "dpop+jwt",
            "jwk": {
                "kty": "EC", "crv": "P-256",
                "x": b64url_encode(point.x().unwrap()), "y": b64url_encode(point.y().unwrap()),
            },
        });
        let mut p = serde_json::json!({"jti": jti, "htm": htm, "htu": htu, "iat": iat});
        if let Some(ath) = ath {
            p["ath"] = ath.into();
        }
        let input = format!(
            "{}.{}",
            b64url_encode(h.to_string().as_bytes()),
            b64url_encode(p.to_string().as_bytes())
        );
        let signature: p256::ecdsa::Signature = key.sign(input.as_bytes());
        DpopProof::parse(&format!("{input}.{}", b64url_encode(&signature.to_bytes()))).unwrap()
    }

    fn cfg<'a>(
        method: &'a str,
        uri: &'a str,
        now: i64,
        token: Option<&'a str>,
    ) -> VerifyConfig<'a> {
        VerifyConfig {
            http_method: method,
            http_uri: uri,
            now_seconds: now,
            clock_skew_seconds: 60,
            bound_access_token: token,
            expected_jkt: None,
        }
    }

    #[test]
    fn happy_path_no_binding() {
        let proof = build_proof("POST", "https://r/x", 1000, "jti-1", None);
        let guard = ReplayGuard::with_default_window();
        assert!(verify_proof(&proof, &cfg("POST", "https://r/x", 1000, None), &guard).is_ok());
    }

    #[test]
    fn htm_mismatch_rejected() {
        let proof = build_proof("POST", "https://r/x", 1000, "jti", None);
        let guard = ReplayGuard::with_default_window();
        let err = verify_proof(&proof, &cfg("GET", "https://r/x", 1000, None), &guard).unwrap_err();
        assert!(matches!(err, DpopVerifyError::HtmMismatch { .. }));
    }

    #[test]
    fn htm_case_insensitive() {
        let proof = build_proof("POST", "https://r/x", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        assert!(verify_proof(&proof, &cfg("post", "https://r/x", 1000, None), &guard).is_ok());
    }

    #[test]
    fn htu_fragment_stripped() {
        let proof = build_proof("POST", "https://r/x#frag", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        assert!(verify_proof(&proof, &cfg("POST", "https://r/x", 1000, None), &guard).is_ok());
    }

    #[test]
    fn htu_query_stripped() {
        let proof = build_proof("POST", "https://r/x?foo=bar", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        assert!(verify_proof(&proof, &cfg("POST", "https://r/x", 1000, None), &guard).is_ok());
    }

    #[test]
    fn htu_mismatch_rejected() {
        let proof = build_proof("POST", "https://other/y", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        let err =
            verify_proof(&proof, &cfg("POST", "https://r/x", 1000, None), &guard).unwrap_err();
        assert!(matches!(err, DpopVerifyError::HtuMismatch { .. }));
    }

    #[test]
    fn iat_outside_window_rejected() {
        let proof = build_proof("POST", "https://r/x", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        let err =
            verify_proof(&proof, &cfg("POST", "https://r/x", 9000, None), &guard).unwrap_err();
        assert!(matches!(err, DpopVerifyError::IatOutOfWindow { .. }));
    }

    #[test]
    fn replay_detected() {
        let proof = build_proof("POST", "https://r/x", 1000, "same-jti", None);
        let guard = ReplayGuard::with_default_window();
        verify_proof(&proof, &cfg("POST", "https://r/x", 1000, None), &guard).unwrap();
        let err =
            verify_proof(&proof, &cfg("POST", "https://r/x", 1010, None), &guard).unwrap_err();
        assert!(matches!(err, DpopVerifyError::ReplayedJti(_)));
    }

    #[test]
    fn ath_matches_token_hash() {
        let token = "the.access.token";
        let ath = expected_ath(token);
        let proof = build_proof("POST", "https://r/x", 1000, "j", Some(&ath));
        let guard = ReplayGuard::with_default_window();
        let jkt = jkt_thumbprint(&proof.header.jwk);
        let mut c = cfg("POST", "https://r/x", 1000, Some(token));
        c.expected_jkt = Some(&jkt);
        verify_proof(&proof, &c, &guard).unwrap();
    }

    #[test]
    fn ath_mismatch_rejected() {
        let proof = build_proof("POST", "https://r/x", 1000, "j", Some("wrong"));
        let guard = ReplayGuard::with_default_window();
        let err = verify_proof(
            &proof,
            &cfg("POST", "https://r/x", 1000, Some("tok")),
            &guard,
        )
        .unwrap_err();
        assert!(matches!(err, DpopVerifyError::AthMismatch));
    }

    #[test]
    fn missing_ath_when_token_bound() {
        let proof = build_proof("POST", "https://r/x", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        let err = verify_proof(
            &proof,
            &cfg("POST", "https://r/x", 1000, Some("tok")),
            &guard,
        )
        .unwrap_err();
        assert!(matches!(err, DpopVerifyError::MissingAth));
    }

    #[test]
    fn unexpected_ath_when_no_token_bound() {
        let proof = build_proof("POST", "https://r/x", 1000, "j", Some("anything"));
        let guard = ReplayGuard::with_default_window();
        let err =
            verify_proof(&proof, &cfg("POST", "https://r/x", 1000, None), &guard).unwrap_err();
        assert!(matches!(err, DpopVerifyError::UnexpectedAth));
    }

    #[test]
    fn jkt_mismatch_rejected() {
        let proof = build_proof("POST", "https://r/x", 1000, "j", None);
        let guard = ReplayGuard::with_default_window();
        let mut c = cfg("POST", "https://r/x", 1000, None);
        c.expected_jkt = Some("not-the-right-thumbprint");
        let err = verify_proof(&proof, &c, &guard).unwrap_err();
        assert!(matches!(err, DpopVerifyError::JktMismatch));
    }
}
