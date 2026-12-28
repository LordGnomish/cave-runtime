// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! cave-etcd — Distributed key-value store.
//!
//! Reimplements etcd's v3 API with MVCC, watch, leases, transactions, auth,
//! cluster management, and maintenance endpoints.
//!
//! ## API (etcd v3 compatible — 35 endpoints)
//!
//! ```text
//! KV:
//!   POST /v3/kv/range         — get key or range
//!   POST /v3/kv/put           — put key-value
//!   POST /v3/kv/deleterange   — delete key or range
//!   POST /v3/kv/txn           — transaction (compare-and-swap)
//!   POST /v3/kv/compaction    — compact revision history
//!
//! Watch:
//!   POST /v3/watch            — create watch, returns watch_id
//!   GET  /v3/watch/stream     — SSE stream of watch events
//!
//! Lease:
//!   POST /v3/lease/grant      — create lease
//!   POST /v3/lease/revoke     — revoke lease
//!   POST /v3/lease/keepalive  — refresh lease TTL
//!   POST /v3/lease/timetolive — get remaining TTL
//!   GET  /v3/lease/leases     — list all leases
//!
//! Auth:
//!   POST /v3/auth/enable      — enable auth
//!   POST /v3/auth/disable     — disable auth
//!   POST /v3/auth/authenticate — get token
//!   POST /v3/auth/user/add    — add user
//!   POST /v3/auth/user/delete — delete user
//!   POST /v3/auth/user/get    — get user info
//!   POST /v3/auth/user/list   — list users
//!   POST /v3/auth/user/changepw — change password
//!   POST /v3/auth/role/add    — add role
//!   POST /v3/auth/role/delete — delete role
//!   POST /v3/auth/role/get    — get role + permissions
//!   POST /v3/auth/role/list   — list roles
//!
//! Maintenance:
//!   POST /v3/maintenance/status     — cluster status
//!   POST /v3/maintenance/alarm      — get/set alarms
//!   POST /v3/maintenance/defragment — defragment database
//!   POST /v3/maintenance/hash       — hash of KV store
//!   POST /v3/maintenance/snapshot   — create snapshot
//!
//! Cluster:
//!   POST /v3/cluster/member/add    — add member
//!   POST /v3/cluster/member/remove — remove member
//!   POST /v3/cluster/member/update — update member URLs
//!   POST /v3/cluster/member/list   — list members
//!
//! Other:
//!   GET  /v3/version          — etcd version
//!   GET  /api/etcd/health     — health check
//! ```

pub mod auth;
pub mod auth_token;
pub mod auth_v3;
pub mod b64;
pub mod balancer;
mod bolt;
pub mod cindex;
pub mod client;
pub mod client_v2;
pub mod cluster_status;
pub mod concurrency;
pub mod concurrency_extras;
mod crc32c;
pub mod defrag_scheduler;
pub mod election_rpc;
pub mod error;
pub mod grpc;
pub mod grpc_api;
pub mod kms;
pub mod kms_chain;
pub mod kms_v2;
mod kv;
pub mod lease_id_gen;
pub mod lock_manager;
pub mod maintenance;
pub mod maintenance_v2;
pub mod membership_audit;
pub mod membership_v2;
pub mod metrics;
pub mod models;
mod mvcc;
pub mod pb;
pub mod quota;
pub mod raft_bridge;
pub mod raft_joint_quorum;
pub mod rbac_deeper;
pub mod routes;
mod seal;
pub mod snap_db;
pub mod snapshot_stream;
pub mod snapshot_wire;
pub mod store;
mod through_raft;
pub mod version;
pub mod wal;
pub mod watch_filters;

#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod parity_tests;

use std::sync::Arc;
use store::KvStore;

/// Initialize cave-etcd state.
pub fn new_state() -> Arc<KvStore> {
    let store = Arc::new(KvStore::new());
    // Start lease expiry background task
    let bg_store = store.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
            bg_store.expire_leases();
        }
    });
    store
}

/// Create the axum router (single-node mode — writes apply directly
/// to the local `KvStore`). Multi-node deployments call
/// [`router_with_bridge`] instead so writes propose through Raft.
pub fn router(state: Arc<KvStore>) -> axum::Router {
    routes::create_router(state)
}

/// Create the axum router with an optional `RaftBridge`. When
/// `Some(bridge)` is passed the write handlers consult it before
/// mutating the local store; when `None` the behaviour is identical
/// to [`router`]. etcd's gRPC services are there too: this is the port that
/// etcd's own clients speak to.
pub fn router_with_bridge(
    state: Arc<KvStore>,
    bridge: Option<raft_bridge::SharedRaftBridge>,
) -> axum::Router {
    let services = grpc::Server::new(state.clone(), bridge.clone());
    routes::create_router_with_bridge(state, bridge).merge(services.routes())
}

/// Calculate parity against the local source tree at compile-time crate root.
pub fn calculate_parity() -> Result<cave_kernel::parity::ParityReport, String> {
    cave_kernel::parity::calculate_from_str(
        include_str!("../parity.manifest.toml"),
        env!("CARGO_MANIFEST_DIR"),
    )
    .map_err(|e| e.to_string())
}
