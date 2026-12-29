// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from webauthn4j/webauthn4j, Apache-2.0: Copyright 2002-2019 the original author or authors
// Source: webauthn4j@v0.24.0 + keycloak@v22.0.0 services/.../webauthn + W3C WebAuthn L2
//
// "packed" attestation statement — W3C §8.2.
//
// CBOR shape (self-attestation):
//   { alg: COSE-alg, sig: bytes }
// CBOR shape (basic / x5c):
//   { alg: COSE-alg, sig: bytes, x5c: [DER-cert, ...] }
//
// Verification (port of webauthn4j `PackedAttestationStatementVerifier`):
//
//  - Compute verificationData = authData || clientDataHash
//  - If x5c present (basic attestation):
//      verify sig over verificationData with x5c[0]'s public key, check
//      the certificate as §8.2.1 asks for, and follow the chain to a trust
//      anchor of the relying party
//  - If x5c absent (self-attestation):
//      sig MUST be valid under the *credentialPublicKey* from authData.
//      The attestation alg MUST equal the credential alg.

use ciborium::value::Value;

use crate::webauthn::CoseAlg;
use crate::webauthn::WebAuthnError;
use crate::webauthn::cbor;
use crate::webauthn::cose;
use crate::x509;
use x509_parser::der_parser::oid::Oid;
use x509_parser::oid_registry;
use x509_parser::prelude::{AttributeTypeAndValue, X509Certificate, X509Version};
use x509_parser::public_key::PublicKey;

#[derive(Debug, Clone)]
pub struct PackedAttStmt {
    pub alg: CoseAlg,
    pub sig: Vec<u8>,
    /// DER-encoded X.509 cert chain — empty for self-attestation.
    pub x5c: Vec<Vec<u8>>,
}

pub fn parse(stmt: &Value) -> Result<PackedAttStmt, WebAuthnError> {
    let alg_v = cbor::map_get_str(stmt, "alg")
        .ok_or_else(|| WebAuthnError::Attestation("packed: missing alg".into()))?;
    let alg = cbor::as_i64(alg_v)?;
    let alg = CoseAlg::from_i64(alg).ok_or(WebAuthnError::UnsupportedAlgorithm(alg))?;
    let sig_v = cbor::map_get_str(stmt, "sig")
        .ok_or_else(|| WebAuthnError::Attestation("packed: missing sig".into()))?;
    let sig = cbor::as_bytes(sig_v)?.to_vec();
    let x5c = match cbor::map_get_str(stmt, "x5c") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|it| cbor::as_bytes(it).map(|b| b.to_vec()))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(WebAuthnError::Attestation("packed: x5c not array".into())),
        None => Vec::new(),
    };
    // Without certificates the member is not there: an empty list is
    // neither of the two forms.
    if x5c.is_empty() && cbor::map_get_str(stmt, "x5c").is_some() {
        return Err(WebAuthnError::Attestation("packed: x5c is empty".into()));
    }
    Ok(PackedAttStmt { alg, sig, x5c })
}

/// Verify a packed *self-attestation* statement.
///
/// `auth_data_raw` is the authenticatorData wire bytes, `client_data_hash` is
/// `SHA-256(clientDataJSON)`. The credential public key must already be
/// parsed and passed in — extracted from authData's attestedCredentialData.
pub fn verify_self(
    stmt: &PackedAttStmt,
    auth_data_raw: &[u8],
    client_data_hash: &[u8],
    credential_key: &cose::CoseKey,
) -> Result<(), WebAuthnError> {
    if !stmt.x5c.is_empty() {
        return Err(WebAuthnError::Attestation(
            "verify_self called with non-empty x5c".into(),
        ));
    }
    if stmt.alg != credential_key.algorithm() {
        return Err(WebAuthnError::Attestation(format!(
            "packed: alg {:?} != credential alg {:?}",
            stmt.alg,
            credential_key.algorithm()
        )));
    }
    let mut data = Vec::with_capacity(auth_data_raw.len() + client_data_hash.len());
    data.extend_from_slice(auth_data_raw);
    data.extend_from_slice(client_data_hash);
    cose::verify(credential_key, &data, &stmt.sig)
}

/// The extension with the AAGUID of the authenticator model,
/// `id-fido-gen-ce-aaguid` (§8.2.1).
const OID_AAGUID: &[u64] = &[1, 3, 6, 1, 4, 1, 45724, 1, 1, 4];

