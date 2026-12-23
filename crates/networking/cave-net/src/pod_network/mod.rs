// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The network of the pods of one node.

#![forbid(unsafe_code)]

mod error;
mod ledger;
mod range;
mod types;

#[cfg(test)]
mod ledger_tests;

pub use error::{NetworkError, Result};
pub use types::{Attachment, AttachmentState, Pod, PortMapping, PortProtocol, Provider};
