// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `jwe::key_agreement::unwrap_rsa_oaep` with the encrypted keys of RFC 7516
//! Appendix A.1 and RFC 7520 section 5.2, what it answers for input that is
//! not such a key, and `wrap_rsa_oaep` followed by `unwrap_rsa_oaep`.
//!
//! The two functions take the key types of the `rsa` dependency. The tests
//! do not name those types: a key of `vectors.rs` is written as a PKCS #1
//! structure and read by the type the called function asks for.

use cave_auth::jwe::key_agreement::{unwrap_rsa_oaep, wrap_rsa_oaep};
use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};

use crate::vectors::{
    E_65537, RFC7515_A2_N, RFC7516_A1_CEK, RFC7516_A1_ENCRYPTED_KEY, RFC7516_A1_KEY,
    RFC7520_5_2_CEK, RFC7520_5_2_ENCRYPTED_KEY, RFC7520_5_2_KEY, RsaKey,
};
use crate::{ACCEPTED, Case, assert_cases, bytes, verdict};

/// `unwrap_rsa_oaep` does not return a key for this input.
const REFUSED: &str = r#"Rsa("decryption error")"#;
/// `wrap_rsa_oaep` does not encrypt a key of this length.
const TOO_LONG: &str = r#"Rsa("message too long")"#;

/// DER: a tag, the length of the content and the content.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if content.len() < 0x80 {
        out.push(content.len() as u8);
    } else {
        let length = content.len().to_be_bytes();
        let used = &length[length.iter().take_while(|octet| **octet == 0).count()..];
        out.push(0x80 | used.len() as u8);
        out.extend_from_slice(used);
    }
    out.extend_from_slice(content);
    out
}

/// DER `INTEGER` of a number given as hexadecimal text.
fn der_integer(hex_text: &str) -> Vec<u8> {
    let number = bytes(hex_text);
    let mut content = number[number.iter().take_while(|octet| **octet == 0).count()..].to_vec();
    if content.first().is_none_or(|octet| octet & 0x80 != 0) {
        content.insert(0, 0);
    }
    der(0x02, &content)
}

/// The private key of a key of `vectors.rs`: its `RSAPrivateKey` structure
/// (RFC 8017 A.1.2), read by the key type the caller asks for.
fn private_key<K: DecodeRsaPrivateKey>(key: &RsaKey) -> K {
    let fields = [
        "00", key.n, key.e, key.d, key.p, key.q, key.dp, key.dq, key.qi,
    ];
    let content: Vec<u8> = fields.iter().flat_map(|field| der_integer(field)).collect();
    K::from_pkcs1_der(&der(0x30, &content)).expect("an RSAPrivateKey structure")
}

/// The public key with modulus `n` and exponent `e`: its `RSAPublicKey`
/// structure (RFC 8017 A.1.1), read by the key type the caller asks for.
fn public_key<K: DecodeRsaPublicKey>(n: &str, e: &str) -> K {
    let content = [der_integer(n), der_integer(e)].concat();
    K::from_pkcs1_der(&der(0x30, &content)).expect("an RSAPublicKey structure")
}

/// `octets` with the bits of `mask` flipped in the octet at `index`.
fn flipped(octets: &[u8], index: usize, mask: u8) -> Vec<u8> {
    let mut out = octets.to_vec();
    out[index] ^= mask;
    out
}

#[test]
fn the_encrypted_key_of_rfc_7516_a_1_gives_its_cek() {
    let cek = unwrap_rsa_oaep(
        &private_key(&RFC7516_A1_KEY),
        &bytes(RFC7516_A1_ENCRYPTED_KEY),
    )
    .expect("the encrypted key of the RFC");
    assert_eq!(cek, bytes(RFC7516_A1_CEK));
}

#[test]
fn the_encrypted_key_of_rfc_7520_5_2_gives_its_cek() {
    let cek = unwrap_rsa_oaep(
        &private_key(&RFC7520_5_2_KEY),
        &bytes(RFC7520_5_2_ENCRYPTED_KEY),
    )
    .expect("the encrypted key of the RFC");
    assert_eq!(cek, bytes(RFC7520_5_2_CEK));
}

