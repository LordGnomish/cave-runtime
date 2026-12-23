// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The Ed25519 half of the `ml-dsa-65` signatures of `cosign`, driven
//! through the public API with fixed values.
//!
//! The keys, messages and signatures are TEST 2 and TEST 3 of RFC 8032
//! section 7.1 (https://www.rfc-editor.org/rfc/rfc8032), copied from the
//! RFC text. `cosign::sign` hands its payload to
//! `cave_certs::pqc::HybridKeyPair::dual_sign` as it is, and Ed25519 signing
//! has no random input (RFC 8032 section 5.1.6): the classical half of the
//! composite signature has to be exactly the signature the RFC prints.
//!
//! So each test states what the crate does with one fixed input: what it
//! signs, what it accepts, what it refuses and with which error. A change
//! in any of these, for example after an update of the `ed25519-dalek`
//! dependency, shows up as a failing test.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_artifacts::cosign::{self, KeyPair, PublicKeyHandle, Signature};
use cave_certs::pqc::{CONTAINER_VERSION, HybridKeyPair, split_composite};
use ed25519_dalek::SigningKey;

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
    /// first, where L = 2^252 + 27742317777372353535851937790883648493
    /// (RFC 8032 section 5.1). Section 5.1.7 has the verifier refuse a
    /// second half that is not below L.
    beyond_order: &'static str,
}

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

const VECTORS: [&Vector; 2] = [&TEST_2, &TEST_3];

/// 32 octets that are not the encoding of a point: y = 2 has no x on the
/// curve (RFC 8032 section 5.1.3).
const NOT_A_POINT: &str = "0200000000000000000000000000000000000000000000000000000000000000";

/// The key identifier and the seed of the post-quantum half. They are the
/// same in every test: the tests are about the other half.
const KEY_ID: &str = "pins";
const PQC_SEED: [u8; 32] = [7; 32];

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";
/// The Ed25519 half is not the signature of payload and key.
const CLASSICAL_INVALID: &str = "PqcCompositeFailed(ClassicalInvalid)";
/// The public key is not 32 octets long.
const NOT_32_OCTETS: &str = r#"MalformedKey("classical pubkey != 32 bytes")"#;
/// The public key is 32 octets that are not the encoding of a point.
const KEY_NOT_A_POINT: &str = r#"MalformedKey("signature error: Cannot decompress Edwards point")"#;

/// The octets of a hexadecimal constant.
fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("hexadecimal text")
}

/// The signing key whose Ed25519 half is the secret key of `vector`.
fn key_pair(vector: &Vector) -> KeyPair {
    let secret: [u8; 32] = bytes(vector.secret).try_into().expect("32 octets");
    KeyPair::MlDsa65 {
        id: KEY_ID.to_string(),
        hybrid: HybridKeyPair {
            key_id: KEY_ID.to_string(),
            classical: SigningKey::from_bytes(&secret),
            pqc_key_seed: PQC_SEED,
        },
    }
}

/// The public-key handle of [`key_pair`], with `classical` in the place of
/// the Ed25519 public key.
fn handle_with(vector: &Vector, classical: &[u8]) -> PublicKeyHandle {
    match key_pair(vector).public_handle().expect("a handle") {
        PublicKeyHandle::MlDsa65 {
            id,
            pqc_public_b64,
            expected_pqc_len,
            ..
        } => PublicKeyHandle::MlDsa65 {
            id,
            classical_b64: STANDARD.encode(classical),
            pqc_public_b64,
            expected_pqc_len,
        },
        other => panic!("not an ml-dsa-65 handle: {other:?}"),
    }
}

/// The composite signature `cosign::sign` returns for `payload`, decoded.
fn composite(vector: &Vector, payload: &[u8]) -> Vec<u8> {
    match cosign::sign(&key_pair(vector), payload).expect("a signature") {
        Signature::MlDsa65 { composite_b64, .. } => {
            STANDARD.decode(composite_b64).expect("base64 text")
        }
        other => panic!("not an ml-dsa-65 signature: {other:?}"),
    }
}

/// The signature of `payload`, with `classical` in the place of its Ed25519
/// half.
fn signature_with(vector: &Vector, payload: &[u8], classical: &[u8]) -> Signature {
    let (_, post_quantum) = split_composite(&composite(vector, payload)).expect("a composite");
    let mut out = vec![CONTAINER_VERSION];
    for half in [classical, &post_quantum[..]] {
        let length = u32::try_from(half.len()).expect("a short half");
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(half);
    }
    Signature::MlDsa65 {
        key_id: KEY_ID.to_string(),
        composite_b64: STANDARD.encode(out),
    }
}

