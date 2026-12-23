// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! AES-256-GCM and the random bytes for its keys and nonces, for the envelopes
//! in [`crate::kms`], [`crate::kms_v2`] and [`crate::kms_chain`].

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

pub(crate) const KEY_LEN: usize = 32;
pub(crate) const NONCE_LEN: usize = 12;
pub(crate) const TAG_LEN: usize = 16;

/// Bytes from the random source of the operating system. None if it has none.
pub(crate) fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

fn cipher(key: &[u8; KEY_LEN]) -> LessSafeKey {
    let key = UnboundKey::new(&AES_256_GCM, key);
    LessSafeKey::new(key.expect("AES-256 has a key of 32 bytes"))
}

/// The ciphertext and its tag. A key and a nonce are used together once.
pub(crate) fn seal(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    plaintext: &[u8],
    aad: &[u8],
) -> Vec<u8> {
    let mut sealed = plaintext.to_vec();
    let nonce = Nonce::assume_unique_for_key(*nonce);
    cipher(key)
        .seal_in_place_append_tag(nonce, Aad::from(aad), &mut sealed)
        .expect("a value is shorter than 64 GiB");
    sealed
}

/// The plaintext, if this is what [`seal`] has made of it with the same key,
/// nonce and `aad`.
pub(crate) fn open(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    sealed: &[u8],
    aad: &[u8],
) -> Option<Vec<u8>> {
    let mut plaintext = sealed.to_vec();
    let nonce = Nonce::assume_unique_for_key(*nonce);
    let length = cipher(key)
        .open_in_place(nonce, Aad::from(aad), &mut plaintext)
        .ok()?
        .len();
    plaintext.truncate(length);
    Some(plaintext)
}

/// A random nonce and what [`seal`] makes with it.
pub(crate) fn seal_with_nonce(
    key: &[u8; KEY_LEN],
    plaintext: &[u8],
    aad: &[u8],
) -> Option<Vec<u8>> {
    let nonce = random()?;
    Some([&nonce[..], &seal(key, &nonce, plaintext, aad)].concat())
}

/// The plaintext of what [`seal_with_nonce`] has made.
pub(crate) fn open_with_nonce(key: &[u8; KEY_LEN], sealed: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    let (nonce, sealed) = sealed.split_first_chunk()?;
    open(key, nonce, sealed, aad)
}
