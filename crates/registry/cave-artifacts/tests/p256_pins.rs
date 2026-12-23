// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The `ecdsa-p256` keys and signatures of `cosign`, driven through the
//! public API with fixed values.
//!
//! The key, the messages and the signatures are the ones of RFC 6979
//! Appendix A.2.5 with SHA-256 (https://www.rfc-editor.org/rfc/rfc6979),
//! copied from the RFC text. `cosign::sign` signs its payload as it is, and
//! the nonce follows from key and message (RFC 6979 section 3.2): the
//! signature has to be exactly the one the RFC prints.
//!
//! So each test states what the crate does with one fixed input: what it
//! signs, what it accepts, what it refuses and with which error. A change
//! in any of these, for example after an update of the `p256` dependency,
//! shows up as a failing test.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_artifacts::cosign::{self, Alg, KeyPair, PublicKeyHandle, Signature};
use p256::ecdsa::SigningKey;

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

/// A signature of A.2.5 with SHA-256.
struct Signed {
    message: &'static [u8],
    r: &'static str,
    s: &'static str,
}

const SIGNED: [Signed; 2] = [
    Signed {
        message: b"sample",
        r: "efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716",
        s: "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
    },
    Signed {
        message: b"test",
        r: "f1abb023518351cd71d881567b1ea663ed3efcf6c5132b354f28d3b0b7d38367",
        s: "019f4113742a2b14bd25926b49c649155f267e60d3814b4c0cc84250e46f0083",
    },
];

/// A message whose SHA-256 digest is a number above the order of the group,
/// ffffffff293886d3...: that is so for one digest in 2^32. It is the one of
/// test 325 of `ecdsa_secp256r1_sha256` of Project Wycheproof
/// (https://github.com/C2SP/wycheproof).
///
/// RFC 6979 section 3.2 draws the nonce from the digest modulo the order.
/// The first signature has that nonce, the second one a nonce drawn from the
/// digest as it is. Both are signatures under the key of A.2.5. They were
/// computed with the algorithm of the RFC written out in Python; that
/// program reproduces the ten signatures of A.2.5.
const DIGEST_ABOVE_THE_ORDER: [Signed; 2] = [
    Signed {
        message: b"3610672442",
        r: "f579af68f595cc5a042b4eabff9e10f4454edd25b7884d0c732208befe3abeb9",
        s: "b057de6d7a8ef5fcda90a45db3f9af274eb18c6e8e61e9990cbf6ed7de9c7162",
    },
    Signed {
        message: b"3610672442",
        r: "bd3a526b0159b793ef0257001af02f09cbdaf88da6749093ef88918b2b0945ef",
        s: "9698c365d143b55b3ed7f461907cdf431c8e44924f618778684abf73772e25ce",
    },
];

/// Object identifiers, the octets after tag and length: `id-ecPublicKey`,
/// `secp256r1`, `secp384r1` (RFC 5480 section 2.1.1) and `rsaEncryption`
/// (RFC 8017 Appendix C).
const EC_PUBLIC_KEY: &str = "2a8648ce3d0201";
const SECP256R1: &str = "2a8648ce3d030107";
const SECP384R1: &str = "2b81040022";
const RSA: &str = "2a864886f70d010101";

/// The key identifier. It is the same in every test.
const KEY_ID: &str = "pins";

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";
/// The signature is not the one of payload and key.
const NOT_VALID: &str = "EcdsaVerifyFailed";

/// The verdict for a public key that is refused for `reason`.
fn malformed(reason: &str) -> String {
    format!("MalformedKey({reason:?})")
}

/// The octets of a hexadecimal constant.
fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("hexadecimal text")
}

fn key_pair() -> KeyPair {
    KeyPair::EcdsaP256 {
        id: KEY_ID.to_string(),
        signing: SigningKey::from_slice(&bytes(PRIVATE)).expect("the private key of the RFC"),
    }
}

/// DER: a tag, the length of the content and the content.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = u8::try_from(content.len()).expect("a short content");
    assert!(length < 0x80);
    [&[tag, length], content].concat()
}

