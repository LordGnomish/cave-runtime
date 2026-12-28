// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The X.509 certificates of a trust domain: the root, the intermediate and the
//! leaf, all with P-256 keys, as the SPIFFE document about X.509-SVIDs has them,
//! and the way from a leaf up to an authority.

use crate::error::{IdentityError, Result};
use crate::keys;
use crate::models::TrustDomain;
use crate::server_ca::{CaKey, X509Authority2};
use crate::spiffe_id::parse_spiffe_id;
use chrono::{DateTime, Utc};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use std::time::SystemTime;
use x509_parser::oid_registry::{
    OID_PKIX_AUTHORITY_INFO_ACCESS, OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER,
    OID_X509_EXT_BASIC_CONSTRAINTS, OID_X509_EXT_EXTENDED_KEY_USAGE, OID_X509_EXT_KEY_USAGE,
    OID_X509_EXT_SUBJECT_ALT_NAME, OID_X509_EXT_SUBJECT_KEY_IDENTIFIER,
};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

/// RFC 5758: the AlgorithmIdentifier of the only signatures there are here.
const ECDSA_WITH_SHA256: [u8; 12] = [
    0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
];

fn no_certificate(reason: impl std::fmt::Display) -> IdentityError {
    IdentityError::SvidIssuanceFailed(format!("no certificate: {reason}"))
}

fn refused(reason: &str) -> IdentityError {
    IdentityError::SvidVerificationFailed(reason.to_owned())
}

fn pair_of(key: &CaKey) -> Result<KeyPair> {
    let private = key.private_key_der.as_deref();
    let private = private.ok_or_else(|| no_certificate("there is no private key"))?;
    KeyPair::try_from(private).map_err(no_certificate)
}

/// A certificate for `id` that is good from `start` to `end`.
fn params(id: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> Result<CertificateParams> {
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.subject_alt_names = vec![SanType::URI(id.try_into().map_err(no_certificate)?)];
    params.not_before = SystemTime::from(start).into();
    params.not_after = SystemTime::from(end).into();
    params.use_authority_key_identifier_extension = true;
    Ok(params)
}

/// The certificate of an authority. Its name has its key in it, so that no two
/// have the same.
fn of_authority(domain: &TrustDomain, key: &CaKey, below: u8) -> Result<CertificateParams> {
    let id = format!("spiffe://{}", domain.as_str());
    let mut params = params(&id, key.not_before, key.not_after)?;
    let name = &mut params.distinguished_name;
    name.push(DnType::OrganizationName, domain.as_str());
    name.push(DnType::CommonName, key.key_id.as_str());
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(below));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    Ok(params)
}

/// The certificate of the root, signed by itself.
pub(crate) fn root(domain: &TrustDomain, key: &CaKey) -> Result<Vec<u8>> {
    let made = of_authority(domain, key, 1)?.self_signed(&pair_of(key)?);
    Ok(made.map_err(no_certificate)?.der().to_vec())
}

/// The certificate of an authority as the one that signs, and its key.
fn issuer(authority: &X509Authority2) -> Result<(Certificate, KeyPair)> {
    let pair = pair_of(&authority.key)?;
    let der = authority.cert_der.clone().into();
    let params = CertificateParams::from_ca_cert_der(&der).map_err(no_certificate)?;
    let certificate = params.self_signed(&pair).map_err(no_certificate)?;
    Ok((certificate, pair))
}

/// The certificate of an intermediate, signed by the root.
pub(crate) fn intermediate(
    domain: &TrustDomain,
    key: &CaKey,
    root: &X509Authority2,
) -> Result<Vec<u8>> {
    let (issuer, issuer_key) = issuer(root)?;
    let made = of_authority(domain, key, 0)?.signed_by(&pair_of(key)?, &issuer, &issuer_key);
    Ok(made.map_err(no_certificate)?.der().to_vec())
}

/// The certificate of a workload, signed by the intermediate.
pub(crate) fn leaf(
    id: &str,
    private_key: &[u8],
    authority: &X509Authority2,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<u8>> {
    let (issuer, issuer_key) = issuer(authority)?;
    let mut params = params(id, start, end)?;
    let own = KeyPair::try_from(private_key).map_err(no_certificate)?;
    let name = keys::thumbprint(&own.public_key_der());
    let name = name.ok_or_else(|| no_certificate("not a P-256 key"))?;
    params.distinguished_name.push(DnType::CommonName, name);
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyAgreement,
    ];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let made = params.signed_by(&own, &issuer, &issuer_key);
    Ok(made.map_err(no_certificate)?.der().to_vec())
}

/// The public key in a certificate as PKIX DER.
pub(crate) fn public_key(der: &[u8]) -> Option<Vec<u8>> {
    let (_, certificate) = X509Certificate::from_der(der).ok()?;
    Some(certificate.public_key().raw.to_vec())
}

/// A certificate, and its bytes after the part that is signed.
struct Read<'a> {
    parsed: X509Certificate<'a>,
    rest: &'a [u8],
}

