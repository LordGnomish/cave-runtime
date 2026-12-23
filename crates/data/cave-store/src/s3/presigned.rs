// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Presigned URL generation and verification.
//!
//! Such a URL is signed with HMAC-SHA256 over the method, the bucket, the key,
//! its end and the access key. It is the store's own scheme (`X-Cave-…`); the
//! one of AWS is in [`super::sigv4`].

use crate::error::{StoreError, StoreResult};
use base64::Engine;
use chrono::Utc;
use ring::hmac;

pub const ALGORITHM: &str = "CAVE1-HMAC-SHA256";
/// The longest time that a URL is good for: 7 days, as in S3.
pub const LONGEST: u64 = 7 * 24 * 60 * 60;

const NAMES: [&str; 4] = [
    "X-Cave-Algorithm",
    "X-Cave-Credential",
    "X-Cave-Expires",
    "X-Cave-Signature",
];

/// Whether the URL has a part of a signature of the store.
pub fn is_in_url(pairs: &[(String, String)]) -> bool {
    pairs.iter().any(|(name, _)| name.starts_with("X-Cave-"))
}

/// The algorithm, credential, end and signature of a URL that has each of them
/// once and no other parameter.
pub fn parameters(pairs: &[(String, String)]) -> Option<[&str; 4]> {
    let mut values = [""; NAMES.len()];
    if pairs.len() != values.len() {
        return None;
    }
    for (value, wanted) in values.iter_mut().zip(NAMES) {
        *value = pairs.iter().find(|(name, _)| name == wanted)?.1.as_str();
    }
    Some(values)
}

/// Why no URL is signed for this, if so.
pub fn check(params: &PresignedUrlParams) -> Result<(), &'static str> {
    if !["GET", "HEAD", "PUT", "DELETE"].contains(&params.method.as_str()) {
        return Err("method is GET, HEAD, PUT or DELETE");
    }
    if params.bucket.is_empty() || params.key.is_empty() {
        return Err("bucket and key have a name");
    }
    // It stands between the parts of the text that is signed.
    let parts = [&params.bucket, &params.key, &params.access_key];
    if parts.iter().any(|part| part.contains('\n')) {
        return Err("a name with a line break cannot be signed");
    }
    if !(1..=LONGEST).contains(&params.expires_in_secs) {
        return Err("expires_in is between 1 and 604800");
    }
    Ok(())
}

pub struct PresignedUrlParams {
    pub bucket: String,
    pub key: String,
    pub method: String, // GET, PUT, DELETE, HEAD
    pub expires_in_secs: u64,
    pub access_key: String,
    pub extra_headers: std::collections::HashMap<String, String>,
}

pub struct PresignedUrl {
    pub url: String,
    pub expires_at: i64,
}

/// Generate a presigned URL.
pub fn generate(base_url: &str, params: &PresignedUrlParams, secret_key: &[u8]) -> PresignedUrl {
    let now = Utc::now().timestamp();
    let expires_at = now + params.expires_in_secs as i64;

    // Canonical string to sign: METHOD\nbucket\nkey\nexpires\naccess_key
    let canonical = format!(
        "{}\n{}\n{}\n{}\n{}",
        params.method, params.bucket, params.key, expires_at, params.access_key
    );
    let signing_key = hmac::Key::new(hmac::HMAC_SHA256, secret_key);
    let signature = hmac::sign(&signing_key, canonical.as_bytes());
    let sig_hex = hex::encode(signature.as_ref());

    let url = format!(
        "{base_url}/{bucket}/{key}?X-Cave-Algorithm={ALGORITHM}&X-Cave-Credential={ak}&X-Cave-Expires={exp}&X-Cave-Signature={sig}",
        base_url = base_url,
        bucket = url_encode(&params.bucket),
        key = url_encode(&params.key),
        ak = url_encode(&params.access_key),
        exp = expires_at,
        sig = sig_hex,
    );

    PresignedUrl { url, expires_at }
}

/// Verify a presigned URL is valid and not expired.
pub fn verify(
    method: &str,
    bucket: &str,
    key: &str,
    access_key: &str,
    expires_at: i64,
    signature: &str,
    secret_key: &[u8],
) -> StoreResult<()> {
    let now = Utc::now().timestamp();
    if now > expires_at {
        return Err(StoreError::RequestExpired);
    }

    // It stands between the parts of the text that is signed.
    if [bucket, key, access_key]
        .iter()
        .any(|part| part.contains('\n'))
    {
        return Err(StoreError::SignatureMismatch);
    }
    let canonical = format!(
        "{}\n{}\n{}\n{}\n{}",
        method, bucket, key, expires_at, access_key
    );
    let signing_key = hmac::Key::new(hmac::HMAC_SHA256, secret_key);
    let given = hex::decode(signature).map_err(|_| StoreError::SignatureMismatch)?;
    hmac::verify(&signing_key, canonical.as_bytes(), &given)
        .map_err(|_| StoreError::SignatureMismatch)
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b'/' => out.push('/'),
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", b));
            }
        }
    }
    out
}
