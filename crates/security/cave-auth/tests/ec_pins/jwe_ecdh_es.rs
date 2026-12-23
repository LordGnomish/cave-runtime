// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `jwe::key_agreement::unwrap_ecdh_es_a256kw` with the key agreement of
//! RFC 7518 Appendix C, what it answers for an ephemeral key that is not
//! one, and `wrap_ecdh_es_a256kw` followed by `unwrap_ecdh_es_a256kw`.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use cave_auth::jwe::header::EphemeralPublicKey;
use cave_auth::jwe::key_agreement::{unwrap_ecdh_es_a256kw, wrap_ecdh_es_a256kw};
use p256::SecretKey;

use crate::encode::{changed, minus, plus_one};
use crate::vectors::{
    ALICE, AgreementKey, BOB, CONTENT_KEY, FROM_ALICE, P256, SHARED_SECRET_WITH_A_ZERO_IN_FRONT,
    X_WITH_A_ZERO_IN_FRONT, Y_WITH_A_ZERO_IN_FRONT,
};
use crate::{ACCEPTED, Case, assert_cases, bytes, verdict};

/// The two coordinates are not the ones of a point of the curve.
const NOT_A_POINT: &str = r#"Ecdh("crypto error")"#;
/// A coordinate does not have 32 octets.
const NOT_32_OCTETS: &str = r#"Ecdh("epk coords must be 32 bytes")"#;
/// The wrapped key does not belong to the two keys.
const NOT_THIS_KEY: &str = r#"Kw("integrity check failed")"#;
/// The wrapped key has a length no wrapped key has.
const NOT_A_WRAPPED_KEY: &str =
    r#"Kw("wrapped key length must be at least 24 and a multiple of 8")"#;

fn secret(key: &AgreementKey) -> SecretKey {
    SecretKey::from_slice(&bytes(key.private)).expect("a private key")
}

/// The `epk` header parameter with these coordinates.
fn epk(x: &[u8], y: &[u8]) -> EphemeralPublicKey {
    EphemeralPublicKey {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: URL_SAFE_NO_PAD.encode(x),
        y: URL_SAFE_NO_PAD.encode(y),
    }
}

/// How `unwrap_ecdh_es_a256kw` ends for [`BOB`].
fn unwrap(epk: &EphemeralPublicKey, wrapped: &[u8]) -> String {
    verdict(unwrap_ecdh_es_a256kw(&secret(&BOB), epk, wrapped))
}

#[test]
fn the_private_keys_belong_to_the_coordinates_the_rfc_prints() {
    use p256::pkcs8::EncodePublicKey as _;
    for key in [&ALICE, &BOB] {
        let public = secret(key).public_key();
        let der = public.to_public_key_der().expect("an encoded key");
        let point = [bytes(key.x), bytes(key.y)].concat();
        assert!(der.as_bytes().ends_with(&point));
    }
}

#[test]
fn a_key_wrapped_with_the_agreement_of_rfc_7518_is_unwrapped() {
    for sent in [
        &FROM_ALICE,
        &SHARED_SECRET_WITH_A_ZERO_IN_FRONT,
        &X_WITH_A_ZERO_IN_FRONT,
        &Y_WITH_A_ZERO_IN_FRONT,
    ] {
        let key = unwrap_ecdh_es_a256kw(
            &secret(&BOB),
            &epk(&bytes(sent.x), &bytes(sent.y)),
            &bytes(sent.wrapped),
        )
        .expect("the wrapped key");
        assert_eq!(key, bytes(CONTENT_KEY));
    }
}

#[test]
fn another_key_or_wrapped_key_is_refused() {
    let (x, y) = (bytes(FROM_ALICE.x), bytes(FROM_ALICE.y));
    let wrapped = bytes(FROM_ALICE.wrapped);
    let sent = epk(&x, &y);
    assert_eq!(wrapped.len(), 40);
    assert_cases(&[
        Case::new("as it was sent", unwrap(&sent, &wrapped), ACCEPTED),
        Case::new(
            "with the private key of the sender",
            verdict(unwrap_ecdh_es_a256kw(&secret(&ALICE), &sent, &wrapped)),
            NOT_THIS_KEY,
        ),
        Case::new(
            "with another ephemeral key",
            unwrap(&epk(&bytes(BOB.x), &bytes(BOB.y)), &wrapped),
            NOT_THIS_KEY,
        ),
        Case::new(
            "first octet of the wrapped key changed",
            unwrap(&sent, &changed(&wrapped, 0)),
            NOT_THIS_KEY,
        ),
        Case::new(
            "last octet of the wrapped key changed",
            unwrap(&sent, &changed(&wrapped, 39)),
            NOT_THIS_KEY,
        ),
        Case::new(
            "eight octets short",
            unwrap(&sent, &wrapped[..32]),
            NOT_THIS_KEY,
        ),
        Case::new(
            "one octet short",
            unwrap(&sent, &wrapped[..39]),
            NOT_A_WRAPPED_KEY,
        ),
        Case::new("empty", unwrap(&sent, &[]), NOT_A_WRAPPED_KEY),
    ]);
}

#[test]
fn the_other_y_coordinate_gives_the_same_shared_secret() {
    // Z is the x-coordinate of the product, and that is the same for a
    // point and its negative (x, p - y).
    let (x, y) = (bytes(FROM_ALICE.x), bytes(FROM_ALICE.y));
    let negative = epk(&x, &minus(&bytes(P256.prime), &y));
    assert_eq!(unwrap(&negative, &bytes(FROM_ALICE.wrapped)), ACCEPTED);
}