/// Verify a packed attestation statement with certificates (§8.2):
///
/// * the signature is one of the key of the first certificate, with `alg`;
/// * that certificate has the version, the subject and the basic constraints
///   of §8.2.1, and the AAGUID extension, if it has one, is not critical and
///   has the AAGUID of the authenticator data;
/// * the chain ends at one of `anchors` (certificates in DER). Without an
///   anchor nothing is trusted, and the statement is refused.
///
/// An anchor is trusted for every AAGUID: the metadata of the FIDO Alliance,
/// which has the anchors by AAGUID, is not read. Revocation is not checked.
pub fn verify_with_certificates(
    stmt: &PackedAttStmt,
    auth_data_raw: &[u8],
    client_data_hash: &[u8],
    aaguid: &[u8; 16],
    anchors: &[Vec<u8>],
    at: chrono::DateTime<chrono::Utc>,
) -> Result<(), WebAuthnError> {
    let refused = |reason: String| WebAuthnError::Attestation(format!("packed: {reason}"));
    let first = stmt
        .x5c
        .first()
        .ok_or_else(|| refused("no certificate".into()))?;
    let certificate = x509::parse(first).map_err(refused)?;
    let key = certificate_key(&certificate, stmt.alg).map_err(refused)?;
    let data = [auth_data_raw, client_data_hash].concat();
    cose::verify(&key, &data, &stmt.sig)?;
    check_certificate(&certificate, aaguid).map_err(refused)?;
    x509::check_chain(&stmt.x5c, anchors, at).map_err(refused)
}

/// The public key of `certificate` for signatures with `alg`.
fn certificate_key(
    certificate: &X509Certificate<'_>,
    alg: CoseAlg,
) -> Result<cose::CoseKey, String> {
    let info = certificate.public_key();
    let octets: &[u8] = &info.subject_public_key.data;
    let other = || "the key of the certificate is not one for alg".to_string();
    match alg {
        CoseAlg::Es256 if x509::curve(info) == Some(oid_registry::OID_EC_P256) => {
            // The uncompressed form: 4, then x and y.
            let (Some((4, point)), 65) = (octets.split_first(), octets.len()) else {
                return Err(other());
            };
            let (x, y) = point.split_at(32);
            let (Ok(x), Ok(y)) = (x.try_into(), y.try_into()) else {
                return Err(other());
            };
            Ok(cose::CoseKey::Es256 { x, y })
        }
        CoseAlg::EdDsa if info.algorithm.algorithm == oid_registry::OID_SIG_ED25519 => {
            let x = octets.try_into().map_err(|_| other())?;
            Ok(cose::CoseKey::EdDsa { x })
        }
        CoseAlg::Rs256 if info.algorithm.algorithm == oid_registry::OID_PKCS1_RSAENCRYPTION => {
            match info.parsed() {
                Ok(PublicKey::RSA(key)) => Ok(cose::CoseKey::Rs256 {
                    n: key.modulus.to_vec(),
                    e: key.exponent.to_vec(),
                }),
                _ => Err(other()),
            }
        }
        _ => Err(other()),
    }
}

