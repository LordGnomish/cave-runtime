// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `cavectl` is made of. Its commands are in `main.rs`; each of them asks
//! for a route that the server has, and `routes_tests.rs` holds them to it.

/// The client of the server, with its token and the formats of its answers.
pub mod client;

/// The codes that the program ends with.
pub mod exit_code;

/// `cavectl apply`, `get`, `describe` and `delete` for the objects of
/// Kubernetes that the server has.
pub mod kube;

/// `cavectl user`: the people who can sign in to the server.
pub mod user;

pub use exit_code::ExitCode;
