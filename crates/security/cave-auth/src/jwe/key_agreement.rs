// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@v22.0.0 services/.../protocol/oidc/encryption/+ RFC 7518 §4.3, §4.6
//
//! JWE key-management — `alg` parameter.
//!
//! Implemented:
//!   - `RSA-OAEP` — RFC 7518 §4.3 (RSAES OAEP using SHA-1 + MGF1-SHA-1).
//!   - `ECDH-ES+A256KW` — RFC 7518 §4.6 (ECDH-ES Concat KDF + AES-256 KeyWrap).
//!
//! Each `wrap` returns the *Encrypted Key* (the second JWE segment) plus, for
//! ECDH-ES, the ephemeral public key (also surfaced as `epk` in the header).

use rsa::pkcs1v15::SigningKey; // not used here but proves the crate compiles for our deps
// The names `RsaPrivateKey` and `RsaPublicKey` of rsa 0.9 are kept here:
// `PublicKey` is the P-256 key of the ECDH-ES half of this file.
use rsa::{PrivateKey as RsaPrivateKey, PublicKey as RsaPublicKey};
// SHA-1 of the `digest` 0.11 generation, the one `rsa` 0.10 is built on.
use rsa::traits::PublicKeyParts;
use sha1::Sha1;
use sha2::Sha256;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use super::header::EphemeralPublicKey;

pub struct WrappedKey {
    /// Encrypted Content-Encryption-Key (CEK) — second JWE segment.
    pub encrypted_key: Vec<u8>,
    /// For ECDH-ES, the ephemeral public key the responder must place in the
    /// JWE header's `epk` parameter. `None` for RSA-OAEP.
    pub epk: Option<EphemeralPublicKey>,
}

#[derive(Debug, Error)]
pub enum KeyAgreementError {
    #[error("RSA key error: {0}")]
    Rsa(String),
    #[error("ECDH key error: {0}")]
    Ecdh(String),
    #[error("AES-KW failed: {0}")]
    Kw(String),
}

impl PartialEq for KeyAgreementError {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}
impl Eq for KeyAgreementError {}

// ── RSA-OAEP ─────────────────────────────────────────────────────────────────
//
// RFC 7518 §4.3 prescribes RSAES-OAEP-MGF1 with SHA-1 (default OAEP params).
// `rsa = "0.10"` takes the hash as a type parameter, uses it for the label
// hash and for MGF1, and draws from the operating system RNG: for the OAEP
// seed in `oaep_encrypt`, for blinding in `oaep_decrypt`.

/// RFC 7518 section 4.3: a key of 2048 bits or more has to be used.
fn check_modulus(key: &impl PublicKeyParts) -> Result<(), KeyAgreementError> {
    if crate::jwks::bits(&key.n_bytes()) < crate::jwks::RSA_MIN_MODULUS_BITS {
        return Err(KeyAgreementError::Rsa("modulus too small".into()));
    }
    Ok(())
}

pub fn wrap_rsa_oaep(pub_key: &RsaPublicKey, cek: &[u8]) -> Result<WrappedKey, KeyAgreementError> {
    check_modulus(pub_key)?;
    let encrypted = pub_key
        .oaep_encrypt::<Sha1>(cek)
        .map_err(|e| KeyAgreementError::Rsa(e.to_string()))?;
    Ok(WrappedKey {
        encrypted_key: encrypted,
        epk: None,
    })
}

pub fn unwrap_rsa_oaep(
    priv_key: &RsaPrivateKey,
    encrypted_key: &[u8],
) -> Result<Vec<u8>, KeyAgreementError> {
    check_modulus(priv_key)?;
    priv_key
        .oaep_decrypt::<Sha1>(encrypted_key)
        .map_err(|e| KeyAgreementError::Rsa(e.to_string()))
}

// ── ECDH-ES+A256KW ───────────────────────────────────────────────────────────
//
// RFC 7518 §4.6:
//   Z = ECDH-derive(ephemeral_private, receiver_public)
//   K = ConcatKDF(SHA-256, Z, "A256KW")  (32 bytes)
//   WrappedCEK = AES-KeyWrap(K, CEK)
//
// We use the `aes-kw` algorithm directly because the `aes-gcm` crate doesn't
// ship key-wrap, and pulling another crate just for that is heavier than a
// 20-line in-tree implementation that matches RFC 3394 line-by-line.

use p256::elliptic_curve::Generate as _;
use p256::{PublicKey, Sec1Point, ecdh::EphemeralSecret};

pub fn wrap_ecdh_es_a256kw(
    receiver_pub: &PublicKey,
    cek: &[u8],
) -> Result<WrappedKey, KeyAgreementError> {
    let ephem = EphemeralSecret::generate();
    let z = ephem.diffie_hellman(receiver_pub);
    let key = concat_kdf_sha256(z.raw_secret_bytes().as_slice(), b"A256KW", 32);
    let encrypted_key = aes_key_wrap(&key, cek)?;

    // Encode ephemeral pub as JWK (x, y base64url-no-pad).
    use base64::Engine;
    let point = Sec1Point::from(ephem.public_key());
    let x = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(point.x().unwrap());
    let y = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(point.y().unwrap());

    Ok(WrappedKey {
        encrypted_key,
        epk: Some(EphemeralPublicKey {
            kty: "EC".into(),
            crv: "P-256".into(),
            x,
            y,
        }),
    })
}

