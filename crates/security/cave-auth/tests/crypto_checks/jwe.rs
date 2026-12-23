// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Encrypted tokens: what is read, and `jwe::decrypt_compact`.

use cave_auth::jwe::content_encryption::{self, ContentEncAlg};
use cave_auth::jwe::header::{EphemeralPublicKey, JweHeader, KeyAgreementAlg};
use cave_auth::jwe::key_agreement::{
    unwrap_ecdh_es_a256kw, unwrap_rsa_oaep, wrap_ecdh_es_a256kw, wrap_rsa_oaep,
};
use cave_auth::jwe::serialize::{aad_for, json_decode};
use cave_auth::jwe::{DecryptionKey, JweCompact, compact_decode, compact_encode, decrypt_compact};
use p256::elliptic_curve::Generate as _;
use serde_json::{Value, json};

use crate::b64;

const PLAINTEXT: &[u8] = b"the content";

fn rsa_key(bits: usize) -> rsa::PrivateKey {
    rsa::PrivateKey::new(&mut getrandom::SysRng, bits).expect("an RSA key")
}

/// A token with `header`, whose content key is `cek` as `encrypted_key`.
fn token(mut header: JweHeader, cek: &[u8], wrapped: cave_auth::jwe::WrappedKey) -> String {
    header.epk = wrapped.epk;
    let iv = vec![7; header.enc.iv_len()];
    let (ciphertext, auth_tag) =
        content_encryption::encrypt(header.enc, cek, &iv, &aad_for(&header), PLAINTEXT)
            .expect("encrypted");
    compact_encode(&JweCompact {
        header,
        encrypted_key: wrapped.encrypted_key,
        iv,
        ciphertext,
        auth_tag,
    })
}

fn ec_token(key: &p256::SecretKey, enc: ContentEncAlg) -> String {
    let cek = [9; 32];
    let wrapped = wrap_ecdh_es_a256kw(&key.public_key(), &cek).expect("wrapped");
    token(
        JweHeader::new(KeyAgreementAlg::EcdhEsA256Kw, enc),
        &cek,
        wrapped,
    )
}

fn changed(token: &str, part: usize) -> String {
    let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
    let first = if parts[part].starts_with('A') {
        "B"
    } else {
        "A"
    };
    parts[part].replace_range(..1, first);
    parts.join(".")
}

#[test]
fn a_token_is_decrypted_with_its_key() {
    let ec = p256::SecretKey::generate();
    let rsa = rsa_key(2048);
    for enc in [ContentEncAlg::A256Gcm, ContentEncAlg::A128CbcHs256] {
        let encrypted = ec_token(&ec, enc);
        let content = decrypt_compact(&encrypted, &DecryptionKey::EcdhEsA256Kw(&ec));
        assert_eq!(content.expect("the content").as_slice(), PLAINTEXT);

        let cek = [9; 32];
        let wrapped = wrap_rsa_oaep(&rsa.to_public_key(), &cek).expect("wrapped");
        let encrypted = token(JweHeader::new(KeyAgreementAlg::RsaOaep, enc), &cek, wrapped);
        let content = decrypt_compact(&encrypted, &DecryptionKey::RsaOaep(&rsa));
        assert_eq!(content.expect("the content").as_slice(), PLAINTEXT);
    }
}

#[test]
fn every_failure_after_the_header_reads_the_same() {
    // RFC 7516 section 11.5.
    let ec = p256::SecretKey::generate();
    let rsa = rsa_key(2048);
    let cek = [9; 32];
    let wrapped = wrap_rsa_oaep(&rsa.to_public_key(), &cek).expect("wrapped");
    let for_rsa = token(
        JweHeader::new(KeyAgreementAlg::RsaOaep, ContentEncAlg::A256Gcm),
        &cek,
        wrapped,
    );
    let for_ec = ec_token(&ec, ContentEncAlg::A128CbcHs256);
    let mut texts = Vec::new();
    for part in 1..5 {
        for (token, key) in [
            (&for_rsa, DecryptionKey::RsaOaep(&rsa)),
            (&for_ec, DecryptionKey::EcdhEsA256Kw(&ec)),
        ] {
            let error = decrypt_compact(&changed(token, part), &key).expect_err("changed");
            texts.push(error.to_string());
        }
    }
    let other = p256::SecretKey::generate();
    let error = decrypt_compact(&for_ec, &DecryptionKey::EcdhEsA256Kw(&other));
    texts.push(error.expect_err("another key").to_string());
    texts.dedup();
    assert_eq!(texts.len(), 1, "{texts:?}");
}

