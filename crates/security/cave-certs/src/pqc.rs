// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Post-quantum hybrid signer — ML-DSA-65 (FIPS 204) + Ed25519 dual-sign.
//!
//! Cite: ADR-015 v2 (Cave PQC migration plan); IETF
//! draft-ietf-lamps-pq-composite-sigs §3 (composite signature value =
//! concatenation of the two component signatures, length-prefixed); FIPS 204
//! §3 (ML-DSA-65 signature size = 3309 bytes).
//!
//! Both halves are made with the private key and checked with the public one:
//! Ed25519 by `ed25519-dalek`, ML-DSA-65 by `ml-dsa`. The hash of the id of the key is the
//! context of the second (FIPS 204, section 5.2), so a signature is good under
//! that id alone.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use ml_dsa::{EncodedVerifyingKey, Keypair as _, MlDsa65};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use sha2::{Digest, Sha256};
use std::fmt;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PqcError {
    #[error("composite signature truncated (expected ≥ {expected} bytes, got {actual})")]
    Truncated { expected: usize, actual: usize },
    #[error("classical signature verification failed")]
    ClassicalInvalid,
    #[error("post-quantum signature verification failed")]
    PostQuantumInvalid,
    #[error("composite signature has {count} bytes after its second half")]
    TrailingBytes { count: usize },
    #[error("composite version mismatch: expected {expected}, got {actual}")]
    VersionMismatch { expected: u8, actual: u8 },
}

/// Cite: FIPS 204 — ML-DSA-65 signature size is 3309 bytes.
pub const MLDSA65_SIG_LEN: usize = 3309;

/// Container format version 1: `[0x01][32-bit BE classical_len][classical bytes][32-bit BE pqc_len][pqc bytes]`.
pub const CONTAINER_VERSION: u8 = 0x01;

#[derive(Clone)]
pub struct HybridKeyPair {
    pub key_id: String,
    pub classical: SigningKey,
    /// The private ML-DSA-65 key as the seed it is made of (FIPS 204, ξ).
    pub pqc_key_seed: [u8; 32],
}

/// Without the private keys.
impl fmt::Debug for HybridKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridKeyPair")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

impl HybridKeyPair {
    pub fn generate(key_id: impl Into<String>) -> Self {
        use rand::Rng as _;
        let mut rng = UnwrapErr(SysRng);
        let mut secret = [0u8; 32];
        rng.fill_bytes(&mut secret);
        let classical = SigningKey::from_bytes(&secret);
        let mut pqc_seed = [0u8; 32];
        rng.fill_bytes(&mut pqc_seed);
        Self {
            key_id: key_id.into(),
            classical,
            pqc_key_seed: pqc_seed,
        }
    }

    pub fn classical_public_key(&self) -> VerifyingKey {
        self.classical.verifying_key()
    }

    fn pqc_key(&self) -> ml_dsa::SigningKey<MlDsa65> {
        ml_dsa::SigningKey::from_seed(&self.pqc_key_seed.into())
    }

    /// The public ML-DSA-65 key, 1952 bytes.
    pub fn pqc_public_key(&self) -> Vec<u8> {
        self.pqc_key().verifying_key().encode().to_vec()
    }

    /// Cite: ADR-015 v2 — dual-sign produces both a classical (Ed25519)
    /// signature AND an ML-DSA-65 signature, packed in the composite
    /// container. Both are deterministic.
    pub fn dual_sign(&self, message: &[u8]) -> Vec<u8> {
        let classical_sig: Signature = self.classical.sign(message);
        let classical_bytes = classical_sig.to_bytes();

        let context = context(&self.key_id);
        let pqc_sig = self
            .pqc_key()
            .expanded_key()
            .sign_deterministic(message, &context);
        let pqc_bytes = pqc_sig.expect("the context is short").encode();

        let mut out = Vec::with_capacity(1 + 4 + classical_bytes.len() + 4 + pqc_bytes.len());
        out.push(CONTAINER_VERSION);
        out.extend_from_slice(&(classical_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&classical_bytes);
        out.extend_from_slice(&(pqc_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&pqc_bytes);
        out
    }
}

/// Cite: draft-ietf-lamps-pq-composite-sigs §3 — split the composite
/// container back into its components.
pub fn split_composite(blob: &[u8]) -> Result<(Vec<u8>, Vec<u8>), PqcError> {
    if blob.is_empty() {
        return Err(PqcError::Truncated {
            expected: 5,
            actual: 0,
        });
    }
    if blob[0] != CONTAINER_VERSION {
        return Err(PqcError::VersionMismatch {
            expected: CONTAINER_VERSION,
            actual: blob[0],
        });
    }
    if blob.len() < 1 + 4 {
        return Err(PqcError::Truncated {
            expected: 5,
            actual: blob.len(),
        });
    }
    let classical_len = u32::from_be_bytes(blob[1..5].try_into().unwrap()) as usize;
    let classical_end = 5 + classical_len;
    if blob.len() < classical_end + 4 {
        return Err(PqcError::Truncated {
            expected: classical_end + 4,
            actual: blob.len(),
        });
    }
    let classical = blob[5..classical_end].to_vec();
    let pqc_len =
        u32::from_be_bytes(blob[classical_end..classical_end + 4].try_into().unwrap()) as usize;
    let pqc_end = classical_end + 4 + pqc_len;
    if blob.len() < pqc_end {
        return Err(PqcError::Truncated {
            expected: pqc_end,
            actual: blob.len(),
        });
    }
    if blob.len() > pqc_end {
        return Err(PqcError::TrailingBytes {
            count: blob.len() - pqc_end,
        });
    }
    let pqc = blob[classical_end + 4..pqc_end].to_vec();
    Ok((classical, pqc))
}

/// Cite: ADR-015 v2 verification policy — both halves MUST verify
/// (defence-in-depth). A failure on either half ⇒ reject. `pqc_public` is
/// what [`HybridKeyPair::pqc_public_key`] returns.
pub fn verify_dual(
    composite: &[u8],
    message: &[u8],
    classical_pub: &VerifyingKey,
    pqc_public: &[u8],
    key_id: &str,
) -> Result<(), PqcError> {
    let (classical_bytes, pqc_bytes) = split_composite(composite)?;
    let classical_sig =
        Signature::from_slice(&classical_bytes).map_err(|_| PqcError::ClassicalInvalid)?;
    classical_pub
        .verify(message, &classical_sig)
        .map_err(|_| PqcError::ClassicalInvalid)?;

    let invalid = |_| PqcError::PostQuantumInvalid;
    let encoded = EncodedVerifyingKey::<MlDsa65>::try_from(pqc_public).map_err(invalid)?;
    let public = ml_dsa::VerifyingKey::<MlDsa65>::decode(&encoded);
    let pqc_sig = ml_dsa::Signature::<MlDsa65>::try_from(pqc_bytes.as_slice())
        .map_err(|_| PqcError::PostQuantumInvalid)?;
    if public.verify_with_context(message, &context(key_id), &pqc_sig) {
        Ok(())
    } else {
        Err(PqcError::PostQuantumInvalid)
    }
}

/// The id of a key as the context of its signatures, which has 255 bytes at
/// most: the SHA-256 of the id.
fn context(key_id: &str) -> [u8; 32] {
    Sha256::digest(key_id).into()
}
