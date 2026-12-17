// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The Ed25519 keys and signatures of `signature`, driven through the
//! public API with fixed values.
//!
//! The keys are the ones of TEST 1, TEST 2 and TEST 3 of RFC 8032 section
//! 7.1 (https://www.rfc-editor.org/rfc/rfc8032), copied from the RFC text.
//! `Keypair::sign` signs the SHA-256 digest of its payload and not the
//! payload, so the signatures below are not the ones the RFC prints: they
//! were computed for these tests, how is stated at `Signed`. Ed25519
//! signing has no random input (RFC 8032 section 5.1.6), so a key and a
//! payload give one signature.
//!
//! So each test states what the crate does with one fixed input: the
//! signature it produces, what it accepts, what it refuses and with which
//! error. A change in any of these, for example after an update of the
//! `ed25519-dalek` dependency, shows up as a failing test.

use cave_sign::models::KeyAlgorithm;
use cave_sign::signature::{Keypair, sha256_digest, verify};

/// A key pair of RFC 8032 section 7.1 as hexadecimal text: SECRET KEY and
/// PUBLIC KEY.
struct Key {
    secret: &'static str,
    public: &'static str,
}

const TEST_1: Key = Key {
    secret: "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    public: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
};

const TEST_2: Key = Key {
    secret: "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
    public: "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
};

const TEST_3: Key = Key {
    secret: "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
    public: "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
};

/// The payload of every test, and its SHA-256 digest.
const PAYLOAD: &[u8] = b"cave-sign signs the SHA-256 digest of this payload";
const PAYLOAD_DIGEST: &str = "85d1d6cb34bc397fe0a7721004ba1adfd68a03dd70f8dc7a0c6ec4adac658fde";

/// The Ed25519 signature of [`PAYLOAD_DIGEST`] under one key.
///
/// The values were computed with the signing algorithm as RFC 8032 section
/// 6 writes it out in Python, run on the 32 octets of the digest as the
/// message. That program reproduces the three signatures of section 7.1
/// from their keys and messages.
struct Signed {
    key: &'static Key,
    signature: &'static str,
    /// The signature with the group order L added to its second half:
    /// the first half as it is, then S + L as 32 octets, least significant
    /// first, where L = 2^252 + 27742317777372353535851937790883648493
    /// (RFC 8032 section 5.1). Section 5.1.7 has the verifier refuse a
    /// second half that is not below L.
    beyond_order: &'static str,
}

const SIGNED: [Signed; 2] = [
    Signed {
        key: &TEST_1,
        signature: "a835299da80fdb15218c2cccfb6caec88fba6d6e37ad179fce8fc6d977889227\
                    f1f66405e313ed815cfeeaf307503a5aaf492095da2aaf4aaa4315a674b9de0e",
        beyond_order: "a835299da80fdb15218c2cccfb6caec88fba6d6e37ad179fce8fc6d977889227\
                       deca5a62fd76ffd9329be296e649196faf492095da2aaf4aaa4315a674b9de1e",
    },
    Signed {
        key: &TEST_3,
        signature: "e0100361eb4e6e02e940ebad85343b7ca41b34371582e50723fc14e6fe0cacec\
                    d42f66e93a70f19d9e4c14743f9c523ff436f65af5f82c77ce9eb581122d6f06",
        beyond_order: "e0100361eb4e6e02e940ebad85343b7ca41b34371582e50723fc14e6fe0cacec\
                       c1035c4655d303f674e90b171e963154f436f65af5f82c77ce9eb581122d6f16",
    },
];

/// 32 octets that are not the encoding of a point: y = 2 has no x on the
/// curve (RFC 8032 section 5.1.3).
const NOT_A_POINT: &str = "0200000000000000000000000000000000000000000000000000000000000000";

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";
/// The signature is not the one of payload and key.
const MISMATCH: &str = r#"Verify("ed25519 signature mismatch")"#;
/// The signature is not 64 octets long.
const NOT_64_OCTETS: &str = r#"InvalidSignature("ed25519 sig must be 64 bytes")"#;
/// The public key is not 32 octets long.
const NOT_32_OCTETS: &str = r#"Key("ed25519 pk wrong length")"#;
/// The public key is 32 octets that are not the encoding of a point.
const KEY_NOT_A_POINT: &str =
    r#"Key("ed25519 vk parse: signature error: Cannot decompress Edwards point")"#;

