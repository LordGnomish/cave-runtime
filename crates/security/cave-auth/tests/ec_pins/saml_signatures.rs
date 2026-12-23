// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `saml::signature::sign` and `verify` with ECDSA keys on P-256, P-384 and
//! P-521: the keys, messages and signatures of RFC 6979 Appendix A.2, and
//! what `verify` answers when one of them is another one.
//!
//! A signature value is r and s one after the other, each with the octets
//! of the order of the curve (RFC 6931 section 2.3.6), in base64.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_auth::saml::SamlError;
use cave_auth::saml::signature::{
    Algorithm, SignedDocument, SigningMaterial, VerifyingMaterial, sign, verify,
};
use cave_auth::saml::signing_ecdsa::{
    EcdsaCurve, EcdsaSigningKey, EcdsaVerifyingKey, HashAlg, generate_keypair,
};

use crate::encode::{
    PRIVATE, PUBLIC, changed, minus, pem, plus_one, private_der, public_der, signature,
};
use crate::vectors::{CROSSED, CURVES, Curve, DIGEST_ABOVE_THE_ORDER, P256, P521, Signed};
use crate::{ACCEPTED, Case, assert_cases, bytes, verdict};

/// The name a curve has in the messages of the crate.
fn curve_name(curve: EcdsaCurve) -> &'static str {
    match curve {
        EcdsaCurve::P256 => "p256",
        EcdsaCurve::P384 => "p384",
        EcdsaCurve::P521 => "p521",
    }
}

/// The name a hash has in the messages of the crate.
fn hash_name(hash: HashAlg) -> &'static str {
    match hash {
        HashAlg::Sha256 => "sha256",
        HashAlg::Sha384 => "sha384",
        HashAlg::Sha512 => "sha512",
    }
}

fn algorithm(hash: HashAlg) -> Algorithm {
    match hash {
        HashAlg::Sha256 => Algorithm::EcdsaSha256,
        HashAlg::Sha384 => Algorithm::EcdsaSha384,
        HashAlg::Sha512 => Algorithm::EcdsaSha512,
    }
}

