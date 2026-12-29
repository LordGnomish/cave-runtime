// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Ported in part from cilium/cilium, Apache-2.0: Copyright Authors of Cilium
//! Cilium-parity batch.
//!
//! Ports the Cilium model surface that ztunnel/waypoint/HBONE in
//! `cave-mesh` *integrate with* but don't themselves implement:
//!
//! * [`identity`] — numeric per-label-set identity allocator
//!   (`pkg/identity/cache/local.go`).
//! * [`l7policy`] — `CiliumNetworkPolicy` L7 evaluator covering HTTP
//!   (`pkg/policy/api/l7.go`), gRPC, DNS allow-lists and FQDN policy.
//! * [`clustermesh`] — multi-cluster identity exchange + service announce
//!   (`pkg/clustermesh/clustermesh.go`).
//! * [`hubble`] — flow log emission + drop-reason classification +
//!   topology graph (`pkg/hubble/parser/parser.go`).
//! * [`l7proxy`] — HTTP filter chain + mTLS terminate via SPIFFE
//!   (`pkg/proxy/proxy.go`).
//!
//! Every type carries a [`Cite`] pointing at the upstream symbol it ports;
//! every test in this subtree carries a `Cite` and a `TenantId` via the
//! module-local [`crate::cilium_test_ctx`] macro.

pub mod types;

pub mod access_log;
pub mod act;
pub mod agent_api;
pub mod allocator;
pub mod arp_announce;
pub mod auth;
pub mod bandwidth;
pub mod bgp;
pub mod bgp_types;
pub mod binary_cites;
pub mod bpf_dump;
pub mod bpf_loader;
pub mod bpfmaps;
pub mod cec;
pub mod cilium_node;
pub mod class_resolver;
pub mod cluster_pool_refill;
pub mod clustermesh;
pub mod clustermesh_ext;
pub mod cni_chain;
pub mod config_watcher;
pub mod conn_test;
pub mod conntrack;
pub mod controller;
pub mod defaults;
pub mod dns_proxy;
pub mod egress;
pub mod endpoint;
pub mod endpoint_mgr;
pub mod endpoint_regen;
pub mod envoy;
pub mod envoy_bootstrap;
pub mod external_workload;
pub mod fqdn;
pub mod gateway_filters;
pub mod health;
pub mod hubble;
pub mod hubble_ext;
pub mod hubble_metrics;
pub mod id_coord;
pub mod identity;
pub mod idiom_map;
pub mod ingress;
pub mod ipam;
pub mod ipcache;
pub mod ipmasq;
pub mod ipsec;
pub mod ipv6;
pub mod k8s_handlers;
pub mod kafka;
pub mod key_rotation;
pub mod kpr;
pub mod kv_identity;
pub mod l2_announce;
pub mod l7policy;
pub mod l7proxy;
pub mod label_resolver;
pub mod lb;
pub mod lb_ext;
pub mod lrp;
pub mod maglev;
pub mod maps_gc;
pub mod metrics;
pub mod nat;
pub mod net_types;
pub mod node_mgr;
pub mod nodediscovery;
pub mod operator;
pub mod option;
pub mod policy;
pub mod policy_trace;
pub mod proxy_health;
pub mod readiness;
pub mod recorder;
pub mod reserved_ids;
pub mod selector_cache;
pub mod services;
pub mod sock_lb;
pub mod srv6;
pub mod status;
pub mod tunnel;
pub mod wireguard;
pub mod xds;
pub mod ztunnel;

pub use types::{Cite, TenantId, UPSTREAM_VERSION};
