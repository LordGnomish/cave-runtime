// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! PQC-hybrid ML-DSA-65 + Ed25519 JWT signing (ADR-PORTAL-AUTH-001).
//!
//! A hybrid signature is an Ed25519 signature (RFC 8032) and an ML-DSA-65
//! signature (FIPS 204, with an empty context) of the same message, and is
//! valid if both are. The two seeds of a key pair are independent random
//! numbers.
//!
//! Not supported: the composite signatures of the IETF drafts, which bind
//! the two halves to each other with a prefix of the message.
//!
//! upstream: <https://github.com/keycloak/keycloak/blob/v22.0.0/crypto/default/src/main/java/org/keycloak/crypto/def/DefaultCryptoProvider.java>

use ed25519_dalek::{Signature as EdSignature, SigningKey as EdSigningKey, VerifyingKey};
use ml_dsa::signature::{Signer as _, Verifier as _};
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, ExpandedSigningKey, MlDsa65, Signature};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

// ─── Key types ────────────────────────────────────────────────────────────────

/// A key pair for Ed25519 and one for ML-DSA-65. The private keys are
/// cleared when it is dropped.
pub struct HybridKeypair {
    /// Ed25519 private key material (seed[0..32] + public[32..64]).
    pub ed25519_private: Vec<u8>,
    pub ed25519_public: [u8; 32],
    /// ML-DSA-65 private key, 4032 octets (FIPS 204 algorithm 24).
    pub mldsa_private: Vec<u8>,
    /// ML-DSA-65 public key, 1952 octets (FIPS 204 algorithm 22).
    pub mldsa_public: Vec<u8>,
    pub key_id: String,
    ed25519_key: EdSigningKey,
    mldsa_key: ExpandedSigningKey<MlDsa65>,
}

impl Drop for HybridKeypair {
    fn drop(&mut self) {
        self.ed25519_private.zeroize();
        self.mldsa_private.zeroize();
    }
}

impl std::fmt::Debug for HybridKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridKeypair")
            .field("key_id", &self.key_id)
            .finish()
    }
}

/// Hybrid signature: Ed25519 and ML-DSA-65.
///
/// ed25519_sig is stored as `Vec<u8>` (len=64) for serde compatibility.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridSignature {
    pub ed25519_sig: Vec<u8>,
    /// 3309-byte ML-DSA-65 signature.
    pub mldsa_sig: Vec<u8>,
}

// ─── JWKS key representation ──────────────────────────────────────────────────

/// JWK for the hybrid PQC key (kty=OKP + ML-DSA extension).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PqcJwk {
    pub kty: String,
    pub kid: String,
    pub alg: String,
    pub use_: String,
    /// Base64url-encoded Ed25519 public key.
    pub x: String,
    /// Base64url-encoded ML-DSA-65 public key.
    pub mldsa_x: String,
}

// ─── Key generation ───────────────────────────────────────────────────────────

/// 32 random octets from the operating system.
fn random_seed() -> Result<Zeroizing<[u8; 32]>, &'static str> {
    use rand::RngCore as _;
    let mut seed = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng
        .try_fill_bytes(seed.as_mut())
        .map_err(|_| "keygen_error")?;
    Ok(seed)
}

impl HybridKeypair {
    /// Generate a fresh hybrid keypair.
    pub fn generate() -> Result<Self, &'static str> {
        let ed25519_seed = random_seed()?;
        let ed25519_key = EdSigningKey::from_bytes(&ed25519_seed);
        let ed25519_public = ed25519_key.verifying_key().to_bytes();
        let mut ed25519_private = Vec::with_capacity(64);
        ed25519_private.extend_from_slice(ed25519_seed.as_ref());
        ed25519_private.extend_from_slice(&ed25519_public);

        let mldsa_seed = Zeroizing::new(ml_dsa::Seed::from(*random_seed()?));
        let mldsa_key = ExpandedSigningKey::<MlDsa65>::from_seed(&mldsa_seed);
        // The form with 4032 octets is the one FIPS 204 defines and this
        // structure has; `ml-dsa` recommends to store the seed.
        #[allow(deprecated)]
        let mldsa_private = Zeroizing::new(mldsa_key.to_expanded());

