// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! DER and PEM written out by hand, so that a test can also write what an
//! encoder would not: a length in the long form, a number with a zero octet
//! in front, a structure with one field too many.

use crate::bytes;
use crate::vectors::Curve;

pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const NULL: u8 = 0x05;
pub const OBJECT_IDENTIFIER: u8 = 0x06;
pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;
/// `[0]` and `[1]`, constructed.
pub const CONTEXT_0: u8 = 0xa0;
pub const CONTEXT_1: u8 = 0xa1;
/// `[0]` and `[1]`, primitive.
pub const CONTEXT_0_PRIMITIVE: u8 = 0x80;
pub const CONTEXT_1_PRIMITIVE: u8 = 0x81;

/// `id-ecPublicKey` (RFC 5480 section 2.1.1), the octets after tag and
/// length.
pub const EC_PUBLIC_KEY: &str = "2a8648ce3d0201";

/// A tag, the length of the content and the content.
pub fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = u16::try_from(content.len()).expect("fewer than 65536 octets");
    match length.to_be_bytes() {
        [0, low @ 0..=0x7f] => out.push(low),
        [0, low] => out.extend([0x81, low]),
        [high, low] => out.extend([0x82, high, low]),
    }
    out.extend_from_slice(content);
    out
}

/// `octets` without the zero octets in front.
fn without_zeros(octets: &[u8]) -> &[u8] {
    let zeros = octets.iter().take_while(|octet| **octet == 0).count();
    &octets[zeros..]
}

/// The content of the INTEGER of a number of zero or more: as few octets as
/// possible, with a zero octet in front if the first bit would be set
/// otherwise.
pub fn unsigned(number: &[u8]) -> Vec<u8> {
    let mut content = without_zeros(number).to_vec();
    if content.first().is_none_or(|octet| octet & 0x80 != 0) {
        content.insert(0, 0);
    }
    content
}

/// The INTEGER of a number of zero or more.
pub fn integer(number: &[u8]) -> Vec<u8> {
    der(INTEGER, &unsigned(number))
}

/// `ECDSA-Sig-Value` (RFC 3279 section 2.2.3): SEQUENCE { r, s }.
pub fn signature(r: &[u8], s: &[u8]) -> Vec<u8> {
    der(SEQUENCE, &[integer(r), integer(s)].concat())
}

/// `AlgorithmIdentifier` with the parameters given as they are.
pub fn algorithm(oid: &str, parameters: &[u8]) -> Vec<u8> {
    let oid = der(OBJECT_IDENTIFIER, &bytes(oid));
    der(SEQUENCE, &[&oid[..], parameters].concat())
}

/// The `AlgorithmIdentifier` of a key on a named curve (RFC 5480 section
/// 2.1.1): `id-ecPublicKey` and the object identifier of the curve.
pub fn named_curve(oid: &str) -> Vec<u8> {
    algorithm(EC_PUBLIC_KEY, &der(OBJECT_IDENTIFIER, &bytes(oid)))
}

/// `SubjectPublicKeyInfo` (RFC 5280 section 4.1) of a key given as octets.
pub fn spki(algorithm: &[u8], key: &[u8]) -> Vec<u8> {
    let key = der(BIT_STRING, &[&[0u8], key].concat());
    der(SEQUENCE, &[algorithm, &key].concat())
}

/// A point in the uncompressed form (SEC 1 section 2.3.3): 04, x, y.
pub fn uncompressed(x: &[u8], y: &[u8]) -> Vec<u8> {
    [&[0x04u8], x, y].concat()
}

/// A point in the compressed form: 02 if y is even and 03 if it is odd, x.
pub fn compressed(x: &[u8], y: &[u8]) -> Vec<u8> {
    let odd = y.last().expect("a coordinate") & 1;
    [&[0x02 | odd], x].concat()
}

/// `ECPrivateKey` (RFC 5915 section 3) with the fields after the private
/// key given as they are.
pub fn ec_private_key(version: u8, private: &[u8], fields: &[u8]) -> Vec<u8> {
    let version = der(INTEGER, &[version]);
    let private = der(OCTET_STRING, private);
    der(SEQUENCE, &[&version[..], &private, fields].concat())
}

