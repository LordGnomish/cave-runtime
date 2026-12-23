// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! cave-kube-proxy — kube-proxy parity for Cave Runtime.
//!
//! [`service_rules`] watches the cluster and keeps the rules of a node: it is
//! the part that makes the addresses of services work.
//!
//! The other modules are a model in memory. They take services and endpoints
//! as values and return rules as text, lists of what to do, or numbers.
//! Nothing in this workspace loads that text into a kernel, runs `conntrack`
//! or opens a port for it, and `service_rules` does not use it.
//!
//! Multi-tenancy: every store, change tracker, allocator and proxier is
//! constructed against a `tenant_id`, mirroring cave-runtime's namespace
//! isolation model. Cross-tenant Service / NodePort visibility is forbidden.
//!
//! Upstream parity target: kubernetes/kubernetes v1.36.0.

pub mod conntrack;
pub mod endpoints;
pub mod error;
pub mod healthcheck;
pub mod iptables;
pub mod metrics;
pub mod nftables;
pub mod nodeport;
pub mod proxy_config;
pub mod service;
pub mod service_rules;
pub mod sync_runner;
pub mod topology;

pub use conntrack::{
    CapturedConntrack, ConntrackBackend, apply_conntrack_sysctls, flush_stale_cluster_ips,
    flush_stale_node_ports,
};
pub use endpoints::{EndpointInfo, EndpointSliceMap};
pub use error::{KubeProxyError, KubeProxyResult};
pub use healthcheck::HealthCheckServer;
pub use iptables::IptablesProxier;
pub use metrics::{KubeProxyMetrics, LatencyHistogram};
pub use nftables::NftablesProxier;
pub use nodeport::{DEFAULT_MAX_NODE_PORT, DEFAULT_MIN_NODE_PORT, NodePortAllocator};
pub use proxy_config::{DetectLocal, ProxyConfig, ProxyMode};
pub use service::{
    Cidr, Protocol, ServiceChangeTracker, ServicePortInfo, ServicePortName, SessionAffinity,
    TrafficPolicy,
};
pub use sync_runner::{BoundedFrequencyRunner, ProxySyncRunner};
pub use topology::{EndpointCategories, can_use_topology, categorize_endpoints};

pub const MODULE_NAME: &str = "kube-proxy";
