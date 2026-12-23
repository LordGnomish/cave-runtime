// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

/// Who is asked about names outside of the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upstream {
    /// The `nameserver` lines of a file. It is read again when it changes.
    ResolvConf(PathBuf),
    Servers(Vec<SocketAddr>),
    /// Nobody. Such questions are answered with a failure.
    None,
}

#[derive(Debug, Clone)]
pub struct ClusterDnsConfig {
    /// Addresses for UDP and TCP. Port 0 takes a free one, the same for both.
    /// Everybody who reaches one of them can ask, so on a node with a network
    /// of its own these are addresses of the cluster, not `0.0.0.0`.
    pub listen: Vec<SocketAddr>,
    /// Address for `/ready` and `/health`.
    pub http_listen: Option<SocketAddr>,
    /// The domain of the cluster.
    pub zone: String,
    /// Where this server is reached, for the NS record of the zone. Without
    /// any, the addresses in `listen` that name one host.
    pub addresses: Vec<IpAddr>,
    /// How long an answer about the cluster can be kept, in seconds.
    pub ttl: u32,
    /// Whether `10-0-0-1.<namespace>.pod.<zone>` leads to 10.0.0.1. It is not
    /// checked that there is such a pod.
    pub pods_by_address: bool,
    pub upstream: Upstream,
    /// The port of the servers in a `resolv.conf`.
    pub upstream_port: u16,
    /// How long one name server has for an answer. The whole question takes
    /// at most three times as long.
    pub upstream_timeout: Duration,
    /// How many answers from outside are kept.
    pub cache_entries: usize,
    pub limits: Limits,
}

impl ClusterDnsConfig {
    pub fn new(listen: Vec<SocketAddr>) -> Self {
        Self {
            listen,
            http_listen: None,
            zone: "cluster.local".into(),
            addresses: Vec::new(),
            ttl: 5,
            pods_by_address: false,
            upstream: Upstream::ResolvConf("/etc/resolv.conf".into()),
            upstream_port: 53,
            upstream_timeout: Duration::from_millis(1500),
            cache_entries: 10_000,
            limits: Limits::default(),
        }
    }
}

/// What clients can hold at a time. A client is an address. All pods of a
/// node can have the same one when their packets are masqueraded, so the
/// numbers leave room for that. Every connection and every question that
/// waits is an open file of the process, and often it can have 1024.
#[derive(Debug, Clone)]
pub struct Limits {
    pub connections: usize,
    pub connections_of_a_client: usize,
    /// Questions that wait for a name server outside.
    pub questions: usize,
    pub questions_of_a_client: usize,
    /// The bytes of the answers that wait until a client takes them.
    pub waiting_bytes: usize,
    pub waiting_bytes_of_a_client: usize,
    /// How long a TCP connection has for the next whole question.
    pub idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 200,
            connections_of_a_client: 100,
            questions: 256,
            questions_of_a_client: 128,
            waiting_bytes: 32 << 20,
            waiting_bytes_of_a_client: 4 << 20,
            idle: Duration::from_secs(10),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_client_has_a_part_of_everything() {
        let limits = Limits::default();
        for (all, of_a_client) in [
            (limits.connections, limits.connections_of_a_client),
            (limits.questions, limits.questions_of_a_client),
            (limits.waiting_bytes, limits.waiting_bytes_of_a_client),
        ] {
            assert!(of_a_client * 4 <= all, "{of_a_client} of {all}");
        }
    }
}
