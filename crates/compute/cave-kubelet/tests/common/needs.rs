// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a test needs from the computer it runs on.
//!
//! A test that cannot run where it is says so in one line. The line goes to
//! standard error itself and not through `eprintln!`, whose output the test
//! harness keeps to itself for a test that passes.

use std::io::Write;

/// Whether the caller runs as root. If not, the line that the test is left
/// out is written.
pub fn root(test: &str) -> bool {
    let is_root = nix::unistd::geteuid().is_root();
    if !is_root {
        left_out(test, "it needs root");
    }
    is_root
}

pub fn left_out(test: &str, why: &str) {
    let line = format!("LEFT OUT {test}: {why}\n");
    std::io::stderr().write_all(line.as_bytes()).unwrap();
}
