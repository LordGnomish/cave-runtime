// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Checks of keys and signatures below the token formats:
//!
//! * `dpop`: the proof of RFC 9449, section 4.3.
//! * `jwe`: headers, keys and the decryption of RFC 7516 and RFC 7518.
//! * `cose`: COSE keys of authenticators and Ed25519 (RFC 8032, RFC 8812,
//!   RFC 9053).
//! * `hybrid`: the signature of `keycloak::pqc`.
//!
//! Keys are generated when a test asks for them.

mod cose;
mod dpop;
mod hybrid;
mod jwe;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub fn b64(octets: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(octets)
}

/// The public keys of Ed25519 that have a small order (RFC 7748 section 6
/// and RFC 8032 section 5.1): the identity and the point of order two.
pub fn small_order_keys() -> [[u8; 32]; 2] {
    let mut identity = [0u8; 32];
    identity[0] = 1;
    let mut order_two = [0xffu8; 32];
    order_two[0] = 0xec;
    order_two[31] = 0x7f;
    [identity, order_two]
}

/// A signature with `R` the identity and `S` zero.
pub fn signature_of_nothing() -> [u8; 64] {
    let mut signature = [0u8; 64];
    signature[0] = 1;
    signature
}
