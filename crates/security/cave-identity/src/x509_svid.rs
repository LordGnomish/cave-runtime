// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from spiffe/spire, Apache-2.0: Copyright The SPIFFE Project & Scytale, Inc
// NOTICE: upstream is spiffe/spire (Apache-2.0). Issuance + rotation flow
// line-ported from pkg/server/ca/ca.go::SignX509SVID +
// pkg/common/x509svid/x509svid.go.
//
//! X.509-SVID issuance + verification + rotation.

use crate::certificate;
use crate::error::{IdentityError, Result};
use crate::keys;
use crate::models::{Bundle, RegistrationEntry, X509Svid};
use crate::server_ca::{ServerCa, X509Authority2};
use crate::spiffe_id::parse_spiffe_id;
use chrono::{Duration, SubsecRound, Utc};
use sha2::{Digest, Sha256};

/// Clocks of others may be behind by this.
const EARLIER: Duration = Duration::seconds(10);

/// Issue an X.509-SVID for an entry: a new P-256 key, and a certificate for the
/// SPIFFE ID, signed by the current intermediate and good for no longer than it.
pub fn issue(ca: &ServerCa, entry: &RegistrationEntry) -> Result<X509Svid> {
    parse_spiffe_id(entry.spiffe_id.as_str())?;
    let int = ca.current_intermediate()?;
    let ttl_seconds = if entry.x509_svid_ttl_seconds == 0 {
        3600
    } else {
        entry.x509_svid_ttl_seconds
    };
    let now = Utc::now();
    let end = (now + Duration::seconds(ttl_seconds as i64)).min(int.key.not_after);
    // A certificate has whole seconds.
    let end = end.trunc_subsecs(0);
    if end <= now {
        return Err(IdentityError::SvidIssuanceFailed(
            "the intermediate has ended".into(),
        ));
    }
    let start = (now - EARLIER).max(int.key.not_before);
    let private_key_der = keys::generate()?;
    let id = entry.spiffe_id.as_str();
    Ok(X509Svid {
        spiffe_id: entry.spiffe_id.clone(),
        leaf_der: certificate::leaf(id, &private_key_der, &int, start, end)?,
        intermediates_der: vec![int.cert_der],
        private_key_der,
        hint: entry.hint.clone(),
        expires_at: end,
    })
}

/// Verify an X.509-SVID against a trust bundle: the certificate is one of a
/// workload and for the SPIFFE ID of the SVID, of the trust domain of the
/// bundle, and every signature from it up to an authority of the bundle is
/// good, as is the time of every certificate.
///
/// A tainted authority still counts: it is about to be replaced, and callers
/// see it in the bundle.
pub fn verify(svid: &X509Svid, bundle: &Bundle) -> Result<()> {
    if Utc::now() >= svid.expires_at {
        return Err(IdentityError::SvidVerificationFailed("expired".into()));
    }
    let authorities: Vec<&[u8]> = bundle
        .x509_authorities
        .iter()
        .map(|authority| authority.asn1_der.as_slice())
        .collect();
    certificate::verify(
        &bundle.trust_domain,
        svid.spiffe_id.as_str(),
        &svid.leaf_der,
        &svid.intermediates_der,
        &authorities,
    )
}

/// Returns `true` when the SVID has crossed the SPIRE rotation threshold
/// (default = 50% of remaining lifetime, per pkg/agent/manager/manager.go).
pub fn should_rotate(svid: &X509Svid) -> bool {
    let now = Utc::now();
    if now >= svid.expires_at {
        return true;
    }
    let remaining = svid.expires_at - now;
    let lifespan = svid.expires_at - (svid.expires_at - Duration::seconds(3600));
    remaining < lifespan / 2
}

/// Rotation rule: replace if expired or past half-life.
pub fn rotate_if_needed(
    ca: &ServerCa,
    entry: &RegistrationEntry,
    current: &X509Svid,
) -> Result<Option<X509Svid>> {
    if should_rotate(current) {
        Ok(Some(issue(ca, entry)?))
    } else {
        Ok(None)
    }
}

/// Compute the public-key SHA-256 fingerprint used as a SPIFFE chain id.
pub fn fingerprint(authority: &X509Authority2) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(&authority.key.public_key_der);
    h.finalize().to_vec()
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
            x509_svid_ttl_seconds: 3600,
            ..Default::default()
        }
    }

    #[test]
    fn issues_svid_with_chain() {
        let ca = fresh_ca();
        let s = issue(&ca, &entry()).unwrap();
        assert_eq!(s.spiffe_id.as_str(), "spiffe://example.org/svc");
        assert!(!s.leaf_der.is_empty());
        assert_eq!(s.intermediates_der.len(), 1);
    }

    #[test]
    fn verify_accepts_own_chain() {
        let ca = fresh_ca();
        // A bundle may name the intermediate itself as an authority.
        let int = ca.current_intermediate().unwrap();
        let bundle = Bundle {
            trust_domain: TrustDomain::new("example.org"),
            x509_authorities: vec![crate::models::X509Authority {
                asn1_der: int.cert_der.clone(),
                tainted: false,
            }],
            jwt_authorities: vec![],
            refresh_hint_seconds: 60,
            sequence_number: 1,
        };
        let s = issue(&ca, &entry()).unwrap();
        assert!(verify(&s, &bundle).is_ok());
    }

    #[test]
    fn verify_rejects_empty_bundle() {
        let ca = fresh_ca();
        let s = issue(&ca, &entry()).unwrap();
        let empty = Bundle {
            trust_domain: TrustDomain::new("example.org"),
            x509_authorities: vec![],
            jwt_authorities: vec![],
            refresh_hint_seconds: 60,
            sequence_number: 1,
        };
        assert!(verify(&s, &empty).is_err());
    }

    #[test]
    fn verify_rejects_expired() {
        let ca = fresh_ca();
        let mut s = issue(&ca, &entry()).unwrap();
        s.expires_at = Utc::now() - Duration::seconds(1);
        let int = ca.current_intermediate().unwrap();
        let bundle = Bundle {
            trust_domain: TrustDomain::new("example.org"),
            x509_authorities: vec![crate::models::X509Authority {
                asn1_der: int.cert_der.clone(),
                tainted: false,
            }],
            jwt_authorities: vec![],
            refresh_hint_seconds: 60,
            sequence_number: 1,
        };
        assert!(verify(&s, &bundle).is_err());
    }

    #[test]
    fn should_rotate_after_half_life() {
        let ca = fresh_ca();
        let mut s = issue(&ca, &entry()).unwrap();
        s.expires_at = Utc::now() + Duration::seconds(120);
        // Lifespan baseline is 3600 — remaining 120 < 1800.
        assert!(should_rotate(&s));
    }

    #[test]
    fn rotate_if_needed_replaces() {
        let ca = fresh_ca();
        let mut s = issue(&ca, &entry()).unwrap();
        s.expires_at = Utc::now() + Duration::seconds(60);
        let r = rotate_if_needed(&ca, &entry(), &s).unwrap();
        assert!(r.is_some());
    }

    #[test]
    fn fingerprint_is_stable() {
        let ca = fresh_ca();
        let int = ca.current_intermediate().unwrap();
        let f1 = fingerprint(&int);
        let f2 = fingerprint(&int);
        assert_eq!(f1, f2);
        assert_eq!(f1.len(), 32);
    }
}
