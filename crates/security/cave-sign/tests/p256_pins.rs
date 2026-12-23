// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The P-256 keys and signatures of `signature`, driven through the public
//! API with fixed values.
//!
//! The key is the one of RFC 6979 Appendix A.2.5
//! (https://www.rfc-editor.org/rfc/rfc6979), copied from the RFC text.
//! `Keypair::sign` signs the SHA-256 digest of its payload as the message,
//! and ECDSA with SHA-256 hashes that digest once more, so the signatures
//! below are not the ones the RFC prints: they were computed for these
//! tests, how is stated at `Signed`. The nonce follows from key and message
//! (RFC 6979 section 3.2), so a key and a payload give one signature.
//!
//! So each test states what the crate does with one fixed input: the
//! signature it produces, what it accepts, what it refuses and with which
//! error. A change in any of these, for example after an update of the
//! `p256` dependency, shows up as a failing test.

use cave_sign::models::KeyAlgorithm;
use cave_sign::signature::{Keypair, sha256_digest, verify};

/// `x`, `Ux` and `Uy` of RFC 6979 A.2.5.
const PRIVATE: &str = "c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721";
const X: &str = "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6";
const Y: &str = "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299";
/// `q` of the RFC: the order n of the group.
const ORDER: &str = "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551";
/// The prime p of the field, and the generator G (FIPS 186-4 D.1.2.3).
const PRIME: &str = "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff";
const G_X: &str = "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296";
const G_Y: &str = "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";
/// The curve has a point with the x-coordinate 0; its y-coordinate is a
/// square root of the coefficient b.
const Y_AT_X_0: &str = "66485c780e2f83d72433bd5d84a06bb6541c2af31dae871728bf856a174f93f4";
/// The curve has a point with the y-coordinate 1; its x-coordinate is a
/// root of x^3 - 3x + b - 1.
const X_AT_Y_1: &str = "6916fac45e568b6b9e2e2ecd611b282e5fcc40a3067d601057f879ce5a8a73cc";

/// The signature of a payload under the key of the RFC.
///
/// The values were computed with the algorithm of RFC 6979 section 3.2 and
/// ECDSA written out in Python, run on the 32 octets of the digest as the
/// message. That program reproduces the ten signatures of A.2.5 from their
/// messages, and OpenSSL accepts the signatures below.
struct Signed {
    payload: &'static [u8],
    /// The SHA-256 digest of the payload.
    digest: &'static str,
    r: &'static str,
    s: &'static str,
    /// The number of octets of the DER form: it depends on the first bits
    /// of r and s.
    octets: usize,
}

const SIGNED: [Signed; 4] = [
    // r and s with the first bit set: a zero octet in front of both.
    Signed {
        payload: b"cave-sign pin 2",
        digest: "f810f5a03cecaba70b955e340fcfc18e0bae53bbe05c756fa605e7f7322a9676",
        r: "a48584bb9d033e2bfa237b4ca37ba152a6f0fe7dc8fbb113ecc600aa730c5be6",
        s: "fa012ddf205733e5b7049c6f44f236f2fc988c5de271ae7e510ffb4dc61f6338",
        octets: 72,
    },
    // Neither of them.
    Signed {
        payload: b"cave-sign pin 1",
        digest: "f88bd71391bcc834bb0e6fe7b827465d138ef656fff9b0f9d1d96986677edac5",
        r: "409db63709fad3175c1482809da5c0448dfe3c404f97c9c957e311429d237915",
        s: "46392dde6a4f00e8026eb03443f6b3c60eb2d46907ee71bf3f8928972330212d",
        octets: 70,
    },
    // r with a zero octet in its 32 octets.
    Signed {
        payload: b"cave-sign pin 579",
        digest: "b442ca74df0150062e7db244ef49acc789b1e1347dad51a0920ec01cdd07547d",
        r: "0055b67d493f11a7f1820f779660a63b6be115451f75fa4b5315b44b388095a4",
        s: "166fded02d51914c3201f2a0afda3751d4e5ca1aeba022ed41bc3961fc479de8",
        octets: 69,
    },
    // s with a zero octet in its 32 octets.
    Signed {
        payload: b"cave-sign pin 61",
        digest: "9a6c6bba49dafaee6289b19494d2dd138b8db6b05502c90c3cd106605cc3ae8c",
        r: "06936ba121bc6c5ee1d3b0a97c836f6ebe0b106b659f7eacb2e5c438b092ef21",
        s: "003595c6661011e9deb9e9bc9d505492191809dafe0bb2273efe60087d8c3e69",
        octets: 69,
    },
];

