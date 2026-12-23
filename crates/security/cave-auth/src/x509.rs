// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! X.509 certificates: reading them, and following a chain to a trust
//! anchor (RFC 5280 section 6).
//!
//! A certificate with something this module does not evaluate is refused:
//! name constraints, a critical extension other than the basic constraints
//! and the two key usages, a signature algorithm outside
//! [`verify_signature`]. Revocation (CRL, OCSP) is not checked.

use chrono::{DateTime, Utc};
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA384_ASN1, ECDSA_P384_SHA256_ASN1, ECDSA_P384_SHA384_ASN1,
    ED25519, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA512,
    UnparsedPublicKey, VerificationAlgorithm,
};
use x509_parser::der_parser::asn1_rs::{BitString, Oid};
use x509_parser::oid_registry as oid;
use x509_parser::prelude::*;

/// The longest chain that is followed, without its anchor.
const MAX_CHAIN: usize = 8;

/// Reads one certificate, which has to be all of `der`.
pub(crate) fn parse(der: &[u8]) -> Result<X509Certificate<'_>, String> {
    let (rest, certificate) =
        X509Certificate::from_der(der).map_err(|e| format!("certificate: {e}"))?;
    if !rest.is_empty() {
        return Err("certificate: octets after its end".into());
    }
    Ok(certificate)
}

/// Checks that `at` is in the validity period of `certificate`.
pub(crate) fn check_time(
    certificate: &X509Certificate<'_>,
    at: DateTime<Utc>,
) -> Result<(), String> {
    let at = ASN1Time::from_timestamp(at.timestamp()).map_err(|e| format!("time: {e}"))?;
    if certificate.validity().is_valid_at(at) {
        Ok(())
    } else {
        Err("certificate: outside of its validity period".into())
    }
}

/// Follows `chain`, the certificate of the signer first, to one of
/// `anchors`, all in DER. The signer may be an anchor itself.
pub(crate) fn check_chain(
    chain: &[Vec<u8>],
    anchors: &[Vec<u8>],
    at: DateTime<Utc>,
) -> Result<(), String> {
    if chain.len() > MAX_CHAIN {
        return Err(format!("chain: more than {MAX_CHAIN} certificates"));
    }
    let anchors = anchors
        .iter()
        .map(|der| Ok((der, parse(der)?)))
        .collect::<Result<Vec<_>, String>>()?;
    for (index, der) in chain.iter().enumerate() {
        let certificate = parse(der)?;
        check_time(&certificate, at)?;
        check_extensions(&certificate)?;
        if anchors.iter().any(|(anchor, _)| *anchor == der) {
            return Ok(());
        }
        let issued_by = |issuer: &X509Certificate<'_>| {
            check_time(issuer, at)?;
            check_issuer(&certificate, issuer, index)
        };
        if anchors.iter().any(|(_, anchor)| issued_by(anchor).is_ok()) {
            return Ok(());
        }
        let next = chain
            .get(index + 1)
            .ok_or("chain: does not end at a trust anchor")?;
        issued_by(&parse(next)?)?;
    }
    Err("chain: empty".into())
}

/// Checks that `issuer` has issued `certificate` and may do so.
/// `intermediates` is the number of authorities below `issuer`.
fn check_issuer(
    certificate: &X509Certificate<'_>,
    issuer: &X509Certificate<'_>,
    intermediates: usize,
) -> Result<(), String> {
    if certificate.issuer().as_raw() != issuer.subject().as_raw() {
        return Err("chain: the issuer has another name".into());
    }
    check_extensions(issuer)?;
    let constraints = issuer
        .basic_constraints()
        .map_err(|e| format!("basic constraints: {e}"))?
        .ok_or("chain: the issuer is no authority")?
        .value;
    if !constraints.ca {
        return Err("chain: the issuer is no authority".into());
    }
    if constraints
        .path_len_constraint
        .is_some_and(|most| intermediates > most as usize)
    {
        return Err("chain: longer than an issuer allows".into());
    }
    let usage = issuer.key_usage().map_err(|e| format!("key usage: {e}"))?;
    if usage.is_some_and(|usage| !usage.value.key_cert_sign()) {
        return Err("chain: the key of the issuer is not for certificates".into());
    }
    // The algorithm stands inside and outside of what is signed (RFC 5280
    // section 4.1.1.2).
    if certificate.signature_algorithm != certificate.tbs_certificate.signature {
        return Err("certificate: two signature algorithms".into());
    }
    verify_signature(
        issuer.public_key(),
        &certificate.signature_algorithm.algorithm,
        certificate.tbs_certificate.as_ref(),
        &certificate.signature_value,
    )
}

