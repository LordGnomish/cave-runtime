// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Every value is encrypted with a new random key, AES-256-GCM, and only
//! whoever has the key encryption key gets it back unchanged.

use cave_etcd::kms::{self, InMemoryKmsProvider, KmsError, KmsProvider};
use cave_etcd::kms_chain::{ChainProvider, ProviderChain};
use cave_etcd::kms_v2::{self, DekCache};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A provider that writes down the keys it is given.
struct Listening {
    inner: InMemoryKmsProvider,
    keys: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl KmsProvider for Listening {
    fn wrap_dek(&self, dek: &[u8]) -> Result<(String, Vec<u8>), KmsError> {
        self.keys.lock().unwrap().push(dek.to_vec());
        self.inner.wrap_dek(dek)
    }
    fn unwrap_dek(&self, kek_id: &str, wrapped: &[u8]) -> Result<Vec<u8>, KmsError> {
        self.inner.unwrap_dek(kek_id, wrapped)
    }
    fn active_kek_id(&self) -> String {
        self.inner.active_kek_id()
    }
}

fn provider(byte: u8) -> InMemoryKmsProvider {
    InMemoryKmsProvider::new("k1", [byte; 32])
}

fn cache() -> DekCache {
    DekCache::new(64, Duration::from_secs(60))
}

fn chain(byte: u8) -> ProviderChain {
    let chain = ProviderChain::new();
    chain.push(ChainProvider::kms_v2("kms", provider(byte)));
    chain
}

/// How often each value of a byte is in `bytes`, for the most frequent one.
fn most_frequent(bytes: &[u8]) -> usize {
    let mut counts = [0; 256];
    for byte in bytes {
        counts[usize::from(*byte)] += 1;
    }
    counts.into_iter().max().unwrap()
}

#[test]
fn every_value_has_a_random_key_of_its_own() {
    let keys = Arc::new(Mutex::new(Vec::new()));
    let listening = || Listening {
        inner: provider(7),
        keys: keys.clone(),
    };
    let chain = ProviderChain::new();
    chain.push(ChainProvider::kms_v2("kms", listening()));
    for _ in 0..64 {
        kms::encrypt(&listening(), b"value").unwrap();
        kms_v2::encrypt(&listening(), &cache(), b"value", b"aad").unwrap();
        chain.encrypt(b"value", b"aad").unwrap();
        chain.healthz().unwrap();
    }
    let keys = keys.lock().unwrap();
    assert_eq!(keys.len(), 256);
    assert_eq!(keys.iter().collect::<HashSet<_>>().len(), 256);
    // 8192 random bytes have each value about 32 times.
    let all: Vec<u8> = keys.iter().flatten().copied().collect();
    assert!(most_frequent(&all) < 80, "{}", most_frequent(&all));
}

#[test]
fn the_key_encryption_key_is_needed() {
    let sealed = kms::encrypt(&provider(1), b"value").unwrap();
    assert_eq!(kms::decrypt(&provider(1), &sealed).unwrap(), b"value");
    assert!(kms::decrypt(&provider(2), &sealed).is_err());

    let sealed = kms_v2::encrypt(&provider(1), &cache(), b"value", b"aad").unwrap();
    let open = |byte| kms_v2::decrypt(&provider(byte), &cache(), &sealed, b"aad");
    assert_eq!(open(1).unwrap(), b"value");
    assert!(open(2).is_err());

    let sealed = chain(1).encrypt(b"value", b"aad").unwrap();
    assert_eq!(chain(1).decrypt(&sealed, b"aad").unwrap(), b"value");
    assert!(chain(2).decrypt(&sealed, b"aad").is_err());
}

#[test]
fn a_changed_value_does_not_open() {
    let good = kms::encrypt(&provider(1), b"value").unwrap();
    let is_open = |change: &dyn Fn(&mut kms::EnvelopeCiphertext)| {
        let mut sealed = good.clone();
        change(&mut sealed);
        kms::decrypt(&provider(1), &sealed).is_ok()
    };
    assert!(is_open(&|_| {}));
    assert!(!is_open(&|sealed| sealed.nonce[0] ^= 1));
    assert!(!is_open(&|sealed| sealed.wrapped_dek[0] ^= 1));
    assert!(!is_open(&|sealed| sealed.wrapped_dek.clear()));
    assert!(!is_open(&|sealed| sealed.ciphertext[0] ^= 1));
    assert!(!is_open(&|sealed| {
        sealed.ciphertext.pop();
    }));
    assert!(!is_open(&|sealed| sealed.ciphertext.clear()));

    let good = chain(1).encrypt(b"value", b"aad").unwrap();
    for i in 0..good.len() {
        let mut sealed = good.clone();
        sealed[i] ^= 1;
        assert!(chain(1).decrypt(&sealed, b"aad").is_err(), "byte {i}");
    }
}

/// A key is wrapped for one name of a key encryption key.
#[test]
fn a_wrapped_key_goes_with_the_name_of_its_kek() {
    let kms = provider(1);
    let (name, wrapped) = kms.wrap_dek(&[9; 32]).unwrap();
    kms.rotate("k2", [1; 32]);
    assert_eq!(kms.unwrap_dek(&name, &wrapped).unwrap(), [9; 32]);
    assert!(kms.unwrap_dek("k2", &wrapped).is_err());
}

#[test]
fn a_value_is_sealed_with_aes_256_gcm() {
    let (key, nonce) = ([3; 32], [4; 12]);
    let sealed = kms_v2::aead_seal(&key, &nonce, b"value", b"aad");
    let other = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap());
    let mut expected = b"value".to_vec();
    let nonce = Nonce::assume_unique_for_key(nonce);
    other
        .seal_in_place_append_tag(nonce, Aad::from(b"aad"), &mut expected)
        .unwrap();
    assert_eq!(sealed, expected);
}

#[test]
fn a_cache_does_not_show_its_keys() {
    let cache = cache();
    cache.put(vec![1], [213; 32]);
    assert!(!format!("{cache:?}").contains("213"));
}
