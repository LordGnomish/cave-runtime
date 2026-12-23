// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Decryption of a token in the compact serialization (RFC 7516 section
//! 5.2).

use thiserror::Error;
use zeroize::Zeroizing;

use super::content_encryption;
use super::header::KeyAgreementAlg;
use super::key_agreement::{unwrap_ecdh_es_a256kw, unwrap_rsa_oaep};
use super::serialize::{JweError, compact_decode};

/// The key of the receiver, for the one algorithm it is used with (RFC 7517
/// section 4.4).
pub enum DecryptionKey<'k> {
    RsaOaep(&'k rsa::PrivateKey),
    EcdhEsA256Kw(&'k p256::SecretKey),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DecryptError {
    #[error(transparent)]
    Format(#[from] JweError),
    #[error("the token has another algorithm than the key")]
    Algorithm,
    /// Everything that depends on the content of the token reads the same
    /// (RFC 7516 section 11.5).
    #[error("the token cannot be decrypted")]
    Decryption,
}

/// Decrypts `token` with `key` and returns its content.
///
/// The header is authenticated in the form it was sent in, with parameters
/// this crate does not know. A content key that cannot be unwrapped is
/// replaced by a random one, so that the work that follows is the same.
pub fn decrypt_compact(
    token: &str,
    key: &DecryptionKey<'_>,
) -> Result<Zeroizing<Vec<u8>>, DecryptError> {
    let jwe = compact_decode(token)?;
    let enc = jwe.header.enc;
    let unwrapped = match (key, jwe.header.alg) {
        (DecryptionKey::RsaOaep(key), KeyAgreementAlg::RsaOaep) => {
            unwrap_rsa_oaep(key, &jwe.encrypted_key).ok()
        }
        (DecryptionKey::EcdhEsA256Kw(key), KeyAgreementAlg::EcdhEsA256Kw) => jwe
            .header
            .epk
            .as_ref()
            .and_then(|epk| unwrap_ecdh_es_a256kw(key, epk, &jwe.encrypted_key).ok()),
        _ => return Err(DecryptError::Algorithm),
    };
    let mut content_key = Zeroizing::new(vec![0u8; enc.cek_len()]);
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut content_key);
    if let Some(unwrapped) = unwrapped.map(Zeroizing::new) {
        if unwrapped.len() == content_key.len() {
            content_key = unwrapped;
        }
    }

    // `compact_decode` has found five parts.
    let header = token.split('.').next().unwrap_or_default();
    content_encryption::decrypt(
        enc,
        &content_key,
        &jwe.iv,
        header.as_bytes(),
        &jwe.ciphertext,
        &jwe.auth_tag,
    )
    .map(Zeroizing::new)
    .map_err(|_| DecryptError::Decryption)
}