/// The field `publicKey` of `ECPrivateKey`.
pub fn public_key_field(point: &[u8]) -> Vec<u8> {
    der(CONTEXT_1, &der(BIT_STRING, &[&[0u8], point].concat()))
}

/// The field `parameters` of `ECPrivateKey`, naming a curve.
pub fn parameters_field(oid: &str) -> Vec<u8> {
    der(CONTEXT_0, &der(OBJECT_IDENTIFIER, &bytes(oid)))
}

/// `PrivateKeyInfo` (RFC 5208 section 5) with the fields after the private
/// key given as they are.
pub fn private_key_info(version: u8, algorithm: &[u8], key: &[u8], fields: &[u8]) -> Vec<u8> {
    let version = der(INTEGER, &[version]);
    let key = der(OCTET_STRING, key);
    der(SEQUENCE, &[&version[..], algorithm, &key, fields].concat())
}

/// The field `attributes` of `PrivateKeyInfo`: one attribute, the key usage
/// (2.5.29.15) "digitalSignature" (RFC 5280 section 4.2.1.3).
pub fn attributes_field() -> Vec<u8> {
    let value = der(SET, &der(BIT_STRING, &[0x07, 0x80]));
    let attribute = [der(OBJECT_IDENTIFIER, &[0x55, 0x1d, 0x0f]), value].concat();
    der(CONTEXT_0, &der(SEQUENCE, &attribute))
}

/// The field `publicKey` of `OneAsymmetricKey` (RFC 5958 section 2), which
/// is `PrivateKeyInfo` with version 1.
pub fn outer_public_key_field(point: &[u8]) -> Vec<u8> {
    der(CONTEXT_1_PRIMITIVE, &[&[0u8], point].concat())
}

/// The public key of a curve of `vectors.rs` as `SubjectPublicKeyInfo`.
pub fn public_der(curve: &Curve) -> Vec<u8> {
    let point = uncompressed(&bytes(curve.x), &bytes(curve.y));
    spki(&named_curve(curve.oid), &point)
}

/// The private key of a curve of `vectors.rs` as `PrivateKeyInfo`: an
/// `ECPrivateKey` that carries the public key and no parameters.
pub fn private_der(curve: &Curve) -> Vec<u8> {
    let point = uncompressed(&bytes(curve.x), &bytes(curve.y));
    let key = ec_private_key(1, &bytes(curve.private), &public_key_field(&point));
    private_key_info(0, &named_curve(curve.oid), &key, &[])
}

/// The textual encoding (RFC 7468) of `der` under `label`: 64 characters a
/// line, every line ended by a line feed.
pub fn pem(label: &str, der: &[u8]) -> String {
    pem_with_width(label, der, 64)
}

/// [`pem`] with lines of another width.
pub fn pem_with_width(label: &str, der: &[u8], width: usize) -> String {
    use base64::Engine as _;
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in text.as_bytes().chunks(width) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

pub const PUBLIC: &str = "PUBLIC KEY";
pub const PRIVATE: &str = "PRIVATE KEY";

/// `a - b` for two numbers of the same length, a not below b.
pub fn minus(a: &[u8], b: &[u8]) -> Vec<u8> {
    assert_eq!(a.len(), b.len());
    let mut borrow = 0;
    let mut out = vec![0; a.len()];
    for at in (0..a.len()).rev() {
        let difference = i16::from(a[at]) - i16::from(b[at]) - borrow;
        borrow = i16::from(difference < 0);
        out[at] = u8::try_from(difference + 256 * borrow).expect("one octet");
    }
    assert_eq!(borrow, 0, "b is above a");
    out
}

/// `number + 1` in the same length.
pub fn plus_one(number: &[u8]) -> Vec<u8> {
    let mut out = number.to_vec();
    for octet in out.iter_mut().rev() {
        *octet = octet.wrapping_add(1);
        if *octet != 0 {
            break;
        }
    }
    out
}

/// `octets` with the lowest bit of the octet at `index` changed.
pub fn changed(octets: &[u8], index: usize) -> Vec<u8> {
    let mut out = octets.to_vec();
    out[index] ^= 0x01;
    out
}