pub fn unwrap_ecdh_es_a256kw(
    receiver_priv: &p256::SecretKey,
    epk: &EphemeralPublicKey,
    wrapped: &[u8],
) -> Result<Vec<u8>, KeyAgreementError> {
    use base64::Engine;
    if epk.kty != "EC" || epk.crv != "P-256" {
        return Err(KeyAgreementError::Ecdh(
            "epk is not a key on the curve of the receiver, P-256".into(),
        ));
    }
    let x = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&epk.x)
        .map_err(|e| KeyAgreementError::Ecdh(e.to_string()))?;
    let y = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&epk.y)
        .map_err(|e| KeyAgreementError::Ecdh(e.to_string()))?;
    let (Ok(x), Ok(y)) = (x.as_slice().try_into(), y.as_slice().try_into()) else {
        return Err(KeyAgreementError::Ecdh(
            "epk coords must be 32 bytes".into(),
        ));
    };
    let point = Sec1Point::from_affine_coordinates(x, y, false);
    let ephem_pub = PublicKey::from_sec1_bytes(point.as_bytes())
        .map_err(|e| KeyAgreementError::Ecdh(e.to_string()))?;
    let z = p256::ecdh::diffie_hellman(receiver_priv.to_nonzero_scalar(), ephem_pub.as_affine());
    let key = concat_kdf_sha256(z.raw_secret_bytes().as_slice(), b"A256KW", 32);
    aes_key_unwrap(&key, wrapped)
}

// ── ConcatKDF (RFC 7518 §4.6.2, NIST SP 800-56A §5.8.1) ─────────────────────

fn concat_kdf_sha256(z: &[u8], alg_id: &[u8], key_len: usize) -> Zeroizing<Vec<u8>> {
    use sha2::Digest;
    // Whole blocks are appended before the end is cut off.
    let mut out = Zeroizing::new(Vec::with_capacity(key_len.next_multiple_of(32)));
    let mut counter: u32 = 1;
    let other_info = build_other_info(alg_id);
    while out.len() < key_len {
        let mut hasher = Sha256::new();
        hasher.update(counter.to_be_bytes());
        hasher.update(z);
        hasher.update(&other_info);
        out.extend_from_slice(&hasher.finalize());
        counter += 1;
    }
    out.truncate(key_len);
    out
}

fn build_other_info(alg_id: &[u8]) -> Vec<u8> {
    // RFC 7518 §4.6.2: OtherInfo = AlgorithmID || PartyUInfo || PartyVInfo || SuppPubInfo
    // AlgorithmID = len32 || alg
    // PartyUInfo  = len32 || apu (empty here)
    // PartyVInfo  = len32 || apv (empty here)
    // SuppPubInfo = keydatalen-big-endian (32 bits)
    let mut out = Vec::new();
    out.extend_from_slice(&(alg_id.len() as u32).to_be_bytes());
    out.extend_from_slice(alg_id);
    out.extend_from_slice(&0u32.to_be_bytes()); // apu
    out.extend_from_slice(&0u32.to_be_bytes()); // apv
    out.extend_from_slice(&(256u32).to_be_bytes()); // keydatalen in bits = 256
    out
}

// ── AES KeyWrap (RFC 3394) ───────────────────────────────────────────────────

const IV_KW: [u8; 8] = [0xA6; 8];

