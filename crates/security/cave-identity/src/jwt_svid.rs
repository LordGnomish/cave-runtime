// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from spiffe/spire, Apache-2.0: Copyright The SPIFFE Project & Scytale, Inc
// NOTICE: upstream is spiffe/spire (Apache-2.0). JWT-SVID issue + verify flow
// line-ported from pkg/common/jwtsvid/jwtsvid.go +
// pkg/server/ca/ca.go::SignJWTSVID.
//
//! JWT-SVID (RFC SPIFFE JWT-SVID) — issue, verify, audience matching.

use crate::error::{IdentityError, Result};
use crate::keys;
use crate::models::{Bundle, JwtSvid, JwtSvidClaims, RegistrationEntry};
use crate::server_ca::ServerCa;
use crate::spiffe_id::parse_spiffe_id;
use base64::Engine;
use chrono::{Duration, Utc};

const B64URL: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// Header for a SPIRE JWT-SVID — `alg = ES256` + `typ = "JWT"`.
#[derive(serde::Serialize, serde::Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
    kid: String,
    /// What has to be understood besides. Nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crit: Option<serde_json::Value>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct JwtClaims {
    sub: String,
    aud: Audience,
    exp: Time,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nbf: Option<Time>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    iat: Option<Time>,
}

/// One text or a list of them (RFC 7519, section 4.1.3).
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Several(Vec<String>),
}

impl Audience {
    fn into_list(self) -> Vec<String> {
        match self {
            Self::One(one) => vec![one],
            Self::Several(list) => list,
        }
    }
}

/// Seconds since 1970, also with a fraction (RFC 7519, section 2).
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum Time {
    Whole(i64),
    Fraction(f64),
}

impl Time {
    /// The whole seconds up to it.
    fn seconds(self) -> i64 {
        match self {
            Self::Whole(seconds) => seconds,
            Self::Fraction(seconds) => seconds.floor() as i64,
        }
    }
}

/// Issue a JWT-SVID, signed with ES256 and the current JWT key of `ca`. It is
/// good for no longer than the key.
pub fn issue(ca: &ServerCa, entry: &RegistrationEntry, audience: Vec<String>) -> Result<JwtSvid> {
    if audience.is_empty() {
        return Err(IdentityError::JwtInvalid("audience required".into()));
    }
    parse_spiffe_id(entry.spiffe_id.as_str())?;
    let key = ca.current_jwt_key()?;
    let now = Utc::now();
    let ttl_s = if entry.jwt_svid_ttl_seconds == 0 {
        300
    } else {
        entry.jwt_svid_ttl_seconds
    };
    let exp = (now + Duration::seconds(ttl_s as i64)).min(key.key.not_after);
    if exp.timestamp() <= now.timestamp() {
        return Err(IdentityError::SvidIssuanceFailed(
            "the key for tokens has ended".into(),
        ));
    }
    let header = JwtHeader {
        alg: "ES256".into(),
        typ: Some("JWT".into()),
        kid: key.key.key_id.clone(),
        crit: None,
    };
    let claims = JwtClaims {
        sub: entry.spiffe_id.as_str().to_string(),
        aud: Audience::Several(audience.clone()),
        exp: Time::Whole(exp.timestamp()),
        nbf: None,
        iat: Some(Time::Whole(now.timestamp())),
    };
    let header_b64 = B64URL.encode(serde_json::to_string(&header)?);
    let claims_b64 = B64URL.encode(serde_json::to_string(&claims)?);
    let signing_input = format!("{}.{}", header_b64, claims_b64);
    let private_key = key.key.private_key_der.ok_or_else(|| {
        IdentityError::SvidIssuanceFailed(format!("no private key for kid {}", key.key.key_id))
    })?;
    let sig = keys::sign(&private_key, signing_input.as_bytes())?;
    let token = format!("{}.{}", signing_input, B64URL.encode(&sig));
    Ok(JwtSvid {
        spiffe_id: entry.spiffe_id.clone(),
        token,
        audience,
        expires_at: exp,
        issued_at: now,
        hint: entry.hint.clone(),
    })
}

