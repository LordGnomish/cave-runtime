// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The places where this crate uses the `p256`, `p384` and `p521`
//! dependencies, driven through the public API with fixed values:
//!
//! * `cose_es256` — `webauthn::cose::verify` with a `CoseKey::Es256`: ECDSA
//!   signatures on P-256 with SHA-256, in DER.
//! * `saml_signatures` — `saml::signature::sign` and `verify` with ECDSA
//!   keys on the three curves: signature values of two numbers of fixed
//!   length.
//! * `saml_keys` — the PEM forms of these keys, `saml::signing_ecdsa`.
//! * `jwe_ecdh_es` — `jwe::key_agreement::wrap_ecdh_es_a256kw` and
//!   `unwrap_ecdh_es_a256kw`: the JWE `ECDH-ES+A256KW` algorithm.
//!
//! The values in `vectors.rs` are the examples of RFC 6979 Appendix A.2 and
//! RFC 7518 Appendix C, and a few computed from them; `encode.rs` puts them
//! into DER and PEM. So each test states what the crate does with one fixed
//! input: what it accepts, what it refuses and with which error. A change in
//! any of these, for example after an update of the three dependencies,
//! shows up as a failing test.

use std::fmt::Debug;

mod cose_es256;
mod encode;
mod jwe_ecdh_es;
mod saml_keys;
mod saml_signatures;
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
    tried: String,
    ended: String,
    expected: String,
}

impl Case {
    fn new(
        tried: impl Into<String>,
        ended: impl Into<String>,
        expected: impl Into<String>,
    ) -> Self {
        Self {
            tried: tried.into(),
            ended: ended.into(),
            expected: expected.into(),
        }
    }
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