/// How `cosign::verify` ends, as text: [`ACCEPTED`], or the error with its
/// variant and its message as `Debug` prints them.
fn verdict(key: &PublicKeyHandle, payload: &[u8], signature: &Signature) -> String {
    match cosign::verify(key, payload, signature) {
        Ok(()) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn the_handle_carries_the_public_key_rfc_8032_prints() {
    for vector in VECTORS {
        match key_pair(vector).public_handle().expect("a handle") {
            PublicKeyHandle::MlDsa65 { classical_b64, .. } => {
                assert_eq!(classical_b64, STANDARD.encode(bytes(vector.public)));
            }
            other => panic!("not an ml-dsa-65 handle: {other:?}"),
        }
    }
}

#[test]
fn the_classical_half_of_a_signature_is_the_signature_rfc_8032_prints() {
    for vector in VECTORS {
        let composite = composite(vector, &bytes(vector.message));
        let (classical, _) = split_composite(&composite).expect("a composite");
        assert_eq!(classical, bytes(vector.signature));
    }
}

#[test]
fn verify_accepts_the_signatures_of_rfc_8032() {
    for vector in VECTORS {
        let payload = bytes(vector.message);
        let key = handle_with(vector, &bytes(vector.public));
        let signature = signature_with(vector, &payload, &bytes(vector.signature));
        assert_eq!(verdict(&key, &payload, &signature), ACCEPTED);
        // And the signature as `cosign::sign` returns it, with the handle
        // as `public_handle` returns it.
        let key = key_pair(vector).public_handle().expect("a handle");
        let signature = cosign::sign(&key_pair(vector), &payload).expect("a signature");
        assert_eq!(verdict(&key, &payload, &signature), ACCEPTED);
    }
}

#[test]
fn verify_refuses_a_signature_under_another_key() {
    // The signature of TEST 2 with the public key of TEST 3, and the other
    // way round.
    for (signed, checked) in [(&TEST_2, &TEST_3), (&TEST_3, &TEST_2)] {
        let payload = bytes(signed.message);
        let key = handle_with(signed, &bytes(checked.public));
        let signature = signature_with(signed, &payload, &bytes(signed.signature));
        assert_eq!(verdict(&key, &payload, &signature), CLASSICAL_INVALID);
    }
}

#[test]
fn verify_refuses_a_signature_with_one_bit_changed() {
    for vector in VECTORS {
        let payload = bytes(vector.message);
        let key = handle_with(vector, &bytes(vector.public));
        // One bit in each half: the first octet of R, the first octet of S.
        for at in [0, 32] {
            let mut changed = bytes(vector.signature);
            changed[at] ^= 0x01;
            let signature = signature_with(vector, &payload, &changed);
            assert_eq!(
                verdict(&key, &payload, &signature),
                CLASSICAL_INVALID,
                "octet {at}"
            );
        }
    }
}

#[test]
fn verify_refuses_a_second_half_that_is_not_below_the_group_order() {
    for vector in VECTORS {
        let payload = bytes(vector.message);
        let key = handle_with(vector, &bytes(vector.public));
        let signature = signature_with(vector, &payload, &bytes(vector.beyond_order));
        assert_eq!(verdict(&key, &payload, &signature), CLASSICAL_INVALID);
    }
}

#[test]
fn verify_refuses_a_public_key_that_is_not_32_octets() {
    let payload = bytes(TEST_2.message);
    let signature = signature_with(&TEST_2, &payload, &bytes(TEST_2.signature));
    let public = bytes(TEST_2.public);
    let mut longer = public.clone();
    longer.push(0x00);
    for other in [&public[..31], &longer[..], &[][..]] {
        let key = handle_with(&TEST_2, other);
        assert_eq!(
            verdict(&key, &payload, &signature),
            NOT_32_OCTETS,
            "{} octets",
            other.len()
        );
    }
}

#[test]
fn verify_refuses_a_public_key_that_is_not_a_point() {
    let payload = bytes(TEST_2.message);
    let signature = signature_with(&TEST_2, &payload, &bytes(TEST_2.signature));
    let key = handle_with(&TEST_2, &bytes(NOT_A_POINT));
    assert_eq!(verdict(&key, &payload, &signature), KEY_NOT_A_POINT);
}
