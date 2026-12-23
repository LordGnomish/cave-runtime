// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `webauthn::cose::verify` with an ES256 key: the signatures of RFC 6979
//! A.2.5 with SHA-256 under the key of that section, in the form
//! `ECDSA-Sig-Value` has in DER, and what the function answers when the
//! message, the signature or the key is another one.
//!
//! `webauthn::authentication` and `webauthn::attestation::packed` hand the
//! error of `verify` to their callers unchanged, so the verdicts below are
//! the ones a relying party sees.

use cave_auth::saml::signing_ecdsa::HashAlg;
use cave_auth::webauthn::cose::{self, CoseKey};

use crate::encode::{
    BIT_STRING, INTEGER, SEQUENCE, SET, changed, der, integer, minus, plus_one, signature, unsigned,
};
use crate::vectors::{ALICE, P256, Signed};
use crate::{ACCEPTED, Case, assert_cases, bytes, verdict};

/// The key is usable, the signature is not the one of message and key.
const NOT_VALID: &str = r#"Signature("ES256 verify: signature error")"#;
/// The signature is not the DER form of two numbers from 1 to n - 1.
const NOT_A_SIGNATURE: &str = r#"Signature("ES256 sig DER: signature error")"#;
/// The two coordinates are not the ones of a point of the curve.
const NOT_A_POINT: &str = r#"Signature("ES256 vk: signature error")"#;

fn es256(x: &[u8], y: &[u8]) -> CoseKey {
    CoseKey::Es256 {
        x: x.try_into().expect("32 octets"),
        y: y.try_into().expect("32 octets"),
    }
}

/// The key of RFC 6979 A.2.5.
fn rfc_key() -> CoseKey {
    es256(&bytes(P256.x), &bytes(P256.y))
}

/// The signatures of RFC 6979 A.2.5 with SHA-256, for "sample" and "test".
fn signed() -> impl Iterator<Item = &'static Signed> {
    P256.signatures
        .iter()
        .filter(|signed| signed.hash == HashAlg::Sha256)
}

fn verify(key: &CoseKey, message: &[u8], signature: &[u8]) -> String {
    verdict(cose::verify(key, message, signature))
}

#[test]
fn the_signatures_of_rfc_6979_are_accepted() {
    assert_eq!(signed().count(), 2);
    for signed in signed() {
        let signature = signature(&bytes(signed.r), &bytes(signed.s));
        assert_eq!(verify(&rfc_key(), signed.message, &signature), ACCEPTED);
    }
}

#[test]
fn both_forms_of_s_are_accepted() {
    // For one of the two messages the s of the RFC is above n / 2, for the
    // other it is below; r with n - s is a signature whenever r with s is.
    let order = bytes(P256.order);
    for signed in signed() {
        let other = minus(&order, &bytes(signed.s));
        assert_eq!(
            verify(
                &rfc_key(),
                signed.message,
                &signature(&bytes(signed.r), &other)
            ),
            ACCEPTED
        );
    }
}

#[test]
fn a_refusal_is_a_signature_error_with_this_text() {
    let signed = signed().next().expect("a signature");
    let signature = signature(&bytes(signed.r), &bytes(signed.s));
    let error = cose::verify(&rfc_key(), b"another message", &signature)
        .expect_err("the signature is not the one of this message");
    assert_eq!(
        error.to_string(),
        "signature: ES256 verify: signature error"
    );
}

#[test]
fn another_message_signature_or_key_is_refused() {
    let key = rfc_key();
    for signed in signed() {
        let (r, s) = (bytes(signed.r), bytes(signed.s));
        let whole = signature(&r, &s);
        let mut longer = signed.message.to_vec();
        longer.push(0);
        assert_cases(&[
            Case::new(
                "message with one more octet",
                verify(&key, &longer, &whole),
                NOT_VALID,
            ),
            Case::new("empty message", verify(&key, b"", &whole), NOT_VALID),
            Case::new(
                "lowest bit of r changed",
                verify(&key, signed.message, &signature(&changed(&r, 31), &s)),
                NOT_VALID,
            ),
            Case::new(
                "lowest bit of s changed",
                verify(&key, signed.message, &signature(&r, &changed(&s, 31))),
                NOT_VALID,
            ),
            Case::new(
                "r and s in the other order",
                verify(&key, signed.message, &signature(&s, &r)),
                NOT_VALID,
            ),
            Case::new(
                "another key",
                verify(
                    &es256(&bytes(ALICE.x), &bytes(ALICE.y)),
                    signed.message,
                    &whole,
                ),
                NOT_VALID,
            ),
            Case::new(
                "the key with the other y-coordinate of the same x-coordinate",
                verify(
                    &es256(&bytes(P256.x), &minus(&bytes(P256.prime), &bytes(P256.y))),
                    signed.message,
                    &whole,
                ),
                NOT_VALID,
            ),
        ]);
    }
}

