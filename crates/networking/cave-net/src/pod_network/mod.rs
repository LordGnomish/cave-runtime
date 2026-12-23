// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The network of the pods of one node.

#![forbid(unsafe_code)]

mod bridge;
mod cni;
mod config;
mod error;
mod ledger;
mod netns;
mod node;
mod range;
mod rules;
mod tools;
mod types;

#[cfg(test)]
mod ledger_tests;

pub use config::NodeNetworkConfig;
pub use error::{NetworkError, Result};
pub use node::NodeNetwork;
pub use types::{Attachment, AttachmentState, Pod, PortMapping, PortProtocol, Provider};