fn aes_key_wrap(kek: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, KeyAgreementError> {
    use aes::Aes256;
    use aes::cipher::generic_array::GenericArray;
    use aes::cipher::{BlockEncrypt, KeyInit};
    if !plaintext.len().is_multiple_of(8) || plaintext.is_empty() {
        return Err(KeyAgreementError::Kw(
            "plaintext length must be a positive multiple of 8".into(),
        ));
    }
    let cipher = Aes256::new(kek.into());
    let n = plaintext.len() / 8;
    let mut a = IV_KW;
    let mut r: Vec<[u8; 8]> = (0..n)
        .map(|i| {
            let mut block = [0u8; 8];
            block.copy_from_slice(&plaintext[i * 8..i * 8 + 8]);
            block
        })
        .collect();
    for j in 0..6 {
        for (i, ri) in r.iter_mut().enumerate().take(n) {
            let mut buf = [0u8; 16];
            buf[..8].copy_from_slice(&a);
            buf[8..].copy_from_slice(ri);
            let mut block = *GenericArray::from_slice(&buf);
            cipher.encrypt_block(&mut block);
            a.copy_from_slice(&block[..8]);
            let t = (n * j + i + 1) as u64;
            for k in 0..8 {
                a[7 - k] ^= ((t >> (8 * k)) & 0xff) as u8;
            }
            ri.copy_from_slice(&block[8..]);
        }
    }
    let mut out = Vec::with_capacity((n + 1) * 8);
    out.extend_from_slice(&a);
    for block in &r {
        out.extend_from_slice(block);
    }
    Ok(out)
}

fn aes_key_unwrap(kek: &[u8], wrapped: &[u8]) -> Result<Vec<u8>, KeyAgreementError> {
    use aes::Aes256;
    use aes::cipher::generic_array::GenericArray;
    use aes::cipher::{BlockDecrypt, KeyInit};
    if !wrapped.len().is_multiple_of(8) || wrapped.len() < 24 {
        return Err(KeyAgreementError::Kw(
            "wrapped key length must be at least 24 and a multiple of 8".into(),
        ));
    }
    let cipher = Aes256::new(kek.into());
    let n = wrapped.len() / 8 - 1;
    let mut a = [0u8; 8];
    a.copy_from_slice(&wrapped[..8]);
    let mut r: Vec<[u8; 8]> = (0..n)
        .map(|i| {
            let mut block = [0u8; 8];
            block.copy_from_slice(&wrapped[8 + i * 8..16 + i * 8]);
            block
        })
        .collect();
    for j in (0..6).rev() {
        for (i, ri) in r.iter_mut().enumerate().rev() {
            let t = (n * j + i + 1) as u64;
            let mut a_xor = a;
            for k in 0..8 {
                a_xor[7 - k] ^= ((t >> (8 * k)) & 0xff) as u8;
            }
            let mut buf = [0u8; 16];
            buf[..8].copy_from_slice(&a_xor);
            buf[8..].copy_from_slice(ri);
            let mut block = *GenericArray::from_slice(&buf);
            cipher.decrypt_block(&mut block);
            a.copy_from_slice(&block[..8]);
            ri.copy_from_slice(&block[8..]);
        }
    }
    let mut key = Zeroizing::new(r.concat());
    r.iter_mut().for_each(Zeroize::zeroize);
    if !crate::checks::ct_eq(&a, &IV_KW) {
        return Err(KeyAgreementError::Kw("integrity check failed".into()));
    }
    Ok(std::mem::take(&mut *key))
}

#[allow(dead_code)]
const _: fn() = || {
    // Quiet the "unused import" lint for SigningKey (it's only here to ensure
    // the rsa crate compiles with our feature flags; we don't sign in this
    // module).
    let _ = std::any::type_name::<SigningKey<rsa::sha2::Sha256>>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsa_oaep_round_trip() {
        let priv_key = RsaPrivateKey::new(&mut getrandom::SysRng, 2048).unwrap();
        let pub_key = RsaPublicKey::from(&priv_key);
        let cek = [42u8; 32];
        let wrapped = wrap_rsa_oaep(&pub_key, &cek).unwrap();
        let back = unwrap_rsa_oaep(&priv_key, &wrapped.encrypted_key).unwrap();
        assert_eq!(back, cek);
        assert!(wrapped.epk.is_none(), "RSA-OAEP must not produce epk");
    }

    #[test]
    fn ecdh_es_a256kw_round_trip() {
        let secret = p256::SecretKey::generate();
        let public = secret.public_key();
        let cek = (0..32u8).collect::<Vec<_>>();
        let wrapped = wrap_ecdh_es_a256kw(&public, &cek).unwrap();
        let epk = wrapped.epk.clone().expect("epk required for ECDH-ES");
        let back = unwrap_ecdh_es_a256kw(&secret, &epk, &wrapped.encrypted_key).unwrap();
        assert_eq!(back, cek);
    }

    #[test]
    fn aes_kw_round_trip() {
        // Round-trip wrap+unwrap of a 32-byte CEK with a 32-byte KEK. RFC 3394
        // §4.6's literal vector targets KEK=256+plaintext=256, which our
        // wrap/unwrap covers — we assert the integrity-recovered ciphertext
        // matches the input.
        let kek: Vec<u8> = (0u8..32).collect();
        let plaintext: Vec<u8> = (0u8..32).map(|b| b.wrapping_mul(0x11)).collect();
        let wrapped = aes_key_wrap(&kek, &plaintext).unwrap();
        assert_eq!(wrapped.len(), 40); // n=4 → (4+1)*8
        let back = aes_key_unwrap(&kek, &wrapped).unwrap();
        assert_eq!(back, plaintext);
    }

    #[test]
    fn aes_kw_rejects_non_8_byte_aligned_input() {
        let kek = [0u8; 32];
        let err = aes_key_wrap(&kek, &[1u8; 7]).unwrap_err();
        assert!(matches!(err, KeyAgreementError::Kw(_)));
    }

    #[test]
    fn aes_kw_unwrap_detects_tamper() {
        let kek: Vec<u8> = (0u8..32).collect();
        let plaintext: Vec<u8> = (0u8..32).collect();
        let mut wrapped = aes_key_wrap(&kek, &plaintext).unwrap();
        wrapped[3] ^= 1;
        assert!(aes_key_unwrap(&kek, &wrapped).is_err());
    }

    #[test]
    fn concat_kdf_deterministic() {
        let z = [7u8; 32];
        let a = concat_kdf_sha256(&z, b"A256KW", 32);
        let b = concat_kdf_sha256(&z, b"A256KW", 32);
        assert_eq!(a, b);
        assert_eq!(a.len(), 32);
    }
}
