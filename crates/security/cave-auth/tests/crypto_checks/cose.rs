// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! COSE keys and Ed25519 signatures.

use cave_auth::oid4vc::vc::model::{CredentialSubject, VerifiableCredential};
use cave_auth::oid4vc::vc::proof::{sign_credential, verify_credential};
use cave_auth::webauthn::cose::{CoseKey, check, parse, verify};
use ciborium::value::Value;
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use jsonwebtoken::{Algorithm, Header};

use crate::{b64, signature_of_nothing, small_order_keys};

fn cbor(value: &Value) -> Vec<u8> {
    let mut octets = Vec::new();
    ciborium::into_writer(value, &mut octets).expect("CBOR");
    octets
}

fn entry(key: i64, value: Value) -> (Value, Value) {
    (Value::Integer(key.into()), value)
}

fn int(value: i64) -> Value {
    Value::Integer(value.into())
}

#[test]
fn an_ed25519_key_of_small_order_verifies_nothing() {
    for x in small_order_keys() {
        let key = CoseKey::EdDsa { x };
        for message in [&b"one message"[..], b"another message", b""] {
            assert!(verify(&key, message, &signature_of_nothing()).is_err());
        }
        assert!(check(&key).is_err());
    }
}

#[test]
fn a_public_key_of_small_order_is_no_key_of_a_key_set() {
    let set = |x: &[u8; 32]| {
        serde_json::from_value::<jsonwebtoken::jwk::JwkSet>(serde_json::json!({
            "keys": [{"kty": "OKP", "crv": "Ed25519", "x": b64(x)}]
        }))
        .expect("a key set")
    };
    let usable = |x: &[u8; 32]| {
        cave_auth::jwks::verification_keys(&set(x).keys, &Header::new(Algorithm::EdDSA)).len()
    };
    let key = SigningKey::from_bytes(&rand::random());
    assert_eq!(usable(key.verifying_key().as_bytes()), 1);
    for x in small_order_keys() {
        assert_eq!(usable(&x), 0);
    }
}

#[test]
fn an_ed25519_signature_with_a_half_of_small_order_is_refused() {
    // R of small order, and S = k * a: the equation holds, RFC 8032 keys
    // made honestly never give such a signature.
    use curve25519_dalek::scalar::{Scalar, clamp_integer};
    use sha2::{Digest, Sha512};

    let secret: [u8; 32] = rand::random();
    let key = SigningKey::from_bytes(&secret);
    let public = key.verifying_key().to_bytes();
    let mut r = [0u8; 32];
    r[0] = 1;
    let message = b"message";
    let hash = Sha512::new()
        .chain_update(r)
        .chain_update(public)
        .chain_update(message)
        .finalize();
    let k = Scalar::from_bytes_mod_order_wide(&hash.into());
    let lower: [u8; 32] = Sha512::digest(secret)[..32].try_into().expect("32 octets");
    let s = k * Scalar::from_bytes_mod_order(clamp_integer(lower));
    let mut signature = [0u8; 64];
    signature[..32].copy_from_slice(&r);
    signature[32..].copy_from_slice(s.as_bytes());

    let cose = CoseKey::EdDsa { x: public };
    assert!(verify(&cose, message, &signature).is_err());
    assert!(verify(&cose, message, &key.sign(message).to_bytes()).is_ok());
}

#[test]
fn a_cose_key_holds_a_key() {
    // Not a point of the curve; and an RSA modulus of 1024 bits, which
    // RFC 8812 section 2 does not allow.
    let off_curve = CoseKey::Es256 {
        x: [1; 32],
        y: [1; 32],
    };
    let short = CoseKey::Rs256 {
        n: vec![0xff; 128],
        e: vec![1, 0, 1],
    };
    let even_exponent = CoseKey::Rs256 {
        n: vec![0xff; 256],
        e: vec![2],
    };
    let long_enough = CoseKey::Rs256 {
        n: vec![0xff; 256],
        e: vec![1, 0, 1],
    };
    for key in [off_curve, short, even_exponent] {
        assert!(check(&key).is_err(), "{key:?}");
    }
    assert!(check(&long_enough).is_ok());
}

#[test]
fn a_cose_key_is_one_map_with_each_label_once() {
    let x = SigningKey::from_bytes(&rand::random())
        .verifying_key()
        .to_bytes();
    let fields = vec![
        entry(1, int(1)),
        entry(3, int(-8)),
        entry(-1, int(6)),
        entry(-2, Value::Bytes(x.to_vec())),
    ];
    let good = cbor(&Value::Map(fields.clone()));
    assert!(parse(&good).is_ok());

    let twice = [fields, vec![entry(-2, Value::Bytes(vec![0; 32]))]].concat();
    assert!(parse(&cbor(&Value::Map(twice))).is_err());
    assert!(parse(&[good, vec![0]].concat()).is_err());
}

fn credential() -> VerifiableCredential {
    VerifiableCredential::new(
        "did:example:issuer",
        CredentialSubject::new().with_id("did:example:subject"),
    )
}

fn signed(credential: VerifiableCredential, key: &SigningKey) -> VerifiableCredential {
    sign_credential(
        credential,
        key,
        "did:example:issuer#key-1",
        chrono::Utc::now(),
    )
    .expect("a signed credential")
}

#[test]
fn a_credential_is_checked_for_its_time_and_purpose() {
    let key = SigningKey::from_bytes(&rand::random());
    let public = key.verifying_key();
    let at = |days: i64| Some((chrono::Utc::now() + chrono::Duration::days(days)).to_rfc3339());
    let verdict = |from: Option<String>, until: Option<String>| {
        let mut credential = credential();
        credential.valid_from = from;
        credential.valid_until = until;
        verify_credential(&signed(credential, &key), &public).is_ok()
    };
    assert!(verdict(None, None));
    assert!(verdict(at(-1), at(1)));
    assert!(!verdict(at(1), None));
    assert!(!verdict(None, at(-1)));
    assert!(!verdict(Some("yesterday".into()), None));
    assert!(!verdict(None, Some("tomorrow".into())));

    // The proof options are signed, so this is a check for what a signer
    // may have made for another purpose.
    let mut other = signed(credential(), &key);
    other.proof.as_mut().expect("a proof").proof_purpose = "authentication".into();
    let error = verify_credential(&other, &public).expect_err("another purpose");
    assert!(error.to_string().contains("purpose"), "{error}");
}

#[test]
fn a_credential_names_the_issuer_that_signed_it() {
    // The key of the proof has to be one of the issuer.
    let key = SigningKey::from_bytes(&rand::random());
    let other = sign_credential(
        credential(),
        &key,
        "did:example:somebody#key-1",
        chrono::Utc::now(),
    )
    .expect("a signed credential");
    assert!(verify_credential(&other, &key.verifying_key()).is_err());
}

#[test]
fn a_credential_is_not_verified_with_a_key_of_small_order() {
    let mut credential = signed(credential(), &SigningKey::from_bytes(&rand::random()));
    credential.proof.as_mut().expect("a proof").proof_value =
        format!("u{}", b64(signature_of_nothing()));
    for x in small_order_keys() {
        let key = VerifyingKey::from_bytes(&x).expect("a point");
        assert!(verify_credential(&credential, &key).is_err());
    }
}