#[test]
fn r_and_s_are_numbers_from_1_to_the_order_minus_1() {
    let key = rfc_key();
    let order = bytes(P256.order);
    let signed = signed().next().expect("a signature");
    let (r, s) = (bytes(signed.r), bytes(signed.s));
    let one = plus_one(&[0; 32]);
    // r + 2^256.
    let above_256_bits = [&[1u8], &r[..]].concat();
    let numbers: [(&str, Vec<u8>, &str); 7] = [
        ("0", vec![0], NOT_A_SIGNATURE),
        ("1", vec![1], NOT_VALID),
        ("n - 1", minus(&order, &one), NOT_VALID),
        ("n", order.clone(), NOT_A_SIGNATURE),
        ("n + 1", plus_one(&order), NOT_A_SIGNATURE),
        ("2^256 - 1", vec![0xff; 32], NOT_A_SIGNATURE),
        ("a number of 257 bits", above_256_bits, NOT_A_SIGNATURE),
    ];
    let mut cases = Vec::new();
    for (name, number, expected) in &numbers {
        cases.push(Case::new(
            format!("r = {name}"),
            verify(&key, signed.message, &signature(number, &s)),
            *expected,
        ));
        cases.push(Case::new(
            format!("s = {name}"),
            verify(&key, signed.message, &signature(&r, number)),
            *expected,
        ));
    }
    assert_cases(&cases);
}

#[test]
fn a_signature_that_is_not_in_der_is_refused() {
    let key = rfc_key();
    // For "test", r has its first bit set and s starts with 01: one number
    // needs a zero octet in front in DER and the other must not have one.
    let signed = signed().nth(1).expect("the signature of \"test\"");
    let (r, s) = (bytes(signed.r), bytes(signed.s));
    let (r_der, s_der) = (integer(&r), integer(&s));
    let content = [&r_der[..], &s_der].concat();
    let whole = der(SEQUENCE, &content);
    let length = u8::try_from(content.len()).expect("one octet");
    let long_integer = |number: &[u8]| {
        let content = unsigned(number);
        let length = u8::try_from(content.len()).expect("one octet");
        [&[INTEGER, 0x81, length], &content[..]].concat()
    };
    assert_eq!(whole, signature(&r, &s));
    let refused: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("only the tag", whole[..1].to_vec()),
        ("only tag and length", whole[..2].to_vec()),
        ("without the last octet", whole[..whole.len() - 1].to_vec()),
        ("without the first octet", whole[1..].to_vec()),
        ("one octet behind", [&whole[..], &[0]].concat()),
        (
            "one octet behind s, inside the SEQUENCE",
            der(SEQUENCE, &[&content[..], &[0]].concat()),
        ),
        (
            "a third INTEGER",
            der(SEQUENCE, &[&content[..], &integer(&[1])].concat()),
        ),
        ("r alone", der(SEQUENCE, &r_der)),
        ("an empty SEQUENCE", der(SEQUENCE, &[])),
        (
            "the length of the SEQUENCE in the long form",
            [&[SEQUENCE, 0x81, length], &content[..]].concat(),
        ),
        (
            "the length of the SEQUENCE in the long form with a zero octet",
            [&[SEQUENCE, 0x82, 0, length], &content[..]].concat(),
        ),
        (
            "a SEQUENCE of indefinite length",
            [&[SEQUENCE, 0x80], &content[..], &[0, 0]].concat(),
        ),
        (
            "the length of r in the long form",
            der(SEQUENCE, &[&long_integer(&r)[..], &s_der].concat()),
        ),
        (
            "the length of s in the long form",
            der(SEQUENCE, &[&r_der[..], &long_integer(&s)].concat()),
        ),
        (
            "r with a zero octet more than it needs",
            der(
                SEQUENCE,
                &[&der(INTEGER, &[&[0, 0], &r[..]].concat())[..], &s_der].concat(),
            ),
        ),
        (
            "s with a zero octet it does not need",
            der(
                SEQUENCE,
                &[&r_der[..], &der(INTEGER, &[&[0], &s[..]].concat())].concat(),
            ),
        ),
        (
            "r without the zero octet it needs, a negative number",
            der(SEQUENCE, &[&der(INTEGER, &r)[..], &s_der].concat()),
        ),
        (
            "s = -1",
            der(SEQUENCE, &[&r_der[..], &der(INTEGER, &[0xff])].concat()),
        ),
        (
            "s without octets",
            der(SEQUENCE, &[&r_der[..], &der(INTEGER, &[])].concat()),
        ),
        ("a SET", der(SET, &content)),
        (
            "s as a BIT STRING",
            der(
                SEQUENCE,
                &[&r_der[..], &der(BIT_STRING, &unsigned(&s))].concat(),
            ),
        ),
        ("r and s as 64 octets", [&r[..], &s].concat()),
    ];
    assert_eq!(verify(&key, signed.message, &whole), ACCEPTED);
    let cases: Vec<Case> = refused
        .iter()
        .map(|(tried, octets)| {
            Case::new(
                *tried,
                verify(&key, signed.message, octets),
                NOT_A_SIGNATURE,
            )
        })
        .collect();
    assert_cases(&cases);
}