#[test]
fn the_algorithm_is_the_one_of_the_key() {
    let ec = p256::SecretKey::generate();
    let token = ec_token(&ec, ContentEncAlg::A256Gcm);
    let rsa = rsa_key(2048);
    assert!(decrypt_compact(&token, &DecryptionKey::RsaOaep(&rsa)).is_err());
}

#[test]
fn the_header_is_authenticated_as_it_was_sent() {
    // An unknown parameter, and another order than the one of `to_json`.
    let ec = p256::SecretKey::generate();
    let cek = [9; 32];
    let wrapped = wrap_ecdh_es_a256kw(&ec.public_key(), &cek).expect("wrapped");
    let build = |extra: Value| {
        let mut header = json!({
            "x-note": "text", "enc": "A256GCM", "epk": wrapped.epk, "alg": "ECDH-ES+A256KW",
        });
        for (name, value) in extra.as_object().expect("an object") {
            header[name] = value.clone();
        }
        let aad = b64(header.to_string());
        let (ciphertext, tag) = content_encryption::encrypt(
            ContentEncAlg::A256Gcm,
            &cek,
            &[7; 12],
            aad.as_bytes(),
            PLAINTEXT,
        )
        .expect("encrypted");
        let parts = [
            aad,
            b64(&wrapped.encrypted_key),
            b64([7; 12]),
            b64(ciphertext),
            b64(tag),
        ];
        decrypt_compact(&parts.join("."), &DecryptionKey::EcdhEsA256Kw(&ec)).is_ok()
    };
    assert!(build(json!({})));
    // Parameters that change how a token is read are not supported.
    assert!(!build(json!({"crit": ["x-note"]})));
    assert!(!build(json!({"zip": "DEF"})));
    assert!(!build(json!({"apu": "QWxpY2U"})));
    assert!(!build(json!({"apv": "Qm9i"})));
}

#[test]
fn a_header_with_parameters_that_are_not_supported_is_not_read() {
    for extra in [
        json!({"crit": ["exp"]}),
        json!({"crit": []}),
        json!({"zip": "DEF"}),
        json!({"apu": "QWxpY2U"}),
        json!({"apv": "Qm9i"}),
    ] {
        let mut header = json!({"alg": "RSA-OAEP", "enc": "A256GCM"});
        for (name, value) in extra.as_object().expect("an object") {
            header[name] = value.clone();
        }
        assert!(JweHeader::from_json(header.to_string().as_bytes()).is_err());
        let compact = format!("{}.AA.AA.AA.AA", b64(header.to_string()));
        assert!(compact_decode(&compact).is_err(), "{extra}");
    }
}

#[test]
fn a_json_token_with_members_that_are_not_supported_is_not_read() {
    // RFC 7516 section 7.2: these take part in the decryption.
    let protected = b64(r#"{"alg":"RSA-OAEP","enc":"A256GCM"}"#);
    let plain = json!({
        "protected": protected, "encrypted_key": "AA", "iv": "AA", "ciphertext": "AA", "tag": "AA",
    });
    assert!(json_decode(&plain.to_string()).is_ok());
    for name in ["aad", "header", "unprotected", "recipients"] {
        let mut other = plain.clone();
        other[name] = json!("AA");
        assert!(json_decode(&other.to_string()).is_err(), "{name}");
    }
}

#[test]
fn the_ephemeral_key_says_which_curve_it_is_on() {
    let key = p256::SecretKey::generate();
    let wrapped = wrap_ecdh_es_a256kw(&key.public_key(), &[9; 32]).expect("wrapped");
    let epk = wrapped.epk.expect("an ephemeral key");
    let unwrap =
        |epk: &EphemeralPublicKey| unwrap_ecdh_es_a256kw(&key, epk, &wrapped.encrypted_key).is_ok();
    assert!(unwrap(&epk));
    for crv in ["P-384", "P-521", "X25519", "p-256", ""] {
        let mut other = epk.clone();
        other.crv = crv.into();
        assert!(!unwrap(&other), "{crv}");
    }
    for kty in ["OKP", "RSA", "ec", ""] {
        let mut other = epk.clone();
        other.kty = kty.into();
        assert!(!unwrap(&other), "{kty}");
    }
}

#[test]
fn an_rsa_key_for_encryption_has_2048_bits_or_more() {
    // RFC 7518 section 4.3.
    let key = rsa_key(1024);
    let public = key.to_public_key();
    assert!(wrap_rsa_oaep(&public, &[9; 32]).is_err());
    let encrypted = public
        .oaep_encrypt::<sha1::Sha1>(&[9; 32])
        .expect("encrypted");
    assert!(unwrap_rsa_oaep(&key, &encrypted).is_err());
}