fn read(der: &[u8]) -> Result<Read<'_>> {
    let certificate = match X509Certificate::from_der(der) {
        Ok(([], certificate)) => certificate,
        _ => return Err(refused("a certificate cannot be read")),
    };
    // The signed part is a part of `der`.
    let signed = certificate.tbs_certificate.as_ref();
    let start = signed.as_ptr() as usize - der.as_ptr() as usize;
    let rest = &der[start + signed.len()..];
    let known = [
        OID_PKIX_AUTHORITY_INFO_ACCESS,
        OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER,
        OID_X509_EXT_BASIC_CONSTRAINTS,
        OID_X509_EXT_EXTENDED_KEY_USAGE,
        OID_X509_EXT_KEY_USAGE,
        OID_X509_EXT_SUBJECT_ALT_NAME,
        OID_X509_EXT_SUBJECT_KEY_IDENTIFIER,
    ];
    // Each once, and what is critical has to be known.
    if certificate.extensions_map().is_err()
        || certificate
            .extensions()
            .iter()
            .any(|extension| extension.critical && !known.contains(&extension.oid))
    {
        return Err(refused("a certificate has an extension that is not known"));
    }
    Ok(Read {
        parsed: certificate,
        rest,
    })
}

fn is_in_its_time(certificate: &X509Certificate<'_>) -> bool {
    let (now, validity) = (Utc::now().timestamp(), certificate.validity());
    (validity.not_before.timestamp()..=validity.not_after.timestamp()).contains(&now)
}

/// The one URI a certificate is for.
fn id_of<'a>(certificate: &'a X509Certificate<'_>) -> Option<&'a str> {
    let names = certificate.subject_alternative_name().ok()??;
    // A name that cannot be read might be another ID.
    let is_unreadable = |name: &GeneralName<'_>| matches!(name, GeneralName::Invalid(..));
    if names.value.general_names.iter().any(is_unreadable) {
        return None;
    }
    let mut uris = names
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::URI(uri) => Some(*uri),
            _ => None,
        });
    let first = uris.next()?;
    uris.next().is_none().then_some(first)
}

/// Whether the certificate may sign others with `below` authorities between it
/// and the leaf.
fn is_authority(certificate: &X509Certificate<'_>, below: u32) -> bool {
    let constraints = certificate.basic_constraints().ok().flatten();
    let usage = certificate.key_usage().ok().flatten();
    constraints
        .is_some_and(|c| c.value.ca && c.value.path_len_constraint.is_none_or(|most| most >= below))
        && usage.is_some_and(|usage| usage.value.key_cert_sign())
}

fn has_signed(issuer: &X509Certificate<'_>, certificate: &Read<'_>) -> bool {
    let (rest, certificate) = (certificate.rest, &certificate.parsed);
    issuer.subject().as_raw() == certificate.issuer().as_raw()
        // Said twice, and the second time outside of what is signed.
        && certificate.signature_algorithm == certificate.tbs_certificate.signature
        && rest.starts_with(&ECDSA_WITH_SHA256)
        && certificate.signature_value.unused_bits == 0
        && keys::verify_der(
            issuer.public_key().raw,
            certificate.tbs_certificate.as_ref(),
            &certificate.signature_value.data,
        )
}

/// Checks that `leaf` is for `id`, and that its signature leads over
/// `intermediates` to one of `authorities`.
pub(crate) fn verify(
    domain: &TrustDomain,
    id: &str,
    leaf: &[u8],
    intermediates: &[Vec<u8>],
    authorities: &[&[u8]],
) -> Result<()> {
    let leaf = read(leaf)?;
    if id_of(&leaf.parsed) != Some(id) {
        return Err(refused("the certificate is not for this SPIFFE ID alone"));
    }
    if parse_spiffe_id(id)?.trust_domain != *domain {
        return Err(refused("the certificate is of another trust domain"));
    }
    let usage = leaf.parsed.key_usage().ok().flatten();
    let is_leaf = !leaf.parsed.is_ca()
        && usage.is_some_and(|usage| {
            usage.value.digital_signature()
                && !usage.value.key_cert_sign()
                && !usage.value.crl_sign()
        });
    if !is_leaf {
        return Err(refused("the certificate is not one of a workload"));
    }

    // What cannot be read leads nowhere.
    let authorities: Vec<_> = authorities
        .iter()
        .filter_map(|der| read(der).ok())
        .collect();
    let mut between: Vec<_> = intermediates
        .iter()
        .filter_map(|der| read(der).ok())
        .collect();
    let mut current = leaf;
    for below in 0.. {
        if !is_in_its_time(&current.parsed) {
            return Err(refused("a certificate is not good at this time"));
        }
        let signs = |one: &Read<'_>| {
            let one = &one.parsed;
            is_authority(one, below) && is_in_its_time(one) && has_signed(one, &current)
        };
        if authorities.iter().any(signs) {
            return Ok(());
        }
        let Some(next) = between.iter().position(signs) else {
            break;
        };
        current = between.swap_remove(next);
    }
    Err(refused("no authority of the bundle has signed this"))
}