/// The octets of a hexadecimal constant.
fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("hexadecimal text")
}

fn keypair(key: &Key) -> Keypair {
    let secret: [u8; 32] = bytes(key.secret).try_into().expect("32 octets");
    Keypair::from_seed(KeyAlgorithm::Ed25519, &secret).expect("any 32 octets are a secret key")
}

/// How `verify` ends for an Ed25519 key, as text: [`ACCEPTED`], or the
/// error with its variant and its message as `Debug` prints them.
fn verdict(public_key: &[u8], payload: &[u8], signature: &[u8]) -> String {
    match verify(KeyAlgorithm::Ed25519, public_key, payload, signature) {
        Ok(()) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn the_public_key_of_a_secret_key_is_the_one_rfc_8032_prints() {
    for key in [&TEST_1, &TEST_2, &TEST_3] {
        assert_eq!(keypair(key).public_key_bytes(), bytes(key.public));
    }
}

#[test]
fn the_signature_of_a_payload_is_the_ed25519_signature_of_its_sha_256_digest() {
    assert_eq!(sha256_digest(PAYLOAD), bytes(PAYLOAD_DIGEST));
    for signed in &SIGNED {
        let signature = keypair(signed.key).sign(PAYLOAD).expect("a signature");
        assert_eq!(signature, bytes(signed.signature));
    }
}

#[test]
fn verify_accepts_the_signature_of_the_payload() {
    for signed in &SIGNED {
        assert_eq!(
            verdict(&bytes(signed.key.public), PAYLOAD, &bytes(signed.signature)),
            ACCEPTED
        );
    }
}

#[test]
fn verify_refuses_the_signature_for_another_payload() {
    for signed in &SIGNED {
        let public = bytes(signed.key.public);
        let signature = bytes(signed.signature);
        let mut longer = PAYLOAD.to_vec();
        longer.push(b'.');
        assert_eq!(verdict(&public, &longer, &signature), MISMATCH);
        // The digest in the place of the payload: it is the payload that is
        // hashed, whatever it is.
        assert_eq!(
            verdict(&public, &bytes(PAYLOAD_DIGEST), &signature),
            MISMATCH
        );
    }
}

#[test]
fn verify_refuses_the_signature_under_another_key() {
    for signed in &SIGNED {
        assert_eq!(
            verdict(&bytes(TEST_2.public), PAYLOAD, &bytes(signed.signature)),
            MISMATCH
        );
    }
}

#[test]
fn verify_refuses_a_signature_with_one_bit_changed() {
    for signed in &SIGNED {
        // One bit in each half: the first octet of R, the first octet of S.
        for at in [0, 32] {
            let mut changed = bytes(signed.signature);
            changed[at] ^= 0x01;
            assert_eq!(
                verdict(&bytes(signed.key.public), PAYLOAD, &changed),
                MISMATCH,
                "octet {at}"
            );
        }
    }
}

#[test]
fn verify_refuses_a_second_half_that_is_not_below_the_group_order() {
    for signed in &SIGNED {
        assert_eq!(
            verdict(
                &bytes(signed.key.public),
                PAYLOAD,
                &bytes(signed.beyond_order)
            ),
            MISMATCH
        );
    }
}

#[test]
fn verify_refuses_a_signature_that_is_not_64_octets() {
    let public = bytes(TEST_1.public);
    let signature = bytes(SIGNED[0].signature);
    let mut longer = signature.clone();
    longer.push(0x00);
    for other in [&signature[..63], &longer[..], &[][..]] {
        assert_eq!(
            verdict(&public, PAYLOAD, other),
            NOT_64_OCTETS,
            "{} octets",
            other.len()
        );
    }
}

#[test]
fn verify_refuses_a_public_key_that_is_not_32_octets() {
    let public = bytes(TEST_1.public);
    let signature = bytes(SIGNED[0].signature);
    let mut longer = public.clone();
    longer.push(0x00);
    for other in [&public[..31], &longer[..], &[][..]] {
        assert_eq!(
            verdict(other, PAYLOAD, &signature),
            NOT_32_OCTETS,
            "{} octets",
            other.len()
        );
    }
}

#[test]
fn verify_refuses_a_public_key_that_is_not_a_point() {
    let signature = bytes(SIGNED[0].signature);
    assert_eq!(
        verdict(&bytes(NOT_A_POINT), PAYLOAD, &signature),
        KEY_NOT_A_POINT
    );
}
