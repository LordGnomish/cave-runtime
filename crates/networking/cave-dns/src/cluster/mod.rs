// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The names of the services of a cluster, after "Kubernetes DNS-Based
//! Service Discovery" 1.1.0 (kubernetes/dns, Apache-2.0). Where that leaves a
//! choice, the answers are those of the `kubernetes` plugin of CoreDNS 1.14.3
//! (Apache-2.0).
//!
//! [`run`] watches namespaces, services and EndpointSlices, answers for the
//! zone of the cluster and for the addresses in it, and passes every other
//! question on to the name servers of the node. It does not use the plugins
//! of this crate. `docs/services-and-names.md` says what a node needs.
#![warn(dead_code, unused_imports, unused_variables, unused_mut)]

mod answer;
mod config;
mod http;
mod names;
mod outside;
mod places;
mod serve;
mod watch;
mod wire;

pub use config::{ClusterDnsConfig, Limits, Upstream};
pub use serve::ClusterDns;
pub use watch::rights;

/// Why the server does not start.
#[derive(Debug, thiserror::Error)]
pub enum ClusterDnsError {
    #[error("the zone {zone:?} is not a name: {reason}")]
    Zone { zone: String, reason: String },
    #[error("there is no address to listen on")]
    NoAddress,
    #[error("a part of the server ended; see the log")]
    Ended,
    #[error("cannot listen on {address}: {source}")]
    Listen {
        address: std::net::SocketAddr,
        source: std::io::Error,
    },
}

/// Answers questions until `stop` is done. The client needs the [`rights`].
///
/// An apiserver that is away is no error: the server says over HTTP that it
/// is not ready until it has known everything once, and goes on with what it
/// knows afterwards.
pub async fn run(
    client: kube::Client,
    config: ClusterDnsConfig,
    stop: impl Future<Output = ()> + Send,
) -> Result<(), ClusterDnsError> {
    ClusterDns::bind(config).await?.run(client, stop).await
}