#[test]
fn a_refusal_is_an_rsa_error_with_this_text() {
    let error =
        unwrap_rsa_oaep(&private_key(&RFC7516_A1_KEY), &[]).expect_err("no encrypted key at all");
    assert_eq!(error.to_string(), "RSA key error: decryption error");
    let Err(error) = wrap_rsa_oaep(&public_key(RFC7516_A1_KEY.n, RFC7516_A1_KEY.e), &[0u8; 215])
    else {
        panic!("215 octets are one more than a modulus of 2048 bits takes");
    };
    assert_eq!(error.to_string(), "RSA key error: message too long");
}

#[test]
fn a_changed_encrypted_key_is_refused() {
    let key = private_key(&RFC7516_A1_KEY);
    let encrypted = bytes(RFC7516_A1_ENCRYPTED_KEY);
    let unwrap = |input: &[u8]| verdict(unwrap_rsa_oaep(&key, input));
    assert_cases(&[
        Case {
            tried: "lowest bit of the first octet changed",
            ended: unwrap(&flipped(&encrypted, 0, 0x01)),
            expected: REFUSED,
        },
        Case {
            tried: "highest bit of an octet in the middle changed",
            ended: unwrap(&flipped(&encrypted, 128, 0x80)),
            expected: REFUSED,
        },
        Case {
            tried: "lowest bit of the last octet changed",
            ended: unwrap(&flipped(&encrypted, 255, 0x01)),
            expected: REFUSED,
        },
        Case {
            tried: "256 zero octets",
            ended: unwrap(&[0u8; 256]),
            expected: REFUSED,
        },
        Case {
            tried: "the number one in 256 octets",
            ended: unwrap(&[&[0u8; 255][..], &[1]].concat()),
            expected: REFUSED,
        },
        Case {
            tried: "the modulus itself",
            ended: unwrap(&bytes(RFC7516_A1_KEY.n)),
            expected: REFUSED,
        },
        Case {
            tried: "256 octets 0xff, a number above the modulus",
            ended: unwrap(&[0xffu8; 256]),
            expected: REFUSED,
        },
    ]);
}

#[test]
fn an_encrypted_key_of_another_length_is_refused() {
    let key = private_key(&RFC7516_A1_KEY);
    let encrypted = bytes(RFC7516_A1_ENCRYPTED_KEY);
    let unwrap = |input: &[u8]| verdict(unwrap_rsa_oaep(&key, input));
    assert_cases(&[
        Case {
            tried: "no octets",
            ended: unwrap(&[]),
            expected: REFUSED,
        },
        Case {
            tried: "one octet",
            ended: unwrap(&encrypted[..1]),
            expected: REFUSED,
        },
        Case {
            tried: "without the first octet",
            ended: unwrap(&encrypted[1..]),
            expected: REFUSED,
        },
        Case {
            tried: "without the last octet",
            ended: unwrap(&encrypted[..255]),
            expected: REFUSED,
        },
        Case {
            tried: "with a zero octet in front",
            ended: unwrap(&[&[0u8][..], &encrypted].concat()),
            expected: REFUSED,
        },
        Case {
            tried: "with a zero octet behind",
            ended: unwrap(&[&encrypted[..], &[0u8]].concat()),
            expected: REFUSED,
        },
        Case {
            tried: "twice in a row",
            ended: unwrap(&[&encrypted[..], &encrypted].concat()),
            expected: REFUSED,
        },
        Case {
            tried: "the encrypted key of RFC 7520, 512 octets",
            ended: unwrap(&bytes(RFC7520_5_2_ENCRYPTED_KEY)),
            expected: REFUSED,
        },
        Case {
            tried: "65536 zero octets",
            ended: unwrap(&vec![0u8; 65536]),
            expected: REFUSED,
        },
    ]);
}

#[test]
fn a_key_encrypted_to_another_recipient_is_refused() {
    // Encrypted to the key of RFC 7515 A.2, which has the same length.
    let other = wrap_rsa_oaep(&public_key(RFC7515_A2_N, E_65537), &bytes(RFC7516_A1_CEK))
        .expect("a key of 32 octets is encrypted");
    assert_eq!(other.encrypted_key.len(), 256);
    assert_eq!(
        verdict(unwrap_rsa_oaep(
            &private_key(&RFC7516_A1_KEY),
            &other.encrypted_key
        )),
        REFUSED
    );
}

