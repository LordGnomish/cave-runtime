// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `keycloak::pqc`: Ed25519 together with ML-DSA-65 (FIPS 204).

use cave_auth::keycloak::pqc::HybridKeypair;

fn pair() -> HybridKeypair {
    HybridKeypair::generate().expect("a key pair")
}

#[test]
fn both_signatures_have_to_be_valid() {
    let pair = pair();
    let signature = pair.sign(b"message").expect("a signature");
    assert!(pair.verify(b"message", &signature));
    for index in [0, 1000, 3308] {
        let mut changed = signature.clone();
        changed.mldsa_sig[index] ^= 1;
        assert!(!pair.verify(b"message", &changed), "{index}");
    }
    let mut changed = signature.clone();
    changed.ed25519_sig[0] ^= 1;
    assert!(!pair.verify(b"message", &changed));
    let mut short = signature.clone();
    short.mldsa_sig.pop();
    assert!(!pair.verify(b"message", &short));
}

#[test]
fn a_signature_does_not_depend_on_public_values_alone() {
    // The other half of the pair is what makes the signature.
    let (one, other) = (pair(), pair());
    let mut mixed = one.sign(b"message").expect("a signature");
    mixed.mldsa_sig = other.sign(b"message").expect("a signature").mldsa_sig;
    assert!(!one.verify(b"message", &mixed));
}

#[test]
fn a_signature_does_not_contain_the_private_key() {
    let pair = pair();
    let seed = &pair.ed25519_private[..32];
    for length in [0usize, 1, 7, 32, 100] {
        let message = vec![0x5a; length];
        let signature = pair.sign(&message).expect("a signature").mldsa_sig;
        // Nor under a mask that is the position of the octet.
        for start in 0..signature.len() - 32 {
            let window = &signature[start..start + 32];
            assert_ne!(window, seed);
            for shift in 0..=255u8 {
                let unmasked = window
                    .iter()
                    .enumerate()
                    .map(|(i, octet)| octet ^ (i as u8).wrapping_add(shift));
                assert!(!unmasked.eq(seed.iter().copied()));
                let twice = window
                    .iter()
                    .enumerate()
                    .map(|(i, octet)| octet ^ (i as u8).wrapping_add(shift) ^ (i as u8));
                assert!(!twice.eq(seed.iter().copied()));
            }
        }
    }
}

#[test]
fn the_keys_do_not_appear_in_debug_output() {
    let pair = pair();
    let text = format!("{pair:?}");
    assert!(!text.contains("private"), "{text}");
}