const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const NULL: u8 = 0x05;
const OBJECT_IDENTIFIER: u8 = 0x06;
const SEQUENCE: u8 = 0x30;

/// `AlgorithmIdentifier` with the parameters given as they are.
fn algorithm(oid: &str, parameters: &[u8]) -> Vec<u8> {
    let oid = der(OBJECT_IDENTIFIER, &bytes(oid));
    der(SEQUENCE, &[&oid[..], parameters].concat())
}

/// The `AlgorithmIdentifier` of a key on a named curve.
fn named_curve(oid: &str) -> Vec<u8> {
    algorithm(EC_PUBLIC_KEY, &der(OBJECT_IDENTIFIER, &bytes(oid)))
}

/// `SubjectPublicKeyInfo` (RFC 5280 section 4.1) of a key given as octets.
fn spki(algorithm: &[u8], key: &[u8]) -> Vec<u8> {
    let key = der(BIT_STRING, &[&[0], key].concat());
    der(SEQUENCE, &[algorithm, &key].concat())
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

/// The `SubjectPublicKeyInfo` of the key of the RFC.
fn public_der() -> Vec<u8> {
    spki(&named_curve(SECP256R1), &uncompressed(&bytes(X), &bytes(Y)))
}

/// The textual encoding (RFC 7468) of `der` under `label`, `width`
/// characters a line.
fn pem_with_width(label: &str, der: &[u8], width: usize) -> String {
    let text = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in text.as_bytes().chunks(width) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

const PUBLIC: &str = "PUBLIC KEY";

fn pem(label: &str, der: &[u8]) -> String {
    pem_with_width(label, der, 64)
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

/// How `cosign::verify` ends for the public key in `spki_pem` and a
/// signature given as octets, as text: [`ACCEPTED`], or the error with its
/// variant and its message as `Debug` prints them.
fn verdict(spki_pem: &str, payload: &[u8], signature: &[u8]) -> String {
    let key = PublicKeyHandle::EcdsaP256 {
        id: KEY_ID.to_string(),
        spki_pem: spki_pem.to_string(),
    };
    let signature = Signature::EcdsaP256 {
        key_id: KEY_ID.to_string(),
        sig_b64: STANDARD.encode(signature),
    };
    match cosign::verify(&key, payload, &signature) {
        Ok(()) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

/// How `cosign::verify` ends for the first signature of the RFC and the
/// public key in `spki_pem`.
fn read(spki_pem: &str) -> String {
    verdict(spki_pem, SIGNED[0].message, &value(&SIGNED[0]))
}

/// r and s of a signature, one after the other.
fn value(signed: &Signed) -> Vec<u8> {
    [bytes(signed.r), bytes(signed.s)].concat()
}

/// Fails with every case that did not end as expected: what was tried, how
/// it ended, how it is expected to end.
#[track_caller]
fn assert_cases(cases: &[(&str, String, String)]) {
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
fn the_handle_carries_the_public_key_of_rfc_6979_in_pem() {
    match key_pair().public_handle().expect("a handle") {
        PublicKeyHandle::EcdsaP256 { id, spki_pem } => {
            assert_eq!(id, KEY_ID);
            assert_eq!(spki_pem, pem(PUBLIC, &public_der()));
        }
        other => panic!("not an ecdsa-p256 handle: {other:?}"),
    }
}

#[test]
fn sign_gives_the_signatures_of_rfc_6979() {
    for signed in &SIGNED {
        match cosign::sign(&key_pair(), signed.message).expect("a signature") {
            Signature::EcdsaP256 { key_id, sig_b64 } => {
                assert_eq!(key_id, KEY_ID);
                assert_eq!(sig_b64, STANDARD.encode(value(signed)));
            }
            other => panic!("not an ecdsa-p256 signature: {other:?}"),
        }
    }
}

#[test]
fn sign_with_a_digest_above_the_order() {
    let [reduced, as_it_is] = &DIGEST_ABOVE_THE_ORDER;
    match cosign::sign(&key_pair(), reduced.message).expect("a signature") {
        Signature::EcdsaP256 { sig_b64, .. } => {
            assert_eq!(sig_b64, STANDARD.encode(value(reduced)));
        }
        other => panic!("not an ecdsa-p256 signature: {other:?}"),
    }
    let key = pem(PUBLIC, &public_der());
    for signed in [reduced, as_it_is] {
        assert_eq!(verdict(&key, signed.message, &value(signed)), ACCEPTED);
    }
}

#[test]
fn verify_accepts_the_signatures_of_rfc_6979() {
    let key = pem(PUBLIC, &public_der());
    for signed in &SIGNED {
        assert_eq!(verdict(&key, signed.message, &value(signed)), ACCEPTED);
        // And the signature as `cosign::sign` returns it, with the handle
        // as `public_handle` returns it.
        let handle = key_pair().public_handle().expect("a handle");
        let signature = cosign::sign(&key_pair(), signed.message).expect("a signature");
        cosign::verify(&handle, signed.message, &signature).expect("the signature of the key");
    }
}

#[test]
fn verify_accepts_both_forms_of_s() {
    // The s of "sample" is above n / 2, the one of "test" is below; r with
    // n - s is a signature whenever r with s is.
    let key = pem(PUBLIC, &public_der());
    for signed in &SIGNED {
        let other = minus(&bytes(ORDER), &bytes(signed.s));
        assert_eq!(
            verdict(&key, signed.message, &[bytes(signed.r), other].concat()),
            ACCEPTED
        );
    }
}

#[test]
fn a_generated_key_signs_what_its_handle_accepts() {
    let key = KeyPair::generate(Alg::EcdsaP256);
    let handle = key.public_handle().expect("a handle");
    let signature = cosign::sign(&key, b"payload").expect("a signature");
    cosign::verify(&handle, b"payload", &signature).expect("the signature of the key");
    let other = KeyPair::generate(Alg::EcdsaP256);
    let other = other.public_handle().expect("a handle");
    let error = cosign::verify(&other, b"payload", &signature).expect_err("another key");
    assert_eq!(format!("{error:?}"), NOT_VALID);
}

#[test]
fn verify_refuses_another_payload_signature_or_key() {
    let key = pem(PUBLIC, &public_der());
    let other_key = spki(
        &named_curve(SECP256R1),
        &uncompressed(&bytes(G_X), &bytes(G_Y)),
    );
    for signed in &SIGNED {
        let value = value(signed);
        let mut longer = signed.message.to_vec();
        longer.push(0);
        let refused = |tried, ended| (tried, ended, NOT_VALID.to_string());
        assert_cases(&[
            refused(
                "payload with one more octet",
                verdict(&key, &longer, &value),
            ),
            refused("empty payload", verdict(&key, b"", &value)),
            refused(
                "lowest bit of r changed",
                verdict(&key, signed.message, &changed(&value, 31)),
            ),
            refused(
                "lowest bit of s changed",
                verdict(&key, signed.message, &changed(&value, 63)),
            ),
            refused(
                "another key",
                verdict(&pem(PUBLIC, &other_key), signed.message, &value),
            ),
        ]);
    }
}

#[test]
fn verify_refuses_r_and_s_out_of_range() {
    let key = pem(PUBLIC, &public_der());
    let order = bytes(ORDER);
    let signed = &SIGNED[0];
    let (r, s) = (bytes(signed.r), bytes(signed.s));
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    for (name, number) in [
        ("0", zero),
        ("1", one.clone()),
        ("n - 1", minus(&order, &one)),
        ("n", order.clone()),
        ("n + 1", plus_one(&order)),
        ("2^256 - 1", vec![0xff; 32]),
    ] {
        for (half, value) in [
            ("r", [&number[..], &s].concat()),
            ("s", [&r[..], &number].concat()),
        ] {
            assert_eq!(
                verdict(&key, signed.message, &value),
                NOT_VALID,
                "{half} = {name}"
            );
        }
    }
}

#[test]
fn verify_refuses_a_signature_that_is_not_64_octets() {
    let key = pem(PUBLIC, &public_der());
    let signed = &SIGNED[1];
    let value = value(signed);
    // ECDSA-Sig-Value of the same numbers: r has its first bit set and
    // needs a zero octet in front, s does not.
    let r = der(0x02, &[&[0], &value[..32]].concat());
    let s = der(0x02, &value[32..]);
    for (tried, other) in [
        ("empty", Vec::new()),
        ("one octet short", value[..63].to_vec()),
        ("without the first octet", value[1..].to_vec()),
        ("one octet long", [&value[..], &[0]].concat()),
        ("a zero octet in front", [&[0], &value[..]].concat()),
        ("r alone", value[..32].to_vec()),
        ("in DER", der(SEQUENCE, &[r, s].concat())),
    ] {
        assert_eq!(verdict(&key, signed.message, &other), NOT_VALID, "{tried}");
    }
}

#[test]
fn verify_takes_other_texts_of_the_same_public_key_too() {
    let written = pem(PUBLIC, &public_der());
    let compressed = spki(&named_curve(SECP256R1), &compressed(&bytes(X), &bytes(Y)));
    for (tried, text) in [
        ("compressed form", pem(PUBLIC, &compressed)),
        ("lines ended by CR LF", written.replace('\n', "\r\n")),
        ("no line ending at the end", written.trim_end().to_string()),
        (
            "text in front",
            format!("Public-Key of the example\n{written}"),
        ),
        ("an empty line in front", format!("\n{written}")),
    ] {
        assert_eq!(read(&text), ACCEPTED, "{tried}");
    }
}

#[test]
fn verify_refuses_another_text_around_a_public_key() {
    let public = public_der();
    let written = pem(PUBLIC, &public);
    let first_line = "-----BEGIN PUBLIC KEY-----\n";
    let body = &written[first_line.len()..];
    let refused = |tried, text: &str, reason: &str| {
        (
            tried,
            read(text),
            malformed(&format!("ASN.1 error: PEM error: {reason}")),
        )
    };
    assert_cases(&[
        refused(
            "nothing",
            "",
            "PEM preamble contains invalid data (NUL byte)",
        ),
        refused(
            "text behind",
            &format!("{written}behind\n"),
            "PEM error in pre-encapsulation boundary",
        ),
        refused(
            "no first line",
            body,
            "PEM preamble contains invalid data (NUL byte)",
        ),
        refused(
            "label CERTIFICATE",
            &pem("CERTIFICATE", &public),
            "unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
        ),
        refused(
            "label EC PUBLIC KEY",
            &pem("EC PUBLIC KEY", &public),
            "unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
        ),
        refused(
            "label PRIVATE KEY",
            &pem("PRIVATE KEY", &public),
            "unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
        ),
        refused(
            "another label in the last line",
            &written.replace("END PUBLIC", "END OTHER"),
            "PEM error in post-encapsulation boundary",
        ),
        refused(
            "lines of 76",
            &pem_with_width(PUBLIC, &public, 76),
            "PEM Base64 error: invalid Base64 encoding",
        ),
        refused(
            "a header",
            &format!("{first_line}Name: value\n\n{body}"),
            "PEM headers disallowed by RFC7468",
        ),
    ]);
}

#[test]
fn verify_refuses_another_structure_than_the_one_of_a_public_key() {
    let public = public_der();
    let point = uncompressed(&bytes(X), &bytes(Y));
    let refused =
        |tried, der: &[u8], reason: &str| (tried, read(&pem(PUBLIC, der)), malformed(reason));
    assert_cases(&[
        refused(
            "one octet behind",
            &[&public[..], &[0]].concat(),
            "ASN.1 error: trailing data at end of DER message: decoded 91 bytes, \
             1 bytes remaining at DER byte 91",
        ),
        refused(
            "without the last octet",
            &public[..90],
            "ASN.1 error: ASN.1 DER message is incomplete: expected 91, actual 90 \
             at DER byte 0",
        ),
        refused(
            "the key as OCTET STRING",
            &der(
                SEQUENCE,
                &[named_curve(SECP256R1), der(OCTET_STRING, &point)].concat(),
            ),
            "ASN.1 error: unexpected ASN.1 DER tag: expected BIT STRING, got OCTET STRING",
        ),
        refused(
            "the name of another curve",
            &spki(&named_curve(SECP384R1), &point),
            "unknown/unsupported algorithm OID: 1.3.132.0.34",
        ),
        refused(
            "the algorithm of an RSA key",
            &spki(&algorithm(RSA, &der(NULL, &[])), &point),
            "unknown/unsupported algorithm OID: 1.2.840.113549.1.1.1",
        ),
        refused(
            "no parameters",
            &spki(&algorithm(EC_PUBLIC_KEY, &[]), &point),
            "AlgorithmIdentifier parameters missing",
        ),
        refused(
            "NULL as parameters",
            &spki(&algorithm(EC_PUBLIC_KEY, &der(NULL, &[])), &point),
            "ASN.1 error: unexpected ASN.1 DER tag: expected OBJECT IDENTIFIER, got NULL",
        ),
        // `SpecifiedECDomain` is a SEQUENCE (SEC 1 section C.2); it is
        // refused for being one, whatever it holds.
        refused(
            "explicit parameters",
            &spki(
                &algorithm(EC_PUBLIC_KEY, &der(SEQUENCE, &der(0x02, &[1]))),
                &point,
            ),
            "ASN.1 error: unexpected ASN.1 DER tag: expected OBJECT IDENTIFIER, got SEQUENCE",
        ),
    ]);
}

#[test]
fn verify_refuses_a_public_key_that_is_not_a_point() {
    let (x, y) = (bytes(X), bytes(Y));
    let zero = vec![0; 32];
    let one = plus_one(&zero);
    let prime = bytes(PRIME);
    let (y_at_x_0, x_at_y_1) = (bytes(Y_AT_X_0), bytes(X_AT_Y_1));
    let check = |key: Vec<u8>| read(&pem(PUBLIC, &spki(&named_curve(SECP256R1), &key)));
    // The points next to the edge are keys, only not the one of the
    // signature.
    let is_a_key = |tried, key| (tried, check(key), NOT_VALID.to_string());
    let not_a_point = |tried, key| {
        (
            tried,
            check(key),
            malformed("ASN.1 error: malformed ASN.1 DER value for BIT STRING"),
        )
    };
    assert_cases(&[
        is_a_key("the point with x = 0", uncompressed(&zero, &y_at_x_0)),
        is_a_key(
            "the point with x = 0, compressed",
            compressed(&zero, &y_at_x_0),
        ),
        is_a_key("the point with y = 1", uncompressed(&x_at_y_1, &one)),
        not_a_point("x = p for x = 0", uncompressed(&prime, &y_at_x_0)),
        not_a_point("x = p for x = 0, compressed", compressed(&prime, &y_at_x_0)),
        not_a_point(
            "y = p + 1 for y = 1",
            uncompressed(&x_at_y_1, &plus_one(&prime)),
        ),
        not_a_point("x = 2^256 - 1", uncompressed(&[0xff; 32], &y)),
        not_a_point("y = 2^256 - 1", uncompressed(&x, &[0xff; 32])),
        not_a_point(
            "lowest bit of x changed",
            uncompressed(&changed(&x, 31), &y),
        ),
        not_a_point(
            "lowest bit of y changed",
            uncompressed(&x, &changed(&y, 31)),
        ),
        // 1 is the x-coordinate of no point.
        not_a_point("x = 1, compressed", compressed(&one, &y)),
        not_a_point("x = 0 and y = 0", uncompressed(&zero, &zero)),
        not_a_point("the hybrid form 06", [&[0x06], &x[..], &y].concat()),
        not_a_point("the hybrid form 07", [&[0x07], &x[..], &y].concat()),
        not_a_point("the point at infinity, one zero octet", vec![0]),
        not_a_point("65 zero octets", vec![0; 65]),
        not_a_point("no octets", Vec::new()),
        not_a_point(
            "the coordinates without the first octet",
            [&x[..], &y].concat(),
        ),
        not_a_point("one octet short", uncompressed(&x, &y[..31])),
        not_a_point("one octet long", [&uncompressed(&x, &y)[..], &[0]].concat()),
        not_a_point("the first octet 04 and x alone", [&[0x04], &x[..]].concat()),
        not_a_point(
            "the first octet 02 and both",
            [&[0x02], &x[..], &y].concat(),
        ),
    ]);
}