#[test]
fn an_ephemeral_key_that_is_not_a_point_is_refused() {
    let (x, y) = (bytes(FROM_ALICE.x), bytes(FROM_ALICE.y));
    let wrapped = bytes(FROM_ALICE.wrapped);
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    let prime = bytes(P256.prime);
    let y_at_x_0 = bytes(P256.y_at_x_0);
    let x_at_y_1 = bytes(P256.x_at_y_1);
    let check = |x: &[u8], y: &[u8]| unwrap(&epk(x, y), &wrapped);
    assert_cases(&[
        // The two points next to the edge are keys, only not the one of the
        // wrapped key.
        Case::new(
            "the point with x = 0",
            check(&zero, &y_at_x_0),
            NOT_THIS_KEY,
        ),
        Case::new("the point with y = 1", check(&x_at_y_1, &one), NOT_THIS_KEY),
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
    let wrapped = bytes(FROM_ALICE.wrapped);
    let (x, y) = (bytes(FROM_ALICE.x), bytes(FROM_ALICE.y));
    let longer = |octets: &[u8]| [&[0], octets].concat();
    // The same keys with the zero octet in front left out.
    let short_x = &X_WITH_A_ZERO_IN_FRONT;
    let short_y = &Y_WITH_A_ZERO_IN_FRONT;
    assert_cases(&[
        Case::new(
            "x of 31 octets",
            unwrap(&epk(&x[1..], &y), &wrapped),
            NOT_32_OCTETS,
        ),
        Case::new(
            "y of 31 octets",
            unwrap(&epk(&x, &y[1..]), &wrapped),
            NOT_32_OCTETS,
        ),
        Case::new(
            "x of 33 octets, a zero octet in front",
            unwrap(&epk(&longer(&x), &y), &wrapped),
            NOT_32_OCTETS,
        ),
        Case::new(
            "y of 33 octets, a zero octet in front",
            unwrap(&epk(&x, &longer(&y)), &wrapped),
            NOT_32_OCTETS,
        ),
        Case::new(
            "x without its zero octet in front",
            unwrap(
                &epk(&bytes(short_x.x)[1..], &bytes(short_x.y)),
                &bytes(short_x.wrapped),
            ),
            NOT_32_OCTETS,
        ),
        Case::new(
            "y without its zero octet in front",
            unwrap(
                &epk(&bytes(short_y.x), &bytes(short_y.y)[1..]),
                &bytes(short_y.wrapped),
            ),
            NOT_32_OCTETS,
        ),
        Case::new("no octets", unwrap(&epk(&[], &[]), &wrapped), NOT_32_OCTETS),
    ]);
}

#[test]
fn a_coordinate_is_base64url_without_padding() {
    let wrapped = bytes(FROM_ALICE.wrapped);
    let sent = epk(&bytes(FROM_ALICE.x), &bytes(FROM_ALICE.y));
    let padded = EphemeralPublicKey {
        x: URL_SAFE.encode(bytes(FROM_ALICE.x)),
        ..sent.clone()
    };
    // The y-coordinate of the RFC has a "_" in its text, "/" in the other
    // alphabet.
    let other_alphabet = EphemeralPublicKey {
        y: STANDARD
            .encode(bytes(FROM_ALICE.y))
            .trim_end_matches('=')
            .to_string(),
        ..sent
    };
    for epk in [padded, other_alphabet] {
        let verdict = unwrap(&epk, &wrapped);
        assert!(verdict.starts_with("Ecdh("), "{verdict}");
    }
}

#[test]
fn a_wrapped_key_is_unwrapped_by_the_receiver() {
    let receiver = secret(&BOB);
    let content_key = bytes(CONTENT_KEY);
    let mut seen = Vec::new();
    for _ in 0..8 {
        let sent = wrap_ecdh_es_a256kw(&receiver.public_key(), &content_key).expect("a key");
        assert_eq!(sent.encrypted_key.len(), 40);
        let epk = sent.epk.expect("an ephemeral key");
        assert_eq!((&epk.kty[..], &epk.crv[..]), ("EC", "P-256"));
        for coordinate in [&epk.x, &epk.y] {
            let octets = URL_SAFE_NO_PAD.decode(coordinate).expect("base64url text");
            assert_eq!(octets.len(), 32);
        }
        assert_eq!(
            unwrap_ecdh_es_a256kw(&receiver, &epk, &sent.encrypted_key).expect("the key"),
            content_key
        );
        assert_eq!(
            verdict(unwrap_ecdh_es_a256kw(
                &secret(&ALICE),
                &epk,
                &sent.encrypted_key
            )),
            NOT_THIS_KEY
        );
        // Each call has an ephemeral key of its own.
        assert!(!seen.contains(&epk.x));
        seen.push(epk.x);
    }
}

#[test]
fn a_content_key_of_another_length_is_not_wrapped() {
    let receiver = secret(&BOB).public_key();
    for length in [0, 7, 31, 33] {
        assert_eq!(
            verdict(wrap_ecdh_es_a256kw(&receiver, &vec![0x11; length])),
            r#"Kw("plaintext length must be a positive multiple of 8")"#,
            "{length} octets"
        );
    }
}
