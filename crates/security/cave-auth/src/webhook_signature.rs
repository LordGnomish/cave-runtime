// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Whether a webhook is from somebody who has the secret.
//!
//! GitHub, Gitea and Forgejo sign the body: `X-Hub-Signature-256` is `sha256=`
//! and the HMAC-SHA256 of the body in hexadecimal digits. GitLab sends the
//! secret itself in `X-Gitlab-Token`.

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

    #[test]
    fn a_wrong_signature_counts_more_than_a_good_token() {
        let mut headers = with(TOKEN, "a secret");
        headers.insert(SIGNATURE, "sha256=00".parse().unwrap());
        assert!(!is_good("a secret", &headers, b""));
    }
}
