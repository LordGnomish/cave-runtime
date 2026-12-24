// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The first start of `cave-runtime`: a person who has just built it runs it
//! without any setting, and it works, for that computer only.
//!
//! Every test runs the program itself, with a home folder of its own and on a
//! port the system picks.
#![cfg(unix)]

mod address;
#[allow(dead_code)]
mod browser;
mod health;
mod local_token;
mod metrics;
mod server;
mod signing_key;
mod temporary_files;