#[test]
fn a_key_that_is_not_a_point_is_refused() {
    let signed = signed().next().expect("a signature");
    let signature = signature(&bytes(signed.r), &bytes(signed.s));
    let (x, y) = (bytes(P256.x), bytes(P256.y));
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    let prime = bytes(P256.prime);
    let y_at_x_0 = bytes(P256.y_at_x_0);
    let x_at_y_1 = bytes(P256.x_at_y_1);
    let check = |x: &[u8], y: &[u8]| verify(&es256(x, y), signed.message, &signature);
    assert_cases(&[
        // The two points next to the edge are keys, only not the one of the
        // signature.
        Case::new("the point with x = 0", check(&zero, &y_at_x_0), NOT_VALID),
        Case::new("the point with y = 1", check(&x_at_y_1, &one), NOT_VALID),
        Case::new("x = p for x = 0", check(&prime, &y_at_x_0), NOT_A_POINT),
        Case::new(
            "y = p + 1 for y = 1",
            check(&x_at_y_1, &plus_one(&prime)),
            NOT_A_POINT,
        ),
        Case::new("x = 2^256 - 1", check(&[0xff; 32], &y), NOT_A_POINT),
        Case::new("y = 2^256 - 1", check(&x, &[0xff; 32]), NOT_A_POINT),
        Case::new(
            "lowest bit of x changed",
            check(&changed(&x, 31), &y),
            NOT_A_POINT,
        ),
        Case::new(
            "lowest bit of y changed",
            check(&x, &changed(&y, 31)),
            NOT_A_POINT,
        ),
        Case::new("x and y in the other order", check(&y, &x), NOT_A_POINT),
        Case::new("x = 0 and y = 0", check(&zero, &zero), NOT_A_POINT),
    ]);
}

#[test]
fn a_coordinate_has_32_octets() {
    use ciborium::value::Value;
    // The COSE_Key of RFC 6979 A.2.5 with other octets as coordinates. The
    // labels are the ones of RFC 8152 section 13.1.1.
    let parse = |x: &[u8], y: &[u8]| {
        let fields: [(i64, Value); 5] = [
            (1, Value::Integer(2.into())),
            (3, Value::Integer((-7).into())),
            (-1, Value::Integer(1.into())),
            (-2, Value::Bytes(x.to_vec())),
            (-3, Value::Bytes(y.to_vec())),
        ];
        let map = fields
            .into_iter()
            .map(|(label, value)| (Value::Integer(label.into()), value))
            .collect();
        let mut encoded = Vec::new();
        ciborium::ser::into_writer(&Value::Map(map), &mut encoded).expect("CBOR");
        verdict(cose::parse(&encoded))
    };
    let (x, y) = (bytes(P256.x), bytes(P256.y));
    let longer = |octets: &[u8]| [&[0], octets].concat();
    assert_cases(&[
        Case::new("32 and 32", parse(&x, &y), ACCEPTED),
        Case::new(
            "31 and 32",
            parse(&x[1..], &y),
            r#"Cose("expected 32-byte coord, got 31")"#,
        ),
        Case::new(
            "33 and 32, a zero octet in front",
            parse(&longer(&x), &y),
            r#"Cose("expected 32-byte coord, got 33")"#,
        ),
        Case::new(
            "32 and 31",
            parse(&x, &y[1..]),
            r#"Cose("expected 32-byte coord, got 31")"#,
        ),
        Case::new(
            "32 and 33, a zero octet in front",
            parse(&x, &longer(&y)),
            r#"Cose("expected 32-byte coord, got 33")"#,
        ),
    ]);
}
