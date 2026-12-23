// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! P-256 key pairs: new ones from the random source of the operating system,
//! signatures as ES256 has them (RFC 7518, section 3.4), and the two forms of
//! the public key, PKIX DER and the coordinates of a JWK.

use crate::error::{IdentityError, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_FIXED, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair,
    KeyPair, UnparsedPublicKey, VerificationAlgorithm,
};
use sha2::{Digest, Sha256};

/// RFC 5480: a SubjectPublicKeyInfo for a P-256 key up to the coordinates, of
/// which there are two with [`COORDINATE`] bytes each.
const PKIX_START: [u8; 27] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04,
];
const COORDINATE: usize = 32;

/// A new private key as PKCS#8.
pub(crate) fn generate() -> Result<Vec<u8>> {
    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .map(|key| key.as_ref().to_vec())
        .map_err(|_| IdentityError::Internal("no new key: no random bytes".into()))
}

fn pair(private_key: &[u8]) -> Result<EcdsaKeyPair> {
    let random = SystemRandom::new();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, private_key, &random)
        .map_err(|_| IdentityError::Internal("the private key is not a P-256 key".into()))
}

/// The public half of a private key, as PKIX DER.
pub(crate) fn public_key(private_key: &[u8]) -> Result<Vec<u8>> {
    let pair = pair(private_key)?;
    // The first byte of a point says that both coordinates follow, and is the
    // last one of `PKIX_START`.
    Ok([&PKIX_START, &pair.public_key().as_ref()[1..]].concat())
}

pub(crate) fn sign(private_key: &[u8], text: &[u8]) -> Result<Vec<u8>> {
    pair(private_key)?
        .sign(&SystemRandom::new(), text)
        .map(|signature| signature.as_ref().to_vec())
        .map_err(|_| IdentityError::Internal("no signature: no random bytes".into()))
}

/// Whether `signature` is one of `text` by the owner of `public_key`.
pub(crate) fn verify(public_key: &[u8], text: &[u8], signature: &[u8]) -> bool {
    is_signature(&ECDSA_P256_SHA256_FIXED, public_key, text, signature)
}

/// The same with a signature as certificates have it, in DER.
pub(crate) fn verify_der(public_key: &[u8], text: &[u8], signature: &[u8]) -> bool {
    is_signature(&ECDSA_P256_SHA256_ASN1, public_key, text, signature)
}

fn is_signature(
    form: &'static dyn VerificationAlgorithm,
    public_key: &[u8],
    text: &[u8],
    signature: &[u8],
) -> bool {
    // The point begins with the last byte of the frame.
    let point = public_key.get(PKIX_START.len() - 1..);
    public_key.starts_with(&PKIX_START)
        && point.is_some_and(|point| {
            UnparsedPublicKey::new(form, point)
                .verify(text, signature)
                .is_ok()
        })
}

/// The coordinates of a public key. `None` if it is not a P-256 key.
pub(crate) fn coordinates(public_key: &[u8]) -> Option<(&[u8], &[u8])> {
    let both = public_key.strip_prefix(&PKIX_START)?;
    (both.len() == 2 * COORDINATE).then(|| both.split_at(COORDINATE))
}

/// The name of a key (RFC 7638): the hash of its required members, in the order
/// of the alphabet and without blanks.
pub(crate) fn thumbprint(public_key: &[u8]) -> Option<String> {
    let (x, y) = coordinates(public_key)?;
    let (x, y) = (B64URL.encode(x), B64URL.encode(y));
    let members = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    Some(B64URL.encode(Sha256::digest(members)))
}

/// The public key with these coordinates. `None` if they do not have the
/// length of P-256.
pub(crate) fn from_coordinates(x: &[u8], y: &[u8]) -> Option<Vec<u8>> {
    let fits = x.len() == COORDINATE && y.len() == COORDINATE;
    fits.then(|| [&PKIX_START, x, y].concat())
}