/// Verify a token against the bundle, as the SPIFFE document about JWT-SVIDs
/// says. Returns the decoded claims.
///
/// `typ` is `JWT` or `JOSE` if it is there, and there is no `crit`. The key is
/// one of the bundle that is neither tainted nor has ended. `sub` is a SPIFFE ID
/// of the trust domain of the bundle, `aud` has `audience` in it, `exp` is
/// there and later than now, and `nbf` is not later than now if it is there.
pub fn verify(token: &str, audience: &str, bundle: &Bundle) -> Result<JwtSvidClaims> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(IdentityError::JwtInvalid("not a 3-part JWT".into()));
    }
    let header_json = B64URL
        .decode(parts[0])
        .map_err(|e| IdentityError::JwtInvalid(format!("header b64: {}", e)))?;
    let claims_json = B64URL
        .decode(parts[1])
        .map_err(|e| IdentityError::JwtInvalid(format!("claims b64: {}", e)))?;
    let sig = B64URL
        .decode(parts[2])
        .map_err(|e| IdentityError::JwtInvalid(format!("sig b64: {}", e)))?;
    let header: JwtHeader = serde_json::from_slice(&header_json)
        .map_err(|e| IdentityError::JwtInvalid(format!("header parse: {}", e)))?;
    // The authorities have P-256 keys and no others.
    if header.alg != "ES256" {
        return Err(IdentityError::JwtInvalid(format!(
            "unsupported alg: {}",
            header.alg
        )));
    }
    if header.typ.is_some_and(|typ| typ != "JWT" && typ != "JOSE") {
        return Err(IdentityError::JwtInvalid("another typ than JWT".into()));
    }
    if header.crit.is_some() {
        return Err(IdentityError::JwtInvalid("crit is not understood".into()));
    }
    let claims: JwtClaims = serde_json::from_slice(&claims_json)
        .map_err(|e| IdentityError::JwtInvalid(format!("claims parse: {}", e)))?;
    let now = Utc::now().timestamp();
    let exp = claims.exp.seconds();
    if exp <= now {
        return Err(IdentityError::JwtInvalid("expired".into()));
    }
    if claims.nbf.is_some_and(|nbf| nbf.seconds() > now) {
        return Err(IdentityError::JwtInvalid("not yet valid".into()));
    }
    let aud = claims.aud.into_list();
    if !aud.iter().any(|a| a == audience) {
        return Err(IdentityError::JwtInvalid(format!(
            "audience mismatch: token={:?} want={}",
            aud, audience
        )));
    }
    let authority = bundle
        .jwt_authorities
        .iter()
        .find(|a| a.key_id == header.kid)
        .ok_or_else(|| IdentityError::JwtInvalid(format!("unknown kid: {}", header.kid)))?;
    if authority.tainted {
        return Err(IdentityError::JwtInvalid(format!(
            "kid {} tainted",
            authority.key_id
        )));
    }
    if authority.expires_at.is_some_and(|end| end <= Utc::now()) {
        return Err(IdentityError::JwtInvalid(format!(
            "kid {} has ended",
            authority.key_id
        )));
    }
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    if !keys::verify(&authority.public_key_der, signing_input.as_bytes(), &sig) {
        return Err(IdentityError::SvidVerificationFailed(
            "jwt signature".into(),
        ));
    }
    if parse_spiffe_id(&claims.sub)?.trust_domain != bundle.trust_domain {
        return Err(IdentityError::JwtInvalid(
            "sub is of another trust domain".into(),
        ));
    }
    Ok(JwtSvidClaims {
        sub: claims.sub,
        aud,
        exp,
        iat: claims.iat.map(Time::seconds),
    })
}

/// Returns the SPIFFE-ID `sub` claim without verifying — useful for diagnostics.
pub fn unsafe_decode_sub(token: &str) -> Result<String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(IdentityError::JwtInvalid("not a 3-part JWT".into()));
    }
    let claims_json = B64URL
        .decode(parts[1])
        .map_err(|e| IdentityError::JwtInvalid(format!("claims b64: {}", e)))?;
    let claims: JwtClaims = serde_json::from_slice(&claims_json)
        .map_err(|e| IdentityError::JwtInvalid(format!("claims parse: {}", e)))?;
    Ok(claims.sub)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{RegistrationEntry, SpiffeId, TrustDomain};
    use crate::server_ca::RotationParams;

    fn fresh_ca() -> ServerCa {
        let ca = ServerCa::new(TrustDomain::new("example.org"), RotationParams::default());
        ca.bootstrap(Utc::now()).unwrap();
        ca
    }

    fn entry() -> RegistrationEntry {
        RegistrationEntry {
            id: "e1".into(),
            spiffe_id: SpiffeId::new("spiffe://example.org/svc"),
            parent_id: SpiffeId::new("spiffe://example.org/spire/agent/k8s_psat/n"),
            jwt_svid_ttl_seconds: 60,
            ..Default::default()
        }
    }

    #[test]
    fn issue_then_verify_round_trip() {
        let ca = fresh_ca();
        let svid = issue(&ca, &entry(), vec!["api.example".to_string()]).unwrap();
        let bundle = ca.trust_bundle();
        let claims = verify(&svid.token, "api.example", &bundle).unwrap();
        assert_eq!(claims.sub, "spiffe://example.org/svc");
        assert!(claims.aud.contains(&"api.example".to_string()));
    }

    #[test]
    fn verify_rejects_wrong_audience() {
        let ca = fresh_ca();
        let svid = issue(&ca, &entry(), vec!["api.example".to_string()]).unwrap();
        assert!(verify(&svid.token, "other.example", &ca.trust_bundle()).is_err());
    }

    #[test]
    fn verify_rejects_tampered_signature() {
        let ca = fresh_ca();
        let svid = issue(&ca, &entry(), vec!["api.example".to_string()]).unwrap();
        let parts: Vec<&str> = svid.token.split('.').collect();
        let tampered = format!("{}.{}.{}", parts[0], parts[1], "AAAA");
        assert!(verify(&tampered, "api.example", &ca.trust_bundle()).is_err());
    }

    #[test]
    fn issue_rejects_empty_audience() {
        let ca = fresh_ca();
        assert!(matches!(
            issue(&ca, &entry(), vec![]),
            Err(IdentityError::JwtInvalid(_))
        ));
    }

    #[test]
    fn unsafe_decode_sub_extracts() {
        let ca = fresh_ca();
        let svid = issue(&ca, &entry(), vec!["api.example".to_string()]).unwrap();
        let sub = unsafe_decode_sub(&svid.token).unwrap();
        assert_eq!(sub, "spiffe://example.org/svc");
    }

    #[test]
    fn verify_rejects_tainted_kid() {
        let ca = fresh_ca();
        let svid = issue(&ca, &entry(), vec!["api.example".to_string()]).unwrap();
        let mut bundle = ca.trust_bundle();
        bundle.jwt_authorities[0].tainted = true;
        assert!(verify(&svid.token, "api.example", &bundle).is_err());
    }

    #[test]
    fn verify_rejects_short_token() {
        let bundle = Bundle {
            trust_domain: TrustDomain::new("example.org"),
            x509_authorities: vec![],
            jwt_authorities: vec![],
            refresh_hint_seconds: 60,
            sequence_number: 1,
        };
        assert!(verify("not.a", "x", &bundle).is_err());
    }
}
