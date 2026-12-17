// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The proof of a credential (`oid4vc::vc::proof::sign_credential` and
//! `verify_credential`), driven through the public API with fixed values.
//!
//! The key pairs are the ones of TEST 2 and TEST 3 of RFC 8032 section 7.1
//! (https://www.rfc-editor.org/rfc/rfc8032), copied from the RFC text.
//! Ed25519 signing has no random input (RFC 8032 section 5.1.6), so a key
//! and a credential give one proof value. The proof values below were
//! computed for these tests; how is stated at `PROOF_VALUE`.
//!
//! A proof value is a Multibase value: one character that names an
//! alphabet, then the octets in that alphabet. This crate writes and reads
//! the header `u`. "Controlled Identifiers v1.0" (W3C,
//! https://www.w3.org/TR/cid-1.0/), section 2.4 "Multibase", states what it
//! stands for: "The base-64-url-no-pad alphabet is used to encode the
//! bytes. The base-alphabet consists of the following characters, in order:
//! ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_". That
//! is the alphabet of RFC 4648 section 5, with `-` and `_` where the
//! alphabet of section 4 has `+` and `/`, and without the padding `=`.
//!
//! So each test states what the crate does with one fixed input: what it
//! signs, what it accepts, what it refuses and with which error. A change
//! in any of these, for example after an update of the `ed25519-dalek`
//! dependency, shows up as a failing test.

use cave_auth::oid4vc::Oid4vcError;
use cave_auth::oid4vc::vc::model::{CredentialSubject, VerifiableCredential};
use cave_auth::oid4vc::vc::proof::{jcs_canonicalize, sign_credential, verify_credential};
use chrono::TimeZone as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde_json::json;

/// SECRET KEY and PUBLIC KEY of TEST 3 of RFC 8032 section 7.1: the key
/// pair of the issuer.
const ISSUER_SECRET: &str = "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7";
const ISSUER_PUBLIC: &str = "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025";

/// PUBLIC KEY of TEST 2: another key.
const OTHER_PUBLIC: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";

/// The credential of these tests without its proof, as `jcs_canonicalize`
/// writes it.
const CREDENTIAL: &str = concat!(
    r#"{"@context":["https://www.w3.org/ns/credentials/v2"],"#,
    r#""credentialSubject":{"age":30,"id":"did:example:alice","name":"Alice"},"#,
    r#""issuer":"did:example:issuer","#,
    r#""type":["VerifiableCredential","EmployeeCredential"]}"#,
);

/// The options of its proof, as `jcs_canonicalize` writes them.
const PROOF_OPTIONS: &str = concat!(
    r#"{"created":"2026-01-01T00:00:00Z","cryptosuite":"eddsa-rdfc-2022","#,
    r#""proofPurpose":"assertionMethod","type":"DataIntegrityProof","#,
    r#""verificationMethod":"did:example:issuer#key-1"}"#,
);

/// The proof value: `u`, then the Ed25519 signature of
/// SHA-256([`PROOF_OPTIONS`] then [`CREDENTIAL`]) under [`ISSUER_SECRET`] in
/// the base-64-url-no-pad alphabet.
///
/// The signature was computed with the signing algorithm as RFC 8032
/// section 6 writes it out in Python, run on the 32 octets of that digest
/// as the message. That program reproduces the three signatures of section
/// 7.1 from their keys and messages. The text has a `_` and a `-`: the two
/// characters in which the alphabet differs from the one with `+` and `/`.
const PROOF_VALUE: &str =
    "uKvDzUqNPp0XOIY3G2sJy2auw6oIDviY92_IUbhtQG3gFlbMPW8I03h0BOyB4kqAlWQ9Ye9NyYIOR7-duME11Ag";

/// The same signature with the group order L added to its second half: the
/// first half as it is, then S + L as 32 octets, least significant first,
/// where L = 2^252 + 27742317777372353535851937790883648493 (RFC 8032
/// section 5.1). Section 5.1.7 has the verifier refuse a second half that
/// is not below L.
const PROOF_VALUE_BEYOND_ORDER: &str =
    "uKvDzUqNPp0XOIY3G2sJy2auw6oIDviY92_IUbhtQG3jyaKlsdSVHNvSdMsNWjH86WQ9Ye9NyYIOR7-duME11Eg";

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";
/// The proof value is 64 octets that are not the signature of the
/// credential under the key.
const NOT_VALID: &str =
    r#"Signature("ed25519: signature error: Verification equation was not satisfied")"#;
/// The second half of the signature is not below the group order.
const NOT_BELOW_ORDER: &str =
    r#"Signature("ed25519: signature error: Cannot use scalar with high-bit set")"#;
/// The proof value is not 64 octets long.
const NOT_64_OCTETS: &str = r#"Signature("proofValue not 64 bytes")"#;
/// The proof value does not begin with the Multibase header `u`.
const NOT_MULTIBASE_U: &str =
    r#"Signature("proofValue must use multibase 'u' (base64url-no-pad)")"#;
/// How the verdict begins when the text after the `u` is not in the
/// base-64-url-no-pad alphabet; what follows is the wording of the `base64`
/// crate.
const NOT_IN_THE_ALPHABET: &str = r#"Signature("proofValue decode: "#;

/// The 32 octets of a hexadecimal constant.
fn octets_32(hex_text: &str) -> [u8; 32] {
    hex::decode(hex_text)
        .expect("hexadecimal text")
        .try_into()
        .expect("32 octets")
}