/// The signature is not the one of message, key and hash.
fn not_valid(curve: &Curve, hash: HashAlg) -> String {
    let (curve, hash) = (curve_name(curve.curve), hash_name(hash));
    format!(r#"InvalidSignature("{curve}/{hash} verify failed")"#)
}

/// One of the two halves is not a number from 1 to n - 1.
fn out_of_range(curve: &Curve) -> String {
    let curve = curve_name(curve.curve);
    format!(r#"InvalidSignature("{curve} sig parse: signature error")"#)
}

/// The signature value does not have the length of two numbers.
fn wrong_length(curve: &Curve, octets: usize) -> String {
    let expected = 2 * curve.curve.scalar_len();
    format!(r#"InvalidSignature("ecdsa R||S length: expected {expected}, got {octets}")"#)
}

fn signing_key(curve: &Curve) -> EcdsaSigningKey {
    EcdsaSigningKey::from_pkcs8_pem(&pem(PRIVATE, &private_der(curve)), curve.curve)
        .expect("the private key of the RFC")
}

fn verifying_key(curve: &Curve) -> EcdsaVerifyingKey {
    EcdsaVerifyingKey::from_public_key_pem(&pem(PUBLIC, &public_der(curve)), curve.curve)
        .expect("the public key of the RFC")
}

fn sign_with(curve: &Curve, hash: HashAlg, message: &[u8]) -> Result<Vec<u8>, SamlError> {
    let key = signing_key(curve);
    let value = sign(
        &SignedDocument::new(message),
        algorithm(hash),
        &SigningMaterial::Ecdsa { key: &key },
    )?;
    Ok(STANDARD.decode(value).expect("base64 text"))
}

fn verify_with(key: &EcdsaVerifyingKey, hash: HashAlg, message: &[u8], value: &[u8]) -> String {
    verdict(verify(
        &SignedDocument::new(message),
        algorithm(hash),
        &STANDARD.encode(value),
        &VerifyingMaterial::Ecdsa { key },
    ))
}

/// r and s of a signature, one after the other.
fn value(signed: &Signed) -> Vec<u8> {
    [bytes(signed.r), bytes(signed.s)].concat()
}

/// `verify` has no use for the pair P-521 and SHA-256, see
/// [`p_521_with_sha_256_is_refused`].
fn refused_pair(curve: &Curve, hash: HashAlg) -> bool {
    curve.curve == EcdsaCurve::P521 && hash == HashAlg::Sha256
}

/// The signatures of the RFC on a curve, without the refused pair.
fn signatures(curve: &'static Curve) -> impl Iterator<Item = &'static Signed> {
    curve
        .signatures
        .iter()
        .filter(move |signed| !refused_pair(curve, signed.hash))
}

#[test]
fn the_signatures_of_rfc_6979_are_accepted() {
    let mut checked = 0;
    for curve in CURVES {
        let key = verifying_key(curve);
        for signed in signatures(curve) {
            assert_eq!(
                verify_with(&key, signed.hash, signed.message, &value(signed)),
                ACCEPTED,
                "{:?} {:?}",
                curve.curve,
                signed.hash
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 16);
}

#[test]
fn both_forms_of_s_are_accepted() {
    // r with n - s is a signature whenever r with s is.
    for curve in CURVES {
        let key = verifying_key(curve);
        for signed in signatures(curve) {
            let other = minus(&bytes(curve.order), &bytes(signed.s));
            assert_eq!(
                verify_with(
                    &key,
                    signed.hash,
                    signed.message,
                    &[bytes(signed.r), other].concat()
                ),
                ACCEPTED,
                "{:?} {:?}",
                curve.curve,
                signed.hash
            );
        }
    }
}

#[test]
fn sign_gives_the_signatures_of_rfc_6979() {
    // P-256 with SHA-256, P-384 with SHA-384 and P-521 with SHA-512.
    for curve in CURVES {
        let hash = curve.curve.natural_hash();
        for signed in signatures(curve).filter(|signed| signed.hash == hash) {
            let signature = sign_with(curve, hash, signed.message).expect("a signature");
            assert_eq!(signature, value(signed), "{:?}", curve.curve);
        }
    }
}

#[test]
fn sign_with_another_hash_than_the_one_of_the_curve() {
    for (curve, signed) in &CROSSED {
        let signature = sign_with(curve, signed.hash, signed.message).expect("a signature");
        assert_eq!(
            signature,
            value(signed),
            "{:?} {:?}",
            curve.curve,
            signed.hash
        );
        assert_eq!(
            verify_with(
                &verifying_key(curve),
                signed.hash,
                signed.message,
                &signature
            ),
            ACCEPTED
        );
    }
}

#[test]
fn sign_with_a_digest_above_the_order() {
    let key = verifying_key(&P256);
    for [reduced, as_it_is] in &DIGEST_ABOVE_THE_ORDER {
        let signature = sign_with(&P256, reduced.hash, reduced.message).expect("a signature");
        assert_eq!(signature, value(reduced), "{:?}", reduced.hash);
        for signed in [reduced, as_it_is] {
            assert_eq!(
                verify_with(&key, signed.hash, signed.message, &value(signed)),
                ACCEPTED
            );
        }
    }
}

#[test]
fn what_sign_returns_for_p_521_is_accepted() {
    let key = verifying_key(&P521);
    for hash in [HashAlg::Sha384, HashAlg::Sha512] {
        for message in [&b"sample"[..], b"test", b""] {
            let signature = sign_with(&P521, hash, message).expect("a signature");
            assert_eq!(signature.len(), 132);
            assert_eq!(verify_with(&key, hash, message, &signature), ACCEPTED);
        }
    }
}

#[test]
fn p_521_with_sha_256_is_refused() {
    // The digest has 32 octets, fewer than half of the 66 octets of the
    // order: neither `sign` nor `verify` takes it.
    let mut checked = 0;
    let key = verifying_key(&P521);
    for signed in P521
        .signatures
        .iter()
        .filter(|signed| signed.hash == HashAlg::Sha256)
    {
        assert_eq!(
            verdict(sign_with(&P521, signed.hash, signed.message)),
            r#"InvalidSignature("p521 sign sha256: signature error")"#
        );
        assert_eq!(
            verify_with(&key, signed.hash, signed.message, &value(signed)),
            not_valid(&P521, signed.hash)
        );
        // The signature value is looked at first, as with the other pairs.
        let mut out_of_order = value(signed);
        out_of_order[..66].fill(0);
        assert_eq!(
            verify_with(&key, signed.hash, signed.message, &out_of_order),
            out_of_range(&P521)
        );
        checked += 1;
    }
    assert_eq!(checked, 2);
}

#[test]
fn another_message_hash_or_key_is_refused() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let key = verifying_key(curve);
        let other_key = generate_keypair(curve.curve).verifying;
        for signed in signatures(curve) {
            let value = value(signed);
            let name = format!("{:?} {:?}", curve.curve, signed.hash);
            let mut longer = signed.message.to_vec();
            longer.push(0);
            cases.push(Case::new(
                format!("{name}: message with one more octet"),
                verify_with(&key, signed.hash, &longer, &value),
                not_valid(curve, signed.hash),
            ));
            cases.push(Case::new(
                format!("{name}: another key"),
                verify_with(&other_key, signed.hash, signed.message, &value),
                not_valid(curve, signed.hash),
            ));
            for hash in [HashAlg::Sha256, HashAlg::Sha384, HashAlg::Sha512] {
                if hash != signed.hash {
                    cases.push(Case::new(
                        format!("{name}: verified with {hash:?}"),
                        verify_with(&key, hash, signed.message, &value),
                        not_valid(curve, hash),
                    ));
                }
            }
        }
    }
    assert_cases(&cases);
}

#[test]
fn a_changed_half_is_refused() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let key = verifying_key(curve);
        let length = curve.curve.scalar_len();
        for signed in signatures(curve) {
            let value = value(signed);
            for (name, at) in [("r", length - 1), ("s", 2 * length - 1)] {
                cases.push(Case::new(
                    format!("{:?} {:?}: lowest bit of {name}", curve.curve, signed.hash),
                    verify_with(&key, signed.hash, signed.message, &changed(&value, at)),
                    not_valid(curve, signed.hash),
                ));
            }
        }
    }
    assert_cases(&cases);
}

#[test]
fn r_and_s_are_numbers_from_1_to_the_order_minus_1() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let key = verifying_key(curve);
        let hash = curve.curve.natural_hash();
        let length = curve.curve.scalar_len();
        let order = bytes(curve.order);
        let zero = vec![0; length];
        let one = plus_one(&zero);
        let signed = signatures(curve)
            .find(|signed| signed.hash == hash)
            .expect("a signature");
        let (r, s) = (bytes(signed.r), bytes(signed.s));
        let numbers = [
            ("0", zero, out_of_range(curve)),
            ("1", one.clone(), not_valid(curve, hash)),
            ("n - 1", minus(&order, &one), not_valid(curve, hash)),
            ("n", order.clone(), out_of_range(curve)),
            ("n + 1", plus_one(&order), out_of_range(curve)),
            ("every bit set", vec![0xff; length], out_of_range(curve)),
        ];
        for (name, number, expected) in &numbers {
            cases.push(Case::new(
                format!("{:?}: r = {name}", curve.curve),
                verify_with(&key, hash, signed.message, &[&number[..], &s].concat()),
                expected,
            ));
            cases.push(Case::new(
                format!("{:?}: s = {name}", curve.curve),
                verify_with(&key, hash, signed.message, &[&r[..], number].concat()),
                expected,
            ));
        }
    }
    assert_cases(&cases);
}

