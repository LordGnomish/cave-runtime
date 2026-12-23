// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `webauthn::cose::verify` with an RS256 key: the signature of RFC 7515
//! Appendix A.2 under its key, and what the function answers when the
//! message, the signature or the key is another one.
//!
//! `webauthn::authentication` and `webauthn::attestation::packed` hand the
//! error of `verify` to their callers unchanged, so the verdicts below are
//! the ones a relying party sees.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cave_auth::webauthn::cose::{self, CoseKey};

use crate::vectors::{
    E_65537, RFC7515_A2_HEADER, RFC7515_A2_N, RFC7515_A2_PAYLOAD, RFC7515_A2_SIGNATURE,
    RFC7515_A2_SIGNING_INPUT, RFC7516_A1_KEY, RFC7520_5_2_KEY, RS256_SIGNATURE_4096, SHORT_512_N,
    SHORT_512_SIGNATURE, SHORT_1023_N, SHORT_1023_SIGNATURE, SHORT_1024_N, SHORT_1024_SIGNATURE,
};
use crate::{ACCEPTED, Case, assert_cases, bytes, verdict};

/// The key is usable, the signature is not the one of message and key.
const NOT_VALID: &str = r#"Signature("RS256 verify: signature error: verification error")"#;
/// The signature has more than 1024 octets.
const TOO_LONG_TO_READ: &str = r#"Signature("RS256 sig: signature error")"#;
/// The modulus has fewer than 2048 bits (RFC 8812 section 2).
const MODULUS_TOO_SMALL: &str = r#"Signature("RS256 pk: modulus too small")"#;
/// The modulus is even, or not above the public exponent.
const INVALID_MODULUS: &str = r#"Signature("RS256 pk: invalid modulus")"#;
/// The modulus has more than 4096 bits.
const MODULUS_TOO_LARGE: &str = r#"Signature("RS256 pk: modulus too large")"#;
/// The public exponent is even.
const INVALID_EXPONENT: &str = r#"Signature("RS256 pk: invalid exponent")"#;
/// The public exponent is 1.
const EXPONENT_TOO_SMALL: &str = r#"Signature("RS256 pk: public exponent too small")"#;
/// The public exponent is above 2^33 - 1.
const EXPONENT_TOO_LARGE: &str = r#"Signature("RS256 pk: public exponent too large")"#;

fn rs256(n: &[u8], e: &[u8]) -> CoseKey {
    CoseKey::Rs256 {
        n: n.to_vec(),
        e: e.to_vec(),
    }
}

/// The key of RFC 7515 A.2.
fn rfc_key() -> CoseKey {
    rs256(&bytes(RFC7515_A2_N), &bytes(E_65537))
}

/// The JWS Signing Input of RFC 7515 A.2.
fn message() -> Vec<u8> {
    bytes(RFC7515_A2_SIGNING_INPUT)
}

/// The JWS Signature of RFC 7515 A.2.
fn signature() -> Vec<u8> {
    bytes(RFC7515_A2_SIGNATURE)
}

fn verify(key: &CoseKey, message: &[u8], signature: &[u8]) -> String {
    verdict(cose::verify(key, message, signature))
}

/// `octets` with `prefix` in front.
fn prefixed(prefix: &[u8], octets: &[u8]) -> Vec<u8> {
    [prefix, octets].concat()
}

/// `octets` with the bits of `mask` flipped in the octet at `index`.
fn flipped(octets: &[u8], index: usize, mask: u8) -> Vec<u8> {
    let mut out = octets.to_vec();
    out[index] ^= mask;
    out
}

