// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The two places where this crate uses the `rsa` dependency, driven
//! through the public API with fixed values:
//!
//! * `cose_rs256` — `webauthn::cose::verify` with a `CoseKey::Rs256`:
//!   RSASSA-PKCS1-v1_5 signatures with SHA-256.
//! * `jwe_rsa_oaep` — `jwe::key_agreement::wrap_rsa_oaep` and
//!   `unwrap_rsa_oaep`: RSAES-OAEP with SHA-1, the JWE `RSA-OAEP` algorithm.
//!
//! The values in `vectors.rs` are the examples of RFC 7515 Appendix A.2,
//! RFC 7516 Appendix A.1 and RFC 7520 section 5.2, and a few signatures
//! computed from them. So each test states what the crate does with one
//! fixed input: what it accepts, what it refuses and with which error. A
//! change in any of these, for example after an update of the `rsa`
//! dependency, shows up as a failing test.

use std::fmt::Debug;

mod cose_rs256;
mod jwe_rsa_oaep;
mod vectors;

/// The verdict of a call that returned `Ok`.
const ACCEPTED: &str = "accepted";

/// The octets of a hexadecimal constant of `vectors.rs`.
fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("the constants of vectors.rs are hexadecimal text")
}

/// How a call ended, as text: [`ACCEPTED`], or the error with its variant
/// and its message as `Debug` prints them.
fn verdict<T, E: Debug>(result: Result<T, E>) -> String {
    match result {
        Ok(_) => ACCEPTED.to_string(),
        Err(error) => format!("{error:?}"),
    }
}

/// One line of a table of cases: what was tried, how it ended, how it is
/// expected to end.
struct Case {
    tried: &'static str,
    ended: String,
    expected: &'static str,
}

/// Fails with every case of the table that did not end as expected.
#[track_caller]
fn assert_cases(cases: &[Case]) {
    let different: Vec<String> = cases
        .iter()
        .filter(|case| case.ended != case.expected)
        .map(|case| {
            format!(
                "{}: ended as {}, expected {}",
                case.tried, case.ended, case.expected
            )
        })
        .collect();
    assert!(
        different.is_empty(),
        "{} of {} cases differ:\n{}",
        different.len(),
        cases.len(),
        different.join("\n")
    );
}
