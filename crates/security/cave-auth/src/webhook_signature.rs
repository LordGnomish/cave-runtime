// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Whether a webhook is from somebody who has the secret.
//!
//! GitHub and Gitea sign the body: `X-Hub-Signature-256` is `sha256=`
//! and the HMAC-SHA256 of the body in hexadecimal digits. GitLab sends the
//! secret itself in `X-Gitlab-Token`.

use axum::http::{HeaderMap, HeaderValue};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

const SIGNATURE: &str = "x-hub-signature-256";
const TOKEN: &str = "x-gitlab-token";

/// Whether `headers` say anything about a secret.
pub fn is_there(headers: &HeaderMap) -> bool {
    headers.contains_key(SIGNATURE) || headers.contains_key(TOKEN)
}

/// Whether a request with `headers` can be from somebody who has `secret`,
/// whatever its body is: the token is the secret, or there is something with
/// the form of a signature.
pub fn can_be_good(secret: &str, headers: &HeaderMap) -> bool {
    match headers.get(SIGNATURE) {
        _ if secret.is_empty() => false,
        Some(signature) => digest_in(signature).is_some_and(|digest| digest.len() == 32),
        None => is_good(secret, headers, &[]),
    }
}

fn digest_in(signature: &HeaderValue) -> Option<Vec<u8>> {
    let digits = signature.to_str().ok()?.strip_prefix("sha256=")?;
    hex::decode(digits).ok()
}

/// Whether the request with `headers` and `body` is from somebody who has
/// `secret`. An empty secret is none. If there is a signature, the token does
/// not count.
pub fn is_good(secret: &str, headers: &HeaderMap, body: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }
    if let Some(signature) = headers.get(SIGNATURE) {
        return digest_in(signature)
            .is_some_and(|bytes| mac(secret, body).verify_slice(&bytes).is_ok());
    }
    let Some(token) = headers.get(TOKEN) else {
        return false;
    };
    // Compared by their HMACs, which takes as long for every token.
    let expected = mac(secret, secret.as_bytes()).finalize().into_bytes();
    mac(secret, token.as_bytes()).verify(&expected).is_ok()
}

fn mac(secret: &str, text: &[u8]) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(text);
    mac
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(name: &'static str, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(name, value.parse().unwrap());
        headers
    }

    /// The values of GitHub's page about validating webhook deliveries.
    #[test]
    fn the_signature_of_github() {
        let secret = "It's a Secret to Everybody";
        let digits = "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        let good = with(SIGNATURE, &format!("sha256={digits}"));
        assert!(is_good(secret, &good, b"Hello, World!"));
        assert!(!is_good(secret, &good, b"Hello, World?"));
        assert!(!is_good("another", &good, b"Hello, World!"));
        for wrong in [digits.to_owned(), "sha256=".into(), "sha256=zz".into()] {
            let wrong = with(SIGNATURE, &wrong);
            assert!(!is_good(secret, &wrong, b"Hello, World!"));
        }
    }

    #[test]
    fn the_token_of_gitlab() {
        assert!(is_good("a secret", &with(TOKEN, "a secret"), b"{}"));
        assert!(!is_good("a secret", &with(TOKEN, "a secre"), b"{}"));
        assert!(!is_good("a secret", &with(TOKEN, ""), b"{}"));
    }

    #[test]
    fn without_a_secret_or_a_header_nothing_is_good() {
        assert!(!is_good("", &with(TOKEN, ""), b""));
        assert!(!is_good("a secret", &HeaderMap::new(), b""));
        assert!(!is_there(&HeaderMap::new()));
    }

    /// What the headers say alone, before there is a body.
    #[test]
    fn a_request_that_cannot_be_good_is_known_by_its_headers() {
        let digits = "0".repeat(64);
        let signed = |text: &str| with(SIGNATURE, text);
        assert!(can_be_good(
            "a secret",
            &signed(&format!("sha256={digits}"))
        ));
        assert!(can_be_good("a secret", &with(TOKEN, "a secret")));
        assert!(!can_be_good("a secret", &with(TOKEN, "another")));
        assert!(!can_be_good("a secret", &HeaderMap::new()));
        assert!(!can_be_good("", &with(TOKEN, "")));
        assert!(!can_be_good("", &signed(&format!("sha256={digits}"))));
        for wrong in ["", "sha256=", "sha256=00", &digits] {
            assert!(!can_be_good("a secret", &signed(wrong)), "{wrong}");
        }
    }

    #[test]
    fn a_wrong_signature_counts_more_than_a_good_token() {
        let mut headers = with(TOKEN, "a secret");
        headers.insert(SIGNATURE, "sha256=00".parse().unwrap());
        assert!(!is_good("a secret", &headers, b""));
    }
}
