// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Wire bytes in: fixed message images through `parse_message`, observed by
//! writing the accepted message back with `encode_message`. This is the path
//! every listener takes for a request and the forward plugin takes in both
//! directions. The tests name no type of the DNS library.

mod pin_wire_in_cases;

use cave_dns::error::DnsError;
use cave_dns::protocol::message::{encode_message, parse_message};
use pin_wire_in_cases::Expect;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the crate makes of one image: the bytes written back, or the error.
fn outcome(input: &[u8]) -> Result<String, DnsError> {
    let message = parse_message(input)?;
    Ok(hex(&encode_message(&message)?))
}

#[test]
fn fixed_images_are_accepted_or_refused_as_pinned() {
    let cases = pin_wire_in_cases::cases();
    assert_eq!(cases.len(), 28);
    let mut differing = Vec::new();
    for case in &cases {
        let got = outcome(&case.input);
        let as_pinned = match (&case.expect, &got) {
            (Expect::Same, Ok(written)) => *written == hex(&case.input),
            (Expect::Bytes(expected), Ok(written)) => *written == hex(expected),
            // The error is a protocol error; its text only reaches the log.
            (Expect::Refused, Err(DnsError::Protocol(_))) => true,
            _ => false,
        };
        if !as_pinned {
            differing.push(format!(
                "{}: input {} gave {got:?}",
                case.name,
                hex(&case.input)
            ));
        }
    }
    assert!(differing.is_empty(), "{differing:#?}");
}
