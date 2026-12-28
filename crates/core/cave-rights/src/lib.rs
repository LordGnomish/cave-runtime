// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may do what, as functions without state.
//!
//! They get the facts and give the answer. Reading a token or an object,
//! holding the tables and answering the request is left to those who ask.

#![forbid(unsafe_code)]

pub mod access;
pub mod routes;
pub mod rules;