#[test]
fn the_message_is_the_signing_input_of_the_rfc() {
    // RFC 7515 A.2.1: BASE64URL(UTF8(JWS Protected Header)) || '.' ||
    // BASE64URL(JWS Payload).
    let mut built = URL_SAFE_NO_PAD
        .encode(bytes(RFC7515_A2_HEADER))
        .into_bytes();
    built.push(b'.');
    built.extend(
        URL_SAFE_NO_PAD
            .encode(bytes(RFC7515_A2_PAYLOAD))
            .into_bytes(),
    );
    assert_eq!(built, message());
    assert_eq!(bytes(RFC7515_A2_HEADER), br#"{"alg":"RS256"}"#);
}

#[test]
fn the_signature_of_the_rfc_is_accepted() {
    assert_eq!(verify(&rfc_key(), &message(), &signature()), ACCEPTED);
}

#[test]
fn a_refusal_is_a_signature_error_with_this_text() {
    let error = cose::verify(&rfc_key(), b"another message", &signature())
        .expect_err("the signature is not the one of this message");
    assert_eq!(
        error.to_string(),
        "signature: RS256 verify: signature error: verification error"
    );
    let error = cose::verify(&rs256(&[], &bytes(E_65537)), &message(), &signature())
        .expect_err("the key has no modulus");
    assert_eq!(error.to_string(), "signature: RS256 pk: modulus too small");
}

#[test]
fn an_rs256_key_keeps_its_octets_through_cbor() {
    let n = bytes(RFC7515_A2_N);
    let e = bytes(E_65537);
    let encoded = cose::encode(&rs256(&n, &e)).expect("encode");
    let parsed = cose::parse(&encoded).expect("parse");
    match &parsed {
        CoseKey::Rs256 { n: n2, e: e2 } => {
            assert_eq!(n2, &n);
            assert_eq!(e2, &e);
        }
        other => panic!("expected an RS256 key, got {other:?}"),
    }
    assert_eq!(verify(&parsed, &message(), &signature()), ACCEPTED);

    // `parse` does not look at the numbers: a key without modulus and
    // exponent is read as it is, and refused when it is used.
    let encoded = cose::encode(&rs256(&[], &[])).expect("encode");
    let parsed = cose::parse(&encoded).expect("parse");
    assert!(matches!(&parsed, CoseKey::Rs256 { n, e } if n.is_empty() && e.is_empty()));
    assert_eq!(verify(&parsed, &message(), &signature()), MODULUS_TOO_SMALL);
}

#[test]
fn another_message_is_refused() {
    let key = rfc_key();
    let message = message();
    let signature = signature();
    let last = message.len() - 1;
    assert_cases(&[
        Case {
            tried: "first octet of the message changed",
            ended: verify(&key, &flipped(&message, 0, 0x01), &signature),
            expected: NOT_VALID,
        },
        Case {
            tried: "last octet of the message changed",
            ended: verify(&key, &flipped(&message, last, 0x01), &signature),
            expected: NOT_VALID,
        },
        Case {
            tried: "message without its last octet",
            ended: verify(&key, &message[..last], &signature),
            expected: NOT_VALID,
        },
        Case {
            tried: "message with one more octet",
            ended: verify(&key, &prefixed(&message, b"A"), &signature),
            expected: NOT_VALID,
        },
        Case {
            tried: "empty message",
            ended: verify(&key, b"", &signature),
            expected: NOT_VALID,
        },
    ]);
}

#[test]
fn another_signature_of_the_same_length_is_refused() {
    let key = rfc_key();
    let message = message();
    let signature = signature();
    assert_cases(&[
        Case {
            tried: "lowest bit of the first octet changed",
            ended: verify(&key, &message, &flipped(&signature, 0, 0x01)),
            expected: NOT_VALID,
        },
        Case {
            tried: "highest bit of an octet in the middle changed",
            ended: verify(&key, &message, &flipped(&signature, 128, 0x80)),
            expected: NOT_VALID,
        },
        Case {
            tried: "lowest bit of the last octet changed",
            ended: verify(&key, &message, &flipped(&signature, 255, 0x01)),
            expected: NOT_VALID,
        },
        Case {
            tried: "256 zero octets",
            ended: verify(&key, &message, &[0u8; 256]),
            expected: NOT_VALID,
        },
        Case {
            tried: "the number one in 256 octets",
            ended: verify(&key, &message, &prefixed(&[0u8; 255], &[1])),
            expected: NOT_VALID,
        },
        Case {
            tried: "the modulus itself",
            ended: verify(&key, &message, &bytes(RFC7515_A2_N)),
            expected: NOT_VALID,
        },
        Case {
            tried: "256 octets 0xff, a number above the modulus",
            ended: verify(&key, &message, &[0xffu8; 256]),
            expected: NOT_VALID,
        },
    ]);
}

#[test]
fn a_signature_of_another_length_is_refused() {
    let key = rfc_key();
    let message = message();
    let signature = signature();
    assert_cases(&[
        Case {
            tried: "empty signature",
            ended: verify(&key, &message, &[]),
            expected: NOT_VALID,
        },
        Case {
            tried: "signature without its first octet",
            ended: verify(&key, &message, &signature[1..]),
            expected: NOT_VALID,
        },
        Case {
            tried: "signature without its last octet",
            ended: verify(&key, &message, &signature[..255]),
            expected: NOT_VALID,
        },
        Case {
            tried: "signature with a zero octet in front",
            ended: verify(&key, &message, &prefixed(&[0], &signature)),
            expected: NOT_VALID,
        },
        Case {
            tried: "signature with a zero octet behind",
            ended: verify(&key, &message, &prefixed(&signature, &[0])),
            expected: NOT_VALID,
        },
        Case {
            tried: "a signature of 512 octets",
            ended: verify(&key, &message, &bytes(RS256_SIGNATURE_4096)),
            expected: NOT_VALID,
        },
        Case {
            tried: "1024 zero octets with the signature behind",
            ended: verify(&key, &message, &prefixed(&[0u8; 768], &signature)),
            expected: NOT_VALID,
        },
        Case {
            tried: "1025 octets",
            ended: verify(&key, &message, &prefixed(&[0u8; 769], &signature)),
            expected: TOO_LONG_TO_READ,
        },
        Case {
            tried: "65536 octets",
            ended: verify(&key, &message, &prefixed(&[0u8; 65280], &signature)),
            expected: TOO_LONG_TO_READ,
        },
    ]);
}

#[test]
fn the_signature_is_refused_under_another_key() {
    let message = message();
    let signature = signature();
    assert_cases(&[
        Case {
            tried: "another modulus of 2048 bits",
            ended: verify(
                &rs256(&bytes(RFC7516_A1_KEY.n), &bytes(E_65537)),
                &message,
                &signature,
            ),
            expected: NOT_VALID,
        },
        Case {
            tried: "the modulus of the RFC with the public exponent 3",
            ended: verify(&rs256(&bytes(RFC7515_A2_N), &[3]), &message, &signature),
            expected: NOT_VALID,
        },
        Case {
            tried: "the modulus of the RFC with the public exponent 2^33 - 1",
            ended: verify(
                &rs256(&bytes(RFC7515_A2_N), &[0x01, 0xff, 0xff, 0xff, 0xff]),
                &message,
                &signature,
            ),
            expected: NOT_VALID,
        },
        Case {
            tried: "a modulus of 4096 bits",
            ended: verify(
                &rs256(&bytes(RFC7520_5_2_KEY.n), &bytes(E_65537)),
                &message,
                &signature,
            ),
            expected: NOT_VALID,
        },
    ]);
}

#[test]
fn a_modulus_of_4096_bits_is_the_longest_accepted() {
    let message = message();
    let n_4096 = bytes(RFC7520_5_2_KEY.n);
    let e = bytes(E_65537);
    let signature_4096 = bytes(RS256_SIGNATURE_4096);
    assert_cases(&[
        Case {
            tried: "4096 bits, with the signature under that key",
            ended: verify(&rs256(&n_4096, &e), &message, &signature_4096),
            expected: ACCEPTED,
        },
        Case {
            tried: "4097 bits",
            ended: verify(
                &rs256(&prefixed(&[1], &n_4096), &e),
                &message,
                &prefixed(&[0], &signature_4096),
            ),
            expected: MODULUS_TOO_LARGE,
        },
        Case {
            tried: "8192 bits",
            ended: verify(
                &rs256(&prefixed(&n_4096, &n_4096), &e),
                &message,
                &prefixed(&signature_4096, &signature_4096),
            ),
            expected: MODULUS_TOO_LARGE,
        },
    ]);
}

#[test]
fn a_short_modulus() {
    let message = message();
    let e = bytes(E_65537);
    assert_cases(&[
        Case {
            tried: "512 bits, with the signature under that key",
            ended: verify(
                &rs256(&bytes(SHORT_512_N), &e),
                &message,
                &bytes(SHORT_512_SIGNATURE),
            ),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "1023 bits, with the signature under that key",
            ended: verify(
                &rs256(&bytes(SHORT_1023_N), &e),
                &message,
                &bytes(SHORT_1023_SIGNATURE),
            ),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "1024 bits, with the signature under that key",
            ended: verify(
                &rs256(&bytes(SHORT_1024_N), &e),
                &message,
                &bytes(SHORT_1024_SIGNATURE),
            ),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "512 bits, with the signature of the RFC",
            ended: verify(&rs256(&bytes(SHORT_512_N), &e), &message, &signature()),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "the modulus 65539, three octets",
            ended: verify(&rs256(&[0x01, 0x00, 0x03], &e), &message, &signature()),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "the modulus 65539, with a signature of three octets",
            ended: verify(&rs256(&[0x01, 0x00, 0x03], &e), &message, &[0, 0, 2]),
            expected: MODULUS_TOO_SMALL,
        },
    ]);
}

#[test]
fn a_modulus_that_is_not_one_is_refused() {
    let message = message();
    let signature = signature();
    let n = bytes(RFC7515_A2_N);
    let e = bytes(E_65537);
    assert_cases(&[
        Case {
            tried: "no modulus octets",
            ended: verify(&rs256(&[], &e), &message, &signature),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "the modulus zero in one octet",
            ended: verify(&rs256(&[0], &e), &message, &signature),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "the modulus zero in 256 octets",
            ended: verify(&rs256(&[0u8; 256], &e), &message, &signature),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "the modulus one",
            ended: verify(&rs256(&[1], &e), &message, &signature),
            expected: MODULUS_TOO_SMALL,
        },
        Case {
            tried: "the modulus of the RFC with its lowest bit cleared, an even number",
            ended: verify(&rs256(&flipped(&n, 255, 0x01), &e), &message, &signature),
            expected: INVALID_MODULUS,
        },
        Case {
            tried: "a modulus equal to the public exponent",
            ended: verify(&rs256(&e, &e), &message, &signature),
            expected: MODULUS_TOO_SMALL,
        },
    ]);
}

#[test]
fn a_public_exponent_that_is_not_one_is_refused() {
    let message = message();
    let signature = signature();
    let n = bytes(RFC7515_A2_N);
    assert_cases(&[
        Case {
            tried: "no exponent octets",
            ended: verify(&rs256(&n, &[]), &message, &signature),
            expected: INVALID_EXPONENT,
        },
        Case {
            tried: "the exponent 0",
            ended: verify(&rs256(&n, &[0]), &message, &signature),
            expected: INVALID_EXPONENT,
        },
        Case {
            tried: "the exponent 1",
            ended: verify(&rs256(&n, &[1]), &message, &signature),
            expected: EXPONENT_TOO_SMALL,
        },
        Case {
            tried: "the exponent 2",
            ended: verify(&rs256(&n, &[2]), &message, &signature),
            expected: INVALID_EXPONENT,
        },
        Case {
            tried: "the exponent 65536",
            ended: verify(&rs256(&n, &[1, 0, 0]), &message, &signature),
            expected: INVALID_EXPONENT,
        },
        Case {
            tried: "the exponent 2^33 + 1",
            ended: verify(&rs256(&n, &[2, 0, 0, 0, 1]), &message, &signature),
            expected: EXPONENT_TOO_LARGE,
        },
        Case {
            tried: "the exponent 2^64 + 1, nine octets",
            ended: verify(
                &rs256(&n, &[1, 0, 0, 0, 0, 0, 0, 0, 1]),
                &message,
                &signature,
            ),
            expected: EXPONENT_TOO_LARGE,
        },
        Case {
            tried: "the exponent 2^64, nine octets",
            ended: verify(
                &rs256(&n, &[1, 0, 0, 0, 0, 0, 0, 0, 0]),
                &message,
                &signature,
            ),
            expected: INVALID_EXPONENT,
        },
        Case {
            tried: "an exponent equal to the modulus",
            ended: verify(&rs256(&n, &n), &message, &signature),
            expected: INVALID_MODULUS,
        },
    ]);
}

#[test]
fn zero_octets_in_front_of_modulus_and_exponent_change_nothing() {
    let message = message();
    let signature = signature();
    let n = bytes(RFC7515_A2_N);
    let e = bytes(E_65537);
    assert_cases(&[
        Case {
            tried: "one zero octet in front of the modulus",
            ended: verify(&rs256(&prefixed(&[0], &n), &e), &message, &signature),
            expected: ACCEPTED,
        },
        Case {
            tried: "eight zero octets in front of the modulus",
            ended: verify(&rs256(&prefixed(&[0u8; 8], &n), &e), &message, &signature),
            expected: ACCEPTED,
        },
        Case {
            tried: "4096 zero octets in front of the modulus",
            ended: verify(
                &rs256(&prefixed(&[0u8; 4096], &n), &e),
                &message,
                &signature,
            ),
            expected: ACCEPTED,
        },
        Case {
            tried: "one zero octet in front of the exponent",
            ended: verify(&rs256(&n, &prefixed(&[0], &e)), &message, &signature),
            expected: ACCEPTED,
        },
        Case {
            tried: "sixteen zero octets in front of the exponent",
            ended: verify(&rs256(&n, &prefixed(&[0u8; 16], &e)), &message, &signature),
            expected: ACCEPTED,
        },
        Case {
            tried: "zero octets in front of both, and a changed message",
            ended: verify(
                &rs256(&prefixed(&[0], &n), &prefixed(&[0], &e)),
                b"another message",
                &signature,
            ),
            expected: NOT_VALID,
        },
    ]);
}