/// A payload for which the digest ECDSA works on, the SHA-256 digest of
/// `digest`, is a number above the order of the group: ffffffff97cef064....
/// That is so for one payload in 2^32; this one was found by counting.
///
/// RFC 6979 section 3.2 draws the nonce from the digest modulo the order.
/// The first signature has that nonce, the second one a nonce drawn from the
/// digest as it is. Both are signatures under the key of the RFC. They were
/// computed as the ones of [`SIGNED`].
const DIGEST_ABOVE_THE_ORDER: [Signed; 2] = [
    Signed {
        payload: b"cave-sign pin 100291304579",
        digest: "42306dc600ed062cc6be273a16a45d2374ed62f5fe7b59a7407e919049418419",
        r: "696f2f9ab808e6b667b1cda1fc990a493451a35a697a9df498543e36d6774b36",
        s: "00b47d11b669f622789e814cdb53b0a52d7d5d6ad40b8044105bb690eb3c7fc6",
        octets: 70,
    },
    Signed {
        payload: b"cave-sign pin 100291304579",
        digest: "42306dc600ed062cc6be273a16a45d2374ed62f5fe7b59a7407e919049418419",
        r: "a0af584a40f83eeb1a9311e6ef194f836231f841829e5ad498fcea39c772349c",
        s: "10cadb45b4b2e072410a1a1c547341214738712c9161b4daa9f6f6359916576c",
        octets: 71,
    },
];

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";
/// The signature is not the one of payload and key.
const MISMATCH: &str = r#"Verify("p256 signature mismatch")"#;
/// The signature is not the DER form of two numbers from 1 to n - 1.
const NOT_A_SIGNATURE: &str = r#"InvalidSignature("p256 sig der: signature error")"#;
/// The public key is not the encoding of a point of the curve.
const NOT_A_POINT: &str = r#"Key("p256 vk parse: signature error")"#;
/// The private key is not a number from 1 to n - 1.
const NOT_A_PRIVATE_KEY: &str = r#"Key("p256 from seed: signature error")"#;

/// The octets of a hexadecimal constant.
fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("hexadecimal text")
}

fn keypair() -> Keypair {
    let private: [u8; 32] = bytes(PRIVATE).try_into().expect("32 octets");
    Keypair::from_seed(KeyAlgorithm::EcdsaP256, &private).expect("the private key of the RFC")
}

/// A point in the uncompressed form (SEC 1 section 2.3.3): 04, x, y.
fn uncompressed(x: &[u8], y: &[u8]) -> Vec<u8> {
    [&[0x04u8], x, y].concat()
}

/// A point in the compressed form: 02 if y is even and 03 if it is odd, x.
fn compressed(x: &[u8], y: &[u8]) -> Vec<u8> {
    let odd = y.last().expect("a coordinate") & 1;
    [&[0x02 | odd], x].concat()
}

/// The public key of the RFC in the uncompressed form.
fn public_key() -> Vec<u8> {
    uncompressed(&bytes(X), &bytes(Y))
}

/// DER: a tag, the length of the content and the content.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = u8::try_from(content.len()).expect("a short content");
    assert!(length < 0x80);
    [&[tag, length], content].concat()
}

const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;

/// The content of the INTEGER of a number of zero or more: as few octets as
/// possible, with a zero octet in front if the first bit would be set
/// otherwise.
fn unsigned(number: &[u8]) -> Vec<u8> {
    let zeros = number.iter().take_while(|octet| **octet == 0).count();
    let mut content = number[zeros..].to_vec();
    if content.first().is_none_or(|octet| octet & 0x80 != 0) {
        content.insert(0, 0);
    }
    content
}

fn integer(number: &[u8]) -> Vec<u8> {
    der(INTEGER, &unsigned(number))
}

/// `ECDSA-Sig-Value` (RFC 3279 section 2.2.3): SEQUENCE { r, s }.
fn signature(r: &[u8], s: &[u8]) -> Vec<u8> {
    der(SEQUENCE, &[integer(r), integer(s)].concat())
}

fn whole(signed: &Signed) -> Vec<u8> {
    signature(&bytes(signed.r), &bytes(signed.s))
}

/// `a - b` for two numbers of 32 octets, a not below b.
fn minus(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut borrow = 0;
    let mut out = vec![0; a.len()];
    for at in (0..a.len()).rev() {
        let difference = i16::from(a[at]) - i16::from(b[at]) - borrow;
        borrow = i16::from(difference < 0);
        out[at] = u8::try_from(difference + 256 * borrow).expect("one octet");
    }
    assert_eq!(borrow, 0, "b is above a");
    out
}