/// The requirements of §8.2.1.
fn check_certificate(certificate: &X509Certificate<'_>, aaguid: &[u8; 16]) -> Result<(), String> {
    if certificate.version() != X509Version::V3 {
        return Err("the certificate does not have version 3".into());
    }
    let subject = certificate.subject();
    let field = |name: &str, mut values: Vec<&AttributeTypeAndValue<'_>>| {
        let value = match (values.pop(), values.is_empty()) {
            (Some(value), true) => value.as_str().unwrap_or_default().to_owned(),
            _ => return Err(format!("the subject does not have one {name}")),
        };
        if value.is_empty() {
            return Err(format!("the subject has no text as {name}"));
        }
        Ok(value)
    };
    let country = field("C", subject.iter_country().collect())?;
    if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("C of the subject is not a country code".into());
    }
    field("O", subject.iter_organization().collect())?;
    field("CN", subject.iter_common_name().collect())?;
    if field("OU", subject.iter_organizational_unit().collect())? != "Authenticator Attestation" {
        return Err("OU of the subject is not \"Authenticator Attestation\"".into());
    }

    let constraints = certificate
        .basic_constraints()
        .map_err(|e| format!("basic constraints: {e}"))?;
    if constraints.is_some_and(|constraints| constraints.value.ca) {
        return Err("the certificate is the one of an authority".into());
    }

    let oid = Oid::from(OID_AAGUID).map_err(|_| "the identifier of the extension")?;
    let extension = certificate
        .get_extension_unique(&oid)
        .map_err(|e| format!("AAGUID extension: {e}"))?;
    if let Some(extension) = extension {
        if extension.critical {
            return Err("the AAGUID extension is critical".into());
        }
        // An OCTET STRING of 16 octets in the one of the extension.
        if extension.value.strip_prefix(&[0x04, 0x10]) != Some(&aaguid[..]) {
            return Err("the certificate is for another AAGUID".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webauthn::cbor;
    use p256::ecdsa::{SigningKey, signature::Signer as _};
    use p256::elliptic_curve::Generate as _;

    fn cbor_stmt(alg: i64, sig: &[u8], x5c: Option<Vec<Vec<u8>>>) -> Value {
        let mut entries = vec![
            (Value::Text("alg".into()), Value::Integer(alg.into())),
            (Value::Text("sig".into()), Value::Bytes(sig.to_vec())),
        ];
        if let Some(chain) = x5c {
            entries.push((
                Value::Text("x5c".into()),
                Value::Array(chain.into_iter().map(Value::Bytes).collect()),
            ));
        }
        Value::Map(entries)
    }

    #[test]
    fn parse_self_attestation() {
        let v = cbor_stmt(-7, &[1, 2, 3], None);
        let stmt = parse(&v).unwrap();
        assert_eq!(stmt.alg, CoseAlg::Es256);
        assert_eq!(stmt.sig, vec![1, 2, 3]);
        assert!(stmt.x5c.is_empty());
    }

    #[test]
    fn parse_basic_attestation_with_x5c() {
        let v = cbor_stmt(-7, &[1], Some(vec![vec![0xaa], vec![0xbb]]));
        let stmt = parse(&v).unwrap();
        assert_eq!(stmt.x5c.len(), 2);
    }

    #[test]
    fn parse_missing_alg_errors() {
        let v = Value::Map(vec![(Value::Text("sig".into()), Value::Bytes(vec![1]))]);
        assert!(parse(&v).is_err());
    }

    #[test]
    fn parse_unsupported_alg_errors() {
        let v = cbor_stmt(-99, &[1], None);
        assert!(parse(&v).is_err());
    }

    #[test]
    fn verify_self_succeeds_for_correctly_signed_input() {
        // Build a real ES256 keypair, simulate signing over authData||hash.
        let sk = SigningKey::generate();
        let vk = sk.verifying_key();
        let pt = vk.to_sec1_point(false);
        let x: [u8; 32] = (*pt.x().unwrap()).into();
        let y: [u8; 32] = (*pt.y().unwrap()).into();
        let key = cose::CoseKey::Es256 { x, y };

        let auth_data = vec![0u8; 50];
        let client_data_hash = [0xcd; 32];
        let mut signed_over = auth_data.clone();
        signed_over.extend_from_slice(&client_data_hash);

        let sig: p256::ecdsa::Signature = sk.sign(&signed_over);
        let der = sig.to_der();
        let stmt = PackedAttStmt {
            alg: CoseAlg::Es256,
            sig: der.as_bytes().to_vec(),
            x5c: vec![],
        };
        verify_self(&stmt, &auth_data, &client_data_hash, &key).unwrap();
    }

    #[test]
    fn verify_self_rejects_mismatched_alg() {
        let sk = SigningKey::generate();
        let vk = sk.verifying_key();
        let pt = vk.to_sec1_point(false);
        let x: [u8; 32] = (*pt.x().unwrap()).into();
        let y: [u8; 32] = (*pt.y().unwrap()).into();
        let key = cose::CoseKey::Es256 { x, y };
        let stmt = PackedAttStmt {
            alg: CoseAlg::EdDsa,
            sig: vec![],
            x5c: vec![],
        };
        assert!(verify_self(&stmt, &[], &[], &key).is_err());
    }

    #[test]
    fn verify_self_with_x5c_is_caller_error() {
        let key = cose::CoseKey::Es256 {
            x: [0; 32],
            y: [0; 32],
        };
        let stmt = PackedAttStmt {
            alg: CoseAlg::Es256,
            sig: vec![],
            x5c: vec![vec![1]],
        };
        assert!(verify_self(&stmt, &[], &[], &key).is_err());
    }

    #[test]
    fn cbor_helpers_roundtrip() {
        let v = cbor_stmt(-7, &[9, 9, 9], None);
        let bytes = cbor::encode(&v).unwrap();
        let parsed_value = cbor::decode(&bytes).unwrap();
        assert_eq!(parsed_value, v);
    }
}