fn check_extensions(certificate: &X509Certificate<'_>) -> Result<(), String> {
    let evaluated = [
        oid::OID_X509_EXT_BASIC_CONSTRAINTS,
        oid::OID_X509_EXT_KEY_USAGE,
        oid::OID_X509_EXT_EXTENDED_KEY_USAGE,
    ];
    for extension in certificate.extensions() {
        if extension.oid == oid::OID_X509_EXT_NAME_CONSTRAINTS
            || (extension.critical && !evaluated.contains(&extension.oid))
        {
            return Err(format!("certificate: extension {}", extension.oid));
        }
    }
    Ok(())
}

/// The object identifier of the curve of `key`, for a key on a named curve.
pub(crate) fn curve(key: &SubjectPublicKeyInfo<'_>) -> Option<Oid<'static>> {
    if key.algorithm.algorithm != oid::OID_KEY_TYPE_EC_PUBLIC_KEY {
        return None;
    }
    let parameters = key.algorithm.parameters.as_ref()?;
    parameters.as_oid().ok().map(|curve| curve.to_owned())
}

/// Verifies a signature of a certificate: PKCS#1 v1.5 with 2048 bits or
/// more, ECDSA on P-256 and P-384 with SHA-256 and SHA-384, and Ed25519.
fn verify_signature(
    key: &SubjectPublicKeyInfo<'_>,
    algorithm: &Oid<'_>,
    message: &[u8],
    signature: &BitString<'_>,
) -> Result<(), String> {
    let of_type = |wanted: Oid<'_>| key.algorithm.algorithm == wanted;
    let on = |wanted: Oid<'_>| curve(key).is_some_and(|curve| curve == wanted);
    let rsa = of_type(oid::OID_PKCS1_RSAENCRYPTION);
    let (p256, p384) = (on(oid::OID_EC_P256), on(oid::OID_NIST_EC_P384));
    let routine: &dyn VerificationAlgorithm = if *algorithm == oid::OID_PKCS1_SHA256WITHRSA && rsa {
        &RSA_PKCS1_2048_8192_SHA256
    } else if *algorithm == oid::OID_PKCS1_SHA384WITHRSA && rsa {
        &RSA_PKCS1_2048_8192_SHA384
    } else if *algorithm == oid::OID_PKCS1_SHA512WITHRSA && rsa {
        &RSA_PKCS1_2048_8192_SHA512
    } else if *algorithm == oid::OID_SIG_ECDSA_WITH_SHA256 && p256 {
        &ECDSA_P256_SHA256_ASN1
    } else if *algorithm == oid::OID_SIG_ECDSA_WITH_SHA256 && p384 {
        &ECDSA_P384_SHA256_ASN1
    } else if *algorithm == oid::OID_SIG_ECDSA_WITH_SHA384 && p256 {
        &ECDSA_P256_SHA384_ASN1
    } else if *algorithm == oid::OID_SIG_ECDSA_WITH_SHA384 && p384 {
        &ECDSA_P384_SHA384_ASN1
    } else if *algorithm == oid::OID_SIG_ED25519 && of_type(oid::OID_SIG_ED25519) {
        &ED25519
    } else {
        return Err("certificate: signature algorithm not supported for this key".into());
    };
    if signature.unused_bits != 0 {
        return Err("certificate: the signature is not whole octets".into());
    }
    UnparsedPublicKey::new(routine, &key.subject_public_key.data)
        .verify(message, &signature.data)
        .map_err(|_| "certificate: the signature is not the one of the issuer".into())
}