/// `number + 1` in the same length.
fn plus_one(number: &[u8]) -> Vec<u8> {
    let mut out = number.to_vec();
    for octet in out.iter_mut().rev() {
        *octet = octet.wrapping_add(1);
        if *octet != 0 {
            break;
        }
    }
    out
}

/// `octets` with the lowest bit of the octet at `index` changed.
fn changed(octets: &[u8], index: usize) -> Vec<u8> {
    let mut out = octets.to_vec();
    out[index] ^= 0x01;
    out
}

/// How `verify` ends for a P-256 key, as text: [`ACCEPTED`], or the error
/// with its variant and its message as `Debug` prints them.
fn verdict(public_key: &[u8], payload: &[u8], signature: &[u8]) -> String {
    match verify(KeyAlgorithm::EcdsaP256, public_key, payload, signature) {
        Ok(()) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

/// Fails with every case that did not end as expected: what was tried, how
/// it ended, how it is expected to end.
#[track_caller]
fn assert_cases(cases: &[(&str, String, &str)]) {
    let different: Vec<String> = cases
        .iter()
        .filter(|(_, ended, expected)| ended != expected)
        .map(|(tried, ended, expected)| format!("{tried}: ended as {ended}, expected {expected}"))
        .collect();
    assert!(
        different.is_empty(),
        "{} of {} cases differ:\n{}",
        different.len(),
        cases.len(),
        different.join("\n")
    );
}

#[test]
fn the_public_key_is_the_one_rfc_6979_prints_in_the_uncompressed_form() {
    assert_eq!(keypair().public_key_bytes(), public_key());
}

#[test]
fn a_private_key_is_a_number_from_1_to_the_order_minus_1() {
    let order = bytes(ORDER);
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    let read = |private: &[u8]| {
        let private: [u8; 32] = private.try_into().expect("32 octets");
        Keypair::from_seed(KeyAlgorithm::EcdsaP256, &private)
    };
    // 1 gives the generator, n - 1 its negative (x, p - y).
    let (x, y) = (bytes(G_X), bytes(G_Y));
    assert_eq!(
        read(&one).expect("a key").public_key_bytes(),
        uncompressed(&x, &y)
    );
    assert_eq!(
        read(&minus(&order, &one))
            .expect("a key")
            .public_key_bytes(),
        uncompressed(&x, &minus(&bytes(PRIME), &y))
    );
    for (tried, private) in [
        ("0", zero),
        ("n", order.clone()),
        ("n + 1", plus_one(&order)),
        ("2^256 - 1", vec![0xff; 32]),
    ] {
        let error = read(&private).expect_err(tried);
        assert_eq!(format!("{error:?}"), NOT_A_PRIVATE_KEY, "{tried}");
    }
}

#[test]
fn the_signature_of_a_payload_is_the_one_of_its_sha_256_digest_in_der() {
    let key = keypair();
    for signed in &SIGNED {
        assert_eq!(sha256_digest(signed.payload), bytes(signed.digest));
        let signature = key.sign(signed.payload).expect("a signature");
        assert_eq!(signature, whole(signed));
        assert_eq!(signature.len(), signed.octets);
    }
}

#[test]
fn sign_with_a_digest_above_the_order() {
    let [reduced, as_it_is] = &DIGEST_ABOVE_THE_ORDER;
    assert_eq!(sha256_digest(reduced.payload), bytes(reduced.digest));
    let signature = keypair().sign(reduced.payload).expect("a signature");
    assert_eq!(signature, whole(reduced));
    assert_eq!(signature.len(), reduced.octets);
    for signed in [reduced, as_it_is] {
        assert_eq!(
            verdict(&public_key(), signed.payload, &whole(signed)),
            ACCEPTED
        );
    }
}

#[test]
fn a_generated_key_signs_what_its_public_key_accepts() {
    let key = Keypair::generate(KeyAlgorithm::EcdsaP256).expect("a key");
    let public = key.public_key_bytes();
    assert_eq!((public.len(), public[0]), (65, 0x04));
    let signature = key.sign(b"payload").expect("a signature");
    assert_eq!(verdict(public, b"payload", &signature), ACCEPTED);
    let other = Keypair::generate(KeyAlgorithm::EcdsaP256).expect("a key");
    assert_ne!(other.public_key_bytes(), public);
}

#[test]
fn verify_accepts_the_signature_of_the_payload() {
    for signed in &SIGNED {
        assert_eq!(
            verdict(&public_key(), signed.payload, &whole(signed)),
            ACCEPTED
        );
    }
}

#[test]
fn verify_accepts_both_forms_of_s() {
    // The s of the first payload is above n / 2, the ones of the others are
    // below; r with n - s is a signature whenever r with s is.
    let order = bytes(ORDER);
    for signed in &SIGNED {
        let other = minus(&order, &bytes(signed.s));
        let signature = signature(&bytes(signed.r), &other);
        assert_eq!(verdict(&public_key(), signed.payload, &signature), ACCEPTED);
    }
}

#[test]
fn verify_refuses_another_payload_signature_or_key() {
    let public = public_key();
    for signed in &SIGNED {
        let (r, s) = (bytes(signed.r), bytes(signed.s));
        let mut longer = signed.payload.to_vec();
        longer.push(b'.');
        assert_cases(&[
            (
                "payload with one more octet",
                verdict(&public, &longer, &whole(signed)),
                MISMATCH,
            ),
            // It is the payload that is hashed, whatever it is.
            (
                "the digest in the place of the payload",
                verdict(&public, &bytes(signed.digest), &whole(signed)),
                MISMATCH,
            ),
            (
                "lowest bit of r changed",
                verdict(&public, signed.payload, &signature(&changed(&r, 31), &s)),
                MISMATCH,
            ),
            (
                "lowest bit of s changed",
                verdict(&public, signed.payload, &signature(&r, &changed(&s, 31))),
                MISMATCH,
            ),
            (
                "another key",
                verdict(
                    &uncompressed(&bytes(G_X), &bytes(G_Y)),
                    signed.payload,
                    &whole(signed),
                ),
                MISMATCH,
            ),
        ]);
    }
}

#[test]
fn verify_refuses_r_and_s_out_of_range() {
    let public = public_key();
    let order = bytes(ORDER);
    let signed = &SIGNED[0];
    let (r, s) = (bytes(signed.r), bytes(signed.s));
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    let above_256_bits = [&[1u8], &r[..]].concat();
    for (name, number, expected) in [
        ("0", zero, NOT_A_SIGNATURE),
        ("1", one.clone(), MISMATCH),
        ("n - 1", minus(&order, &one), MISMATCH),
        ("n", order.clone(), NOT_A_SIGNATURE),
        ("n + 1", plus_one(&order), NOT_A_SIGNATURE),
        ("2^256 - 1", vec![0xff; 32], NOT_A_SIGNATURE),
        ("a number of 257 bits", above_256_bits, NOT_A_SIGNATURE),
    ] {
        for (half, signature) in [("r", signature(&number, &s)), ("s", signature(&r, &number))] {
            assert_eq!(
                verdict(&public, signed.payload, &signature),
                expected,
                "{half} = {name}"
            );
        }
    }
}

#[test]
fn verify_refuses_a_signature_that_is_not_in_der() {
    let public = public_key();
    // The numbers of the first payload need a zero octet in front in DER,
    // the ones of the second must not have one.
    for signed in &SIGNED[..2] {
        let (r, s) = (bytes(signed.r), bytes(signed.s));
        let (r_der, s_der) = (integer(&r), integer(&s));
        let content = [&r_der[..], &s_der].concat();
        let whole = der(SEQUENCE, &content);
        let length = whole[1];
        let zero_in_front = |number: &[u8]| {
            let content = [&[0], &unsigned(number)[..]].concat();
            der(INTEGER, &content)
        };
        let long_form = |number: &[u8]| {
            let content = unsigned(number);
            let length = u8::try_from(content.len()).expect("one octet");
            [&[INTEGER, 0x81, length], &content[..]].concat()
        };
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
                "a SEQUENCE of indefinite length",
                [&[SEQUENCE, 0x80], &content[..], &[0, 0]].concat(),
            ),
            (
                "the length of r in the long form",
                der(SEQUENCE, &[&long_form(&r)[..], &s_der].concat()),
            ),
            (
                "the length of s in the long form",
                der(SEQUENCE, &[&r_der[..], &long_form(&s)].concat()),
            ),
            (
                "r with a zero octet it does not need",
                der(SEQUENCE, &[&zero_in_front(&r)[..], &s_der].concat()),
            ),
            (
                "s with a zero octet it does not need",
                der(SEQUENCE, &[&r_der[..], &zero_in_front(&s)].concat()),
            ),
            (
                "r = -1",
                der(SEQUENCE, &[&der(INTEGER, &[0xff])[..], &s_der].concat()),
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
        assert_eq!(verdict(&public, signed.payload, &whole), ACCEPTED);
        for (tried, octets) in &refused {
            assert_eq!(
                verdict(&public, signed.payload, octets),
                NOT_A_SIGNATURE,
                "{tried}"
            );
        }
    }
    // Without the zero octet in front, r of the first payload is a negative
    // number.
    let signed = &SIGNED[0];
    let r = der(INTEGER, &bytes(signed.r));
    let negative = der(SEQUENCE, &[&r[..], &integer(&bytes(signed.s))].concat());
    assert_eq!(verdict(&public, signed.payload, &negative), NOT_A_SIGNATURE);
}

#[test]
fn verify_takes_the_compressed_form_of_the_public_key_too() {
    let (x, y) = (bytes(X), bytes(Y));
    for signed in &SIGNED {
        assert_eq!(
            verdict(&compressed(&x, &y), signed.payload, &whole(signed)),
            ACCEPTED
        );
        // The other first octet names the point (x, p - y).
        let negative = minus(&bytes(PRIME), &y);
        assert_eq!(
            verdict(&compressed(&x, &negative), signed.payload, &whole(signed)),
            MISMATCH
        );
    }
}

#[test]
fn verify_refuses_a_public_key_that_is_not_a_point() {
    let signed = &SIGNED[0];
    let whole = whole(signed);
    let (x, y) = (bytes(X), bytes(Y));
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    let prime = bytes(PRIME);
    let (y_at_x_0, x_at_y_1) = (bytes(Y_AT_X_0), bytes(X_AT_Y_1));
    let check = |public: &[u8]| verdict(public, signed.payload, &whole);
    assert_cases(&[
        // The two points next to the edge are keys, only not the one of the
        // signature.
        (
            "the point with x = 0",
            check(&uncompressed(&zero, &y_at_x_0)),
            MISMATCH,
        ),
        (
            "the point with x = 0, compressed",
            check(&compressed(&zero, &y_at_x_0)),
            MISMATCH,
        ),
        (
            "the point with y = 1",
            check(&uncompressed(&x_at_y_1, &one)),
            MISMATCH,
        ),
        (
            "x = p for x = 0",
            check(&uncompressed(&prime, &y_at_x_0)),
            NOT_A_POINT,
        ),
        (
            "x = p for x = 0, compressed",
            check(&compressed(&prime, &y_at_x_0)),
            NOT_A_POINT,
        ),
        (
            "y = p + 1 for y = 1",
            check(&uncompressed(&x_at_y_1, &plus_one(&prime))),
            NOT_A_POINT,
        ),
        (
            "x = 2^256 - 1",
            check(&uncompressed(&[0xff; 32], &y)),
            NOT_A_POINT,
        ),
        (
            "y = 2^256 - 1",
            check(&uncompressed(&x, &[0xff; 32])),
            NOT_A_POINT,
        ),
        (
            "lowest bit of x changed",
            check(&uncompressed(&changed(&x, 31), &y)),
            NOT_A_POINT,
        ),
        (
            "lowest bit of y changed",
            check(&uncompressed(&x, &changed(&y, 31))),
            NOT_A_POINT,
        ),
        // 1 is the x-coordinate of no point.
        (
            "x = 1, compressed",
            check(&compressed(&one, &y)),
            NOT_A_POINT,
        ),
        (
            "x = 0 and y = 0",
            check(&uncompressed(&zero, &zero)),
            NOT_A_POINT,
        ),
        (
            "the hybrid form 06",
            check(&[&[0x06], &x[..], &y].concat()),
            NOT_A_POINT,
        ),
        (
            "the hybrid form 07",
            check(&[&[0x07], &x[..], &y].concat()),
            NOT_A_POINT,
        ),
        (
            "the point at infinity, one zero octet",
            check(&[0]),
            NOT_A_POINT,
        ),
        ("65 zero octets", check(&[0; 65]), NOT_A_POINT),
        ("no octets", check(&[]), NOT_A_POINT),
        (
            "the coordinates without the first octet",
            check(&[&x[..], &y].concat()),
            NOT_A_POINT,
        ),
        ("one octet short", check(&public_key()[..64]), NOT_A_POINT),
        (
            "one octet long",
            check(&[&public_key()[..], &[0]].concat()),
            NOT_A_POINT,
        ),
        (
            "the first octet 04 and x alone",
            check(&[&[0x04], &x[..]].concat()),
            NOT_A_POINT,
        ),
        (
            "the first octet 02 and both",
            check(&[&[0x02], &x[..], &y].concat()),
            NOT_A_POINT,
        ),
    ]);
}
