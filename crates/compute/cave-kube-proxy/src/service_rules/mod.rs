// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The addresses of services on a node: ClusterIP, node ports, external
//! addresses and those of a load balancer lead to the endpoints of the
//! service. What each kind of service does is that of kube-proxy
//! (kubernetes/kubernetes v1.36.0, pkg/proxy, Apache-2.0).
//!
//! [`run`] watches services, EndpointSlices and the node and keeps one table
//! of nftables up to date. It does not use the other modules of this crate.
//! `docs/services-and-names.md` says what a node needs.

mod cluster;
mod config;
mod flows;
mod health;
mod http;
mod nft;
mod plan;
mod run;
mod table;

pub use config::ServiceRulesConfig;
pub use run::{clean_up, rights, run};

use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ServiceRulesError {
    #[error("{name:?} cannot be the name of a table: letters, digits and _, a letter first")]
    TableName { name: String },
    #[error("the mark {mark:#x} has to be one bit")]
    Mark { mark: u32 },
    #[error("nft is missing (package nftables); it is not in {looked_in}")]
    ProgramMissing { looked_in: String },
    #[error("cannot open {path}: {source}")]
    LockFile {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("another program keeps the rules of this node; it holds {path}")]
    Locked { path: PathBuf },
    #[error("cannot run nft: {source}")]
    Start { source: std::io::Error },
    #[error("nft did not end within {after:?}")]
    Timeout { after: Duration },
    #[error("a part of the program ended; see the log")]
    Ended,
    #[error("nft refused the rules: {message}")]
    Refused { message: String },
    #[error("cannot listen on {address}: {source}")]
    Listen {
        address: std::net::SocketAddr,
        source: std::io::Error,
    },
}