#[test]
fn wrap_then_unwrap_gives_the_key_back() {
    let public = public_key(RFC7516_A1_KEY.n, RFC7516_A1_KEY.e);
    let private = private_key(&RFC7516_A1_KEY);
    // 214 octets are the most a modulus of 2048 bits takes with SHA-1:
    // 256 - 2 * 20 - 2.
    for length in [0usize, 1, 16, 32, 64, 214] {
        let cek: Vec<u8> = (0..length).map(|i| (i * 7 + 1) as u8).collect();
        let wrapped = wrap_rsa_oaep(&public, &cek).expect("a key of up to 214 octets is encrypted");
        assert_eq!(wrapped.encrypted_key.len(), 256, "{length}");
        assert!(wrapped.epk.is_none(), "{length}");
        let back = unwrap_rsa_oaep(&private, &wrapped.encrypted_key)
            .expect("what wrap_rsa_oaep returned is decrypted");
        assert_eq!(back, cek, "{length}");
    }
}

#[test]
fn wrap_gives_another_encrypted_key_each_time() {
    let public = public_key(RFC7516_A1_KEY.n, RFC7516_A1_KEY.e);
    let private = private_key(&RFC7516_A1_KEY);
    let cek = bytes(RFC7516_A1_CEK);
    let first = wrap_rsa_oaep(&public, &cek).expect("a key of 32 octets is encrypted");
    let second = wrap_rsa_oaep(&public, &cek).expect("a key of 32 octets is encrypted");
    assert_ne!(first.encrypted_key, second.encrypted_key);
    assert_ne!(first.encrypted_key, bytes(RFC7516_A1_ENCRYPTED_KEY));
    for wrapped in [first, second] {
        let back = unwrap_rsa_oaep(&private, &wrapped.encrypted_key)
            .expect("what wrap_rsa_oaep returned is decrypted");
        assert_eq!(back, cek);
    }
}

#[test]
fn wrap_refuses_a_key_that_is_too_long_for_the_modulus() {
    let public_2048 = public_key(RFC7516_A1_KEY.n, RFC7516_A1_KEY.e);
    let public_4096 = public_key(RFC7520_5_2_KEY.n, RFC7520_5_2_KEY.e);
    assert_cases(&[
        Case {
            tried: "2048 bits, 214 octets",
            ended: verdict(wrap_rsa_oaep(&public_2048, &[0u8; 214])),
            expected: ACCEPTED,
        },
        Case {
            tried: "2048 bits, 215 octets",
            ended: verdict(wrap_rsa_oaep(&public_2048, &[0u8; 215])),
            expected: TOO_LONG,
        },
        Case {
            tried: "2048 bits, 256 octets",
            ended: verdict(wrap_rsa_oaep(&public_2048, &[0u8; 256])),
            expected: TOO_LONG,
        },
        Case {
            tried: "4096 bits, 470 octets",
            ended: verdict(wrap_rsa_oaep(&public_4096, &[0u8; 470])),
            expected: ACCEPTED,
        },
        Case {
            tried: "4096 bits, 471 octets",
            ended: verdict(wrap_rsa_oaep(&public_4096, &[0u8; 471])),
            expected: TOO_LONG,
        },
    ]);
}

#[test]
fn wrap_then_unwrap_with_a_modulus_of_4096_bits() {
    let cek = bytes(RFC7520_5_2_CEK);
    let wrapped = wrap_rsa_oaep(&public_key(RFC7520_5_2_KEY.n, RFC7520_5_2_KEY.e), &cek)
        .expect("a key of 32 octets is encrypted");
    assert_eq!(wrapped.encrypted_key.len(), 512);
    assert!(wrapped.epk.is_none());
    let back = unwrap_rsa_oaep(&private_key(&RFC7520_5_2_KEY), &wrapped.encrypted_key)
        .expect("what wrap_rsa_oaep returned is decrypted");
    assert_eq!(back, cek);
}
