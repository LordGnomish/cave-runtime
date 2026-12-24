// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! cave-net — eBPF-based pod networking.
//!
//! Reimplements Cilium CNI functionality:
//! - Pod IP allocation from CIDR
//! - Service discovery (ClusterIP routing)
//! - Network policy enforcement (default-deny, allow rules)
//! - Flow recording (Hubble-style observability)
//!
//! These parts are models in memory: they reach no kernel, and the addresses
//! they give out are on no interface. What does reach the kernel is
//! [`pod_network`]: it gives the pods of a node real interfaces.

pub mod dataplane;
pub mod models;
pub mod routes;

/// Cilium-parity batch (numeric identity allocator, L7 policy,
/// ClusterMesh, Hubble flow log + topology, L7 proxy redirect).
/// Pinned to cilium/cilium v1.20.6.
pub mod cilium;

/// 2026-05-14 eBPF userspace simulation. Closes the `behavioral_parity`
/// audit's deliberately-skipped BPF datapath test by providing a
/// deterministic userspace state-machine sim of Cilium's
/// `bpf_lxc.c` / `bpf_host.c` / `bpf/lib/conntrack.h` control
/// surfaces. Not a packet emulator — see `ebpf_sim/mod.rs`.
pub mod ebpf_sim;

/// The network of real pods on one node: addresses, a bridge, port mappings,
/// and the CNI plugins of an operator who has some.
#[cfg(target_os = "linux")]
pub mod pod_network;

use dataplane::NetState;
use std::sync::Arc;

pub fn new_state() -> Arc<NetState> {
    Arc::new(NetState::new())
}

pub fn router(state: Arc<NetState>) -> axum::Router {
    routes::create_router(state)
}
