// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `webauthn::cose::verify` with an EdDSA key, driven through the public
//! API with fixed values. (The other place where this crate checks Ed25519
//! signatures, the proof of a credential, has `credential_proof_pins.rs`.)
//!
//! The keys, messages and signatures are TEST 1, TEST 2 and TEST 3 of
//! RFC 8032 section 7.1 (https://www.rfc-editor.org/rfc/rfc8032), copied
//! from the RFC text; `beyond_order` was computed for these tests, how is
//! stated there.
//!
//! `webauthn::authentication` and `webauthn::attestation::packed` hand the
//! error of `verify` to their callers unchanged, so the verdicts below are
//! the ones a relying party sees. Each test states what the crate does with
//! one fixed input: what it accepts, what it refuses and with which error.
//! A change in any of these, for example after an update of the
//! `ed25519-dalek` dependency, shows up as a failing test.

use cave_auth::webauthn::cose::{self, CoseKey};

/// One test of RFC 8032 section 7.1, as hexadecimal text.
struct Vector {
    /// PUBLIC KEY.
    public: &'static str,
    /// MESSAGE.
    message: &'static str,
    /// SIGNATURE.
    signature: &'static str,
    /// The signature with the group order L added to its second half:
    /// the first half as it is, then S + L as 32 octets, least significant
    /// first, where L = 2^252 + 27742317777372353535851937790883648493
    /// (RFC 8032 section 5.1). Section 5.1.7 has the verifier refuse a
    /// second half that is not below L.
    beyond_order: &'static str,
}

const TEST_1: Vector = Vector {
    public: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    message: "",
    signature: "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    beyond_order: "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                   4c8c7872aa064e049dbb3013fbf29380d25bf5f0595bbe24655141438e7a101b",
};

const TEST_2: Vector = Vector {
    public: "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
    message: "72",
    signature: "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
                085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    beyond_order: "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
                   f52db7415978abc61b2c2eb6aeebfca0387b2eaeb4302aeeb00d291612bb0c10",
};

const TEST_3: Vector = Vector {
    public: "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
    message: "af82",
    signature: "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
    beyond_order: "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                   05d391b0a77904e98404ef037747a56e4a7c15e9716ed28dc027beceea1ec41a",
};

const VECTORS: [&Vector; 3] = [&TEST_1, &TEST_2, &TEST_3];

/// 32 octets that are not the encoding of a point: y = 2 has no x on the
/// curve (RFC 8032 section 5.1.3).
const NOT_A_POINT: &str = "0200000000000000000000000000000000000000000000000000000000000000";

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";

/// The octets of a hexadecimal constant.
fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("hexadecimal text")
}

/// The key is a point, the signature is not the one of message and key.
const NOT_VALID: &str =
    r#"Signature("EdDSA verify: signature error: Verification equation was not satisfied")"#;
/// The second half of the signature is not below the group order.
const NOT_BELOW_ORDER: &str =
    r#"Signature("EdDSA verify: signature error: Cannot use scalar with high-bit set")"#;
/// The signature is not 64 octets long.
const NOT_64_OCTETS: &str = r#"Signature("EdDSA sig wrong length")"#;
/// The public key is 32 octets that are not the encoding of a point.
const KEY_NOT_A_POINT: &str =
    r#"Signature("EdDSA vk: signature error: Cannot decompress Edwards point")"#;

/// How `cose::verify` ends for the EdDSA key `public`, as text:
/// [`ACCEPTED`], or the error with its variant and its message as `Debug`
/// prints them.
fn check(public: &str, message: &[u8], signature: &[u8]) -> String {
    let key = CoseKey::EdDsa {
        x: bytes(public).try_into().expect("32 octets"),
    };
    match cose::verify(&key, message, signature) {
        Ok(()) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn the_signatures_of_rfc_8032_are_accepted() {
    for vector in VECTORS {
        assert_eq!(
            check(
                vector.public,
                &bytes(vector.message),
                &bytes(vector.signature)
            ),
            ACCEPTED
        );
    }
}

#[test]
fn a_signature_of_another_message_is_refused() {
    for vector in VECTORS {
        let mut other = bytes(vector.message);
        other.push(0x00);
        assert_eq!(
            check(vector.public, &other, &bytes(vector.signature)),
            NOT_VALID
        );
    }
}

#[test]
fn a_signature_under_another_key_is_refused() {
    for (signed, checked) in [(&TEST_2, &TEST_3), (&TEST_3, &TEST_2)] {
        assert_eq!(
            check(
                checked.public,
                &bytes(signed.message),
                &bytes(signed.signature)
            ),
            NOT_VALID
        );
    }
}

#[test]
fn a_signature_with_one_bit_changed_is_refused() {
    for vector in VECTORS {
        // One bit in each half: the first octet of R, the first octet
        // of S.
        for at in [0, 32] {
            let mut changed = bytes(vector.signature);
            changed[at] ^= 0x01;
            assert_eq!(
                check(vector.public, &bytes(vector.message), &changed),
                NOT_VALID,
                "octet {at}"
            );
        }
    }
}

#[test]
fn a_second_half_that_is_not_below_the_group_order_is_refused() {
    for vector in VECTORS {
        assert_eq!(
            check(
                vector.public,
                &bytes(vector.message),
                &bytes(vector.beyond_order)
            ),
            NOT_BELOW_ORDER
        );
    }
}

#[test]
fn a_signature_that_is_not_64_octets_is_refused() {
    let signature = bytes(TEST_2.signature);
    let mut longer = signature.clone();
    longer.push(0x00);
    for other in [&signature[..63], &longer[..], &[][..]] {
        assert_eq!(
            check(TEST_2.public, &bytes(TEST_2.message), other),
            NOT_64_OCTETS,
            "{} octets",
            other.len()
        );
    }
}

#[test]
fn a_public_key_that_is_not_a_point_is_refused() {
    assert_eq!(
        check(
            NOT_A_POINT,
            &bytes(TEST_2.message),
            &bytes(TEST_2.signature)
        ),
        KEY_NOT_A_POINT
    );
}