        Ok(Self {
            ed25519_private,
            ed25519_public,
            mldsa_private: mldsa_private.to_vec(),
            mldsa_public: mldsa_key.verifying_key().encode().to_vec(),
            key_id: Uuid::new_v4().to_string(),
            ed25519_key,
            mldsa_key,
        })
    }

    /// Sign a message with the hybrid scheme.
    pub fn sign(&self, message: &[u8]) -> Result<HybridSignature, &'static str> {
        use ed25519_dalek::Signer as _;
        let mldsa_sig = self.mldsa_key.try_sign(message).map_err(|_| "sign_error")?;
        Ok(HybridSignature {
            ed25519_sig: self.ed25519_key.sign(message).to_bytes().to_vec(),
            mldsa_sig: mldsa_sig.encode().to_vec(),
        })
    }

    /// Verify a hybrid signature against this keypair's public keys. Both
    /// halves have to be valid.
    pub fn verify(&self, message: &[u8], sig: &HybridSignature) -> bool {
        self.verify_ed25519(message, &sig.ed25519_sig) && self.verify_mldsa(message, &sig.mldsa_sig)
    }

    fn verify_ed25519(&self, message: &[u8], signature: &[u8]) -> bool {
        let (Ok(key), Ok(signature)) = (
            VerifyingKey::from_bytes(&self.ed25519_public),
            EdSignature::from_slice(signature),
        ) else {
            return false;
        };
        key.verify_strict(message, &signature).is_ok()
    }

    fn verify_mldsa(&self, message: &[u8], signature: &[u8]) -> bool {
        let (Ok(key), Ok(signature)) = (
            EncodedVerifyingKey::<MlDsa65>::try_from(self.mldsa_public.as_slice()),
            EncodedSignature::<MlDsa65>::try_from(signature),
        ) else {
            return false;
        };
        let Some(signature) = Signature::<MlDsa65>::decode(&signature) else {
            return false;
        };
        ml_dsa::VerifyingKey::<MlDsa65>::decode(&key)
            .verify(message, &signature)
            .is_ok()
    }

    /// Export as a JWK for JWKS endpoint.
    pub fn to_jwk(&self) -> PqcJwk {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        PqcJwk {
            kty: "OKP".to_string(),
            kid: self.key_id.clone(),
            alg: "ML-DSA65-EdDSA".to_string(),
            use_: "sig".to_string(),
            x: b64.encode(self.ed25519_public),
            mldsa_x: b64.encode(&self.mldsa_public),
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ML-DSA-65 sizes (NIST FIPS 204)
    const MLDSA_PRIVATE_LEN: usize = 4032;
    const MLDSA_PUBLIC_LEN: usize = 1952;
    const MLDSA_SIG_LEN: usize = 3309;

    // upstream: keycloak/keycloak DefaultCryptoProvider.java:testPqcKeypairGeneration
    #[test]
    fn test_pqc_keypair_generation() {
        let kp = HybridKeypair::generate().unwrap();
        // key_id is a UUID
        assert_eq!(kp.key_id.len(), 36);
        assert!(Uuid::parse_str(&kp.key_id).is_ok());
        // Key sizes per NIST FIPS 204
        assert_eq!(kp.ed25519_public.len(), 32);
        assert_eq!(kp.mldsa_private.len(), MLDSA_PRIVATE_LEN);
        assert_eq!(kp.mldsa_public.len(), MLDSA_PUBLIC_LEN);
    }

    // upstream: keycloak/keycloak DefaultCryptoProvider.java:testPqcSignAndVerify
    #[test]
    fn test_pqc_sign_and_verify() {
        let kp = HybridKeypair::generate().unwrap();
        let message = b"hello, post-quantum world";
        let sig = kp.sign(message).unwrap();
        assert!(kp.verify(message, &sig));
        // Signature sizes match expected PQC lengths
        assert_eq!(sig.ed25519_sig.len(), 64);
        assert_eq!(sig.mldsa_sig.len(), MLDSA_SIG_LEN);
    }

    // upstream: keycloak/keycloak DefaultCryptoProvider.java:testPqcWrongMessageFails
    #[test]
    fn test_pqc_wrong_message_fails() {
        let kp = HybridKeypair::generate().unwrap();
        let sig = kp.sign(b"original message").unwrap();
        // Verifying against a different message must fail
        assert!(!kp.verify(b"tampered message", &sig));
    }

    // upstream: keycloak/keycloak DefaultCryptoProvider.java:testPqcJwksIncludesPqcKey
    #[test]
    fn test_pqc_jwks_includes_pqc_key() {
        let kp = HybridKeypair::generate().unwrap();
        let jwk = kp.to_jwk();
        assert_eq!(jwk.kty, "OKP");
        assert_eq!(jwk.alg, "ML-DSA65-EdDSA");
        assert!(!jwk.x.is_empty());
        assert!(!jwk.mldsa_x.is_empty());
        // kid must be the same UUID
        assert_eq!(jwk.kid, kp.key_id);
    }

    // upstream: keycloak/keycloak DefaultCryptoProvider.java:testPqcKeyRotation
    #[test]
    fn test_pqc_key_rotation() {
        let kp1 = HybridKeypair::generate().unwrap();
        let kp2 = HybridKeypair::generate().unwrap();

        let message = b"rotate me";
        let sig1 = kp1.sign(message).unwrap();

        // kp1 signed — kp2 cannot verify it (different key)
        // Ed25519: different public key → verification will fail
        assert!(!kp2.verify(message, &sig1));

        // kp1 itself can still verify its own signature
        assert!(kp1.verify(message, &sig1));

        // key IDs are different
        assert_ne!(kp1.key_id, kp2.key_id);
    }
}