#[test]
fn a_signature_value_of_another_length_is_refused() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let key = verifying_key(curve);
        for signed in signatures(curve) {
            let value = value(signed);
            let in_der = signature(&bytes(signed.r), &bytes(signed.s));
            let others = [
                ("empty", Vec::new()),
                ("one octet short", value[..value.len() - 1].to_vec()),
                ("without the first octet", value[1..].to_vec()),
                ("one octet long", [&value[..], &[0]].concat()),
                ("a zero octet in front", [&[0], &value[..]].concat()),
                ("r alone", bytes(signed.r)),
                ("in DER", in_der),
            ];
            for (name, other) in others {
                cases.push(Case::new(
                    format!("{:?} {:?}: {name}", curve.curve, signed.hash),
                    verify_with(&key, signed.hash, signed.message, &other),
                    wrong_length(curve, other.len()),
                ));
            }
        }
    }
    assert_cases(&cases);
}

#[test]
fn a_generated_key_signs_what_its_other_half_accepts() {
    for curve in CURVES {
        let pair = generate_keypair(curve.curve);
        assert_eq!(pair.curve, curve.curve);
        assert_eq!(pair.signing.curve(), curve.curve);
        assert_eq!(pair.verifying.curve(), curve.curve);
        let hash = curve.curve.natural_hash();
        let document = SignedDocument::new(b"<x/>");
        let value = sign(
            &document,
            algorithm(hash),
            &SigningMaterial::Ecdsa { key: &pair.signing },
        )
        .expect("a signature");
        verify(
            &document,
            algorithm(hash),
            &value,
            &VerifyingMaterial::Ecdsa {
                key: &pair.verifying,
            },
        )
        .expect("the signature of the pair");
        // Two calls give two keys.
        let other = generate_keypair(curve.curve);
        assert_ne!(
            pair.verifying.to_public_key_pem().expect("a PEM text"),
            other.verifying.to_public_key_pem().expect("a PEM text")
        );
    }
}
