// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cavectl` finds the token that the server on the same computer keeps, and
//! takes neither this one nor one that it is given to any other address than
//! that of the server it is told to ask. What it has to show is in one header.
//!
//! Every test runs the program against servers of its own, which write down
//! what they are asked.

mod advice;
mod asked;
mod sent;
mod server;