fn public_key(hex_text: &str) -> VerifyingKey {
    VerifyingKey::from_bytes(&octets_32(hex_text)).expect("the public keys of RFC 8032 are points")
}

fn credential() -> VerifiableCredential {
    let subject = CredentialSubject::new()
        .with_id("did:example:alice")
        .with_claim("name", json!("Alice"))
        .with_claim("age", json!(30));
    VerifiableCredential::new("did:example:issuer", subject).with_type("EmployeeCredential")
}

/// [`credential`] with its proof, signed with [`ISSUER_SECRET`].
fn signed() -> VerifiableCredential {
    let key = SigningKey::from_bytes(&octets_32(ISSUER_SECRET));
    let created = chrono::Utc
        .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
        .single()
        .expect("a date");
    sign_credential(credential(), &key, "did:example:issuer#key-1", created)
        .expect("a signed credential")
}

/// [`signed`] with `proof_value` in the place of its proof value.
fn signed_with(proof_value: &str) -> VerifiableCredential {
    let mut credential = signed();
    if let Some(proof) = credential.proof.as_mut() {
        proof.proof_value = proof_value.to_string();
    }
    credential
}

/// How `verify_credential` ends under the key `public`, as text:
/// [`ACCEPTED`], or the error with its variant and its message as `Debug`
/// prints them.
fn verdict(credential: &VerifiableCredential, public: &str) -> String {
    let result: Result<(), Oid4vcError> = verify_credential(credential, &public_key(public));
    match result {
        Ok(()) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn what_is_signed_is_the_canonical_form_of_the_credential_and_of_the_proof_options() {
    let value = serde_json::to_value(credential()).expect("JSON");
    let canonical = jcs_canonicalize(&value).expect("a canonical form");
    assert_eq!(String::from_utf8(canonical).expect("UTF-8"), CREDENTIAL);

    let proof = signed().proof.expect("a proof");
    let options = json!({
        "type": proof.proof_type,
        "cryptosuite": proof.cryptosuite,
        "created": proof.created,
        "proofPurpose": proof.proof_purpose,
        "verificationMethod": proof.verification_method,
    });
    let canonical = jcs_canonicalize(&options).expect("a canonical form");
    assert_eq!(String::from_utf8(canonical).expect("UTF-8"), PROOF_OPTIONS);
}

#[test]
fn the_proof_value_is_the_signature_in_the_alphabet_of_the_multibase_header_u() {
    let proof = signed().proof.expect("a proof");
    assert_eq!(proof.proof_value, PROOF_VALUE);
}

#[test]
fn the_proof_is_accepted_under_the_public_key_of_the_issuer() {
    assert_eq!(verdict(&signed(), ISSUER_PUBLIC), ACCEPTED);
    // And as a value that did not come from `sign_credential`.
    assert_eq!(verdict(&signed_with(PROOF_VALUE), ISSUER_PUBLIC), ACCEPTED);
}

#[test]
fn the_proof_is_refused_under_another_key() {
    assert_eq!(verdict(&signed(), OTHER_PUBLIC), NOT_VALID);
}

#[test]
fn the_proof_is_refused_for_a_credential_with_another_claim() {
    let mut changed = signed();
    changed.credential_subject = CredentialSubject::new()
        .with_id("did:example:alice")
        .with_claim("name", json!("Alice"))
        .with_claim("age", json!(31));
    assert_eq!(verdict(&changed, ISSUER_PUBLIC), NOT_VALID);
}

#[test]
fn a_second_half_that_is_not_below_the_group_order_is_refused() {
    assert_eq!(
        verdict(&signed_with(PROOF_VALUE_BEYOND_ORDER), ISSUER_PUBLIC),
        NOT_BELOW_ORDER
    );
}

#[test]
fn a_proof_value_that_is_not_64_octets_is_refused() {
    // Two characters less are 63 octets; `AA` more are 66; none are none.
    let shorter = &PROOF_VALUE[..PROOF_VALUE.len() - 2];
    let longer = format!("{PROOF_VALUE}AA");
    for other in [shorter, &longer[..], "u"] {
        assert_eq!(
            verdict(&signed_with(other), ISSUER_PUBLIC),
            NOT_64_OCTETS,
            "{other}"
        );
    }
}

#[test]
fn a_proof_value_in_the_alphabet_with_plus_and_slash_is_refused() {
    // The same 64 octets in the alphabet of RFC 4648 section 4.
    let other = PROOF_VALUE.replace('-', "+").replace('_', "/");
    assert_ne!(other, PROOF_VALUE);
    let answer = verdict(&signed_with(&other), ISSUER_PUBLIC);
    assert!(answer.starts_with(NOT_IN_THE_ALPHABET), "{answer}");
}

#[test]
fn a_proof_value_with_padding_is_refused() {
    let padded = format!("{PROOF_VALUE}==");
    let answer = verdict(&signed_with(&padded), ISSUER_PUBLIC);
    assert!(answer.starts_with(NOT_IN_THE_ALPHABET), "{answer}");
}

#[test]
fn a_proof_value_without_the_multibase_header_u_is_refused() {
    // `z` is the header of base-58-btc; no header at all; nothing at all.
    let base_58 = format!("z{}", &PROOF_VALUE[1..]);
    for other in [&base_58[..], &PROOF_VALUE[1..], ""] {
        assert_eq!(
            verdict(&signed_with(other), ISSUER_PUBLIC),
            NOT_MULTIBASE_U,
            "{other}"
        );
    }
}
