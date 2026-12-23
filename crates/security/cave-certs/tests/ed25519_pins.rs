// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The Ed25519 half of the composite signatures of `pqc`, driven through
//! the public API with fixed values.
//!
//! The keys, messages and signatures are TEST 1, TEST 2 and TEST 3 of
//! RFC 8032 section 7.1 (https://www.rfc-editor.org/rfc/rfc8032), copied
//! from the RFC text. Ed25519 signing has no random input (RFC 8032 section
//! 5.1.6), so a key and a message give one signature, and
//! `HybridKeyPair::dual_sign` has to produce exactly the one the RFC
//! prints. The signatures `verify_dual` has to refuse are made from the
//! same values; `BEYOND_ORDER` was computed for these tests, how is stated
//! there.
//!
//! So each test states what the crate does with one fixed input. A change
//! in any of these, for example after an update of the `ed25519-dalek`
//! dependency, shows up as a failing test.

use cave_certs::pqc::{CONTAINER_VERSION, HybridKeyPair, PqcError, split_composite, verify_dual};
use ed25519_dalek::{SigningKey, VerifyingKey};

/// One test of RFC 8032 section 7.1, as hexadecimal text.
struct Vector {
    /// SECRET KEY.
    secret: &'static str,
    /// PUBLIC KEY.
    public: &'static str,
    /// MESSAGE.
    message: &'static str,
    /// SIGNATURE.
    signature: &'static str,
    /// The signature with the group order L added to its second half:
    /// the first half as it is, then S + L as 32 octets, least significant
    /// first, where S is the second half read the same way and
    /// L = 2^252 + 27742317777372353535851937790883648493 (RFC 8032
    /// section 5.1). S + L and S are the same multiple of the base point,
    /// so the equation of section 5.1.7 holds for both; the section has
    /// the verifier refuse a second half that is not below L.
    beyond_order: &'static str,
}

const TEST_1: Vector = Vector {
    secret: "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    public: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    message: "",
    signature: "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    beyond_order: "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                   4c8c7872aa064e049dbb3013fbf29380d25bf5f0595bbe24655141438e7a101b",
};

const TEST_2: Vector = Vector {
    secret: "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
    public: "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
    message: "72",
    signature: "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
                085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    beyond_order: "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
                   f52db7415978abc61b2c2eb6aeebfca0387b2eaeb4302aeeb00d291612bb0c10",
};

const TEST_3: Vector = Vector {
    secret: "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
    public: "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
    message: "af82",
    signature: "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
    beyond_order: "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                   05d391b0a77904e98404ef037747a56e4a7c15e9716ed28dc027beceea1ec41a",
};

const VECTORS: [&Vector; 3] = [&TEST_1, &TEST_2, &TEST_3];

/// The key identifier and the seed of the post-quantum half. They are the
/// same in every test: the tests are about the other half.
const KEY_ID: &str = "pins";
const PQC_SEED: [u8; 32] = [7; 32];

/// The octets of a hexadecimal constant.
fn bytes(hex_text: &str) -> Vec<u8> {
    (0..hex_text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex_text[at..at + 2], 16).expect("hexadecimal text"))
        .collect()
}

/// The key pair whose Ed25519 half is the secret key of `vector`.
fn key_pair(vector: &Vector) -> HybridKeyPair {
    let secret: [u8; 32] = bytes(vector.secret).try_into().expect("32 octets");
    HybridKeyPair {
        key_id: KEY_ID.to_string(),
        classical: SigningKey::from_bytes(&secret),
        pqc_key_seed: PQC_SEED,
    }
}

/// The public key of `vector`.
fn public_key(vector: &Vector) -> VerifyingKey {
    let public: [u8; 32] = bytes(vector.public).try_into().expect("32 octets");
    VerifyingKey::from_bytes(&public).expect("the public keys of RFC 8032 are points")
}

/// The composite signature of `message` under the key pair of `vector`,
/// with `classical` in the place of its Ed25519 half.
fn composite_with(vector: &Vector, message: &[u8], classical: &[u8]) -> Vec<u8> {
    let composite = key_pair(vector).dual_sign(message);
    let (_, post_quantum) = split_composite(&composite).expect("a composite signature");
    let mut out = vec![CONTAINER_VERSION];
    for half in [classical, &post_quantum[..]] {
        let length = u32::try_from(half.len()).expect("a short half");
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(half);
    }
    out
}

/// What `verify_dual` answers for `classical` as the Ed25519 half of a
/// composite signature of `message`, with the public key of `vector`.
fn verdict(vector: &Vector, message: &[u8], classical: &[u8]) -> Result<(), PqcError> {
    let composite = composite_with(vector, message, classical);
    let post_quantum = key_pair(vector).pqc_public_key();
    verify_dual(
        &composite,
        message,
        &public_key(vector),
        &post_quantum,
        KEY_ID,
    )
}

#[test]
fn the_public_key_of_a_secret_key_is_the_one_rfc_8032_prints() {
    for vector in VECTORS {
        assert_eq!(
            key_pair(vector).classical_public_key().to_bytes().to_vec(),
            bytes(vector.public)
        );
    }
}

#[test]
fn the_classical_half_of_a_composite_signature_is_the_signature_rfc_8032_prints() {
    for vector in VECTORS {
        let composite = key_pair(vector).dual_sign(&bytes(vector.message));
        let (classical, _) = split_composite(&composite).expect("a composite signature");
        assert_eq!(classical, bytes(vector.signature));
    }
}

#[test]
fn verify_dual_accepts_the_signatures_of_rfc_8032() {
    for vector in VECTORS {
        let message = bytes(vector.message);
        assert_eq!(verdict(vector, &message, &bytes(vector.signature)), Ok(()));
        // And the composite signature as `dual_sign` returns it.
        let composite = key_pair(vector).dual_sign(&message);
        assert_eq!(
            verify_dual(
                &composite,
                &message,
                &public_key(vector),
                &key_pair(vector).pqc_public_key(),
                KEY_ID
            ),
            Ok(())
        );
    }
}

#[test]
fn verify_dual_refuses_a_signature_of_another_message() {
    for vector in VECTORS {
        let mut other = bytes(vector.message);
        other.push(0x00);
        assert_eq!(
            verdict(vector, &other, &bytes(vector.signature)),
            Err(PqcError::ClassicalInvalid)
        );
    }
}

#[test]
fn verify_dual_refuses_a_signature_under_another_key() {
    // The signature of TEST 2 with the public key of TEST 3, and the other
    // way round.
    for (signed, checked) in [(&TEST_2, &TEST_3), (&TEST_3, &TEST_2)] {
        let message = bytes(signed.message);
        assert_eq!(
            verdict(checked, &message, &bytes(signed.signature)),
            Err(PqcError::ClassicalInvalid)
        );
    }
}

#[test]
fn verify_dual_refuses_a_signature_with_one_bit_changed() {
    for vector in VECTORS {
        let message = bytes(vector.message);
        // One bit in each half: the first octet of R, the first octet of S.
        for at in [0, 32] {
            let mut changed = bytes(vector.signature);
            changed[at] ^= 0x01;
            assert_eq!(
                verdict(vector, &message, &changed),
                Err(PqcError::ClassicalInvalid),
                "octet {at}"
            );
        }
    }
}

#[test]
fn verify_dual_refuses_a_second_half_that_is_not_below_the_group_order() {
    for vector in VECTORS {
        let message = bytes(vector.message);
        assert_eq!(
            verdict(vector, &message, &bytes(vector.beyond_order)),
            Err(PqcError::ClassicalInvalid)
        );
    }
}

#[test]
fn verify_dual_refuses_a_classical_half_that_is_not_64_octets() {
    for vector in VECTORS {
        let message = bytes(vector.message);
        let signature = bytes(vector.signature);
        let mut longer = signature.clone();
        longer.push(0x00);
        for half in [&signature[..63], &longer[..], &[][..]] {
            assert_eq!(
                verdict(vector, &message, half),
                Err(PqcError::ClassicalInvalid),
                "{} octets",
                half.len()
            );
        }
    }
}
