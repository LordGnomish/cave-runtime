// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! cave-cri — Container Runtime Interface.
//!
//! What containerd does for a kubelet, in Rust:
//! - OCI image pull from registries, for the platform of this computer
//! - Root filesystem assembly via overlayfs
//! - Full container lifecycle (create, start, stop, kill, delete), see
//!   [`runtime::ContainerEngine`]
//!
//! Namespaces, cgroups and everything else that needs the kernel are the
//! business of an OCI runtime (`runc`, `crun` or `youki`), a program that
//! has to be installed; [`oci_runtime`] says how it is found. A small
//! process stays with every container, see [`monitor`].
//!
//! ## API — 42 endpoints (100% containerd CRI parity)
//!
//! ```text
//! GET    /api/cri/health
//! GET    /api/cri/version
//! GET    /api/cri/status
//! GET    /api/cri/stats
//! GET    /api/cri/events
//! GET    /api/cri/metrics
//!
//! POST   /api/cri/containers
//! GET    /api/cri/containers
//! GET    /api/cri/containers/{id}
//! PUT    /api/cri/containers/{id}
//! DELETE /api/cri/containers/{id}
//! POST   /api/cri/containers/{id}/start
//! POST   /api/cri/containers/{id}/stop
//! POST   /api/cri/containers/{id}/kill
//! POST   /api/cri/containers/{id}/pause
//! POST   /api/cri/containers/{id}/unpause
//! POST   /api/cri/containers/{id}/exec
//! POST   /api/cri/containers/{id}/attach
//! POST   /api/cri/containers/{id}/checkpoint
//! POST   /api/cri/containers/{id}/restore
//! GET    /api/cri/containers/{id}/logs
//! GET    /api/cri/containers/{id}/stats
//! GET    /api/cri/containers/{id}/processes
//!
//! POST   /api/cri/images/pull
//! GET    /api/cri/images
//! GET    /api/cri/images/{reference}
//! DELETE /api/cri/images/{reference}
//! POST   /api/cri/images/{reference}/tag
//! GET    /api/cri/images/{reference}/history
//!
//! POST   /api/cri/sandboxes
//! GET    /api/cri/sandboxes
//! GET    /api/cri/sandboxes/{id}
//! DELETE /api/cri/sandboxes/{id}
//! GET    /api/cri/sandboxes/{id}/stats
//!
//! POST   /api/cri/snapshots
//! GET    /api/cri/snapshots
//! DELETE /api/cri/snapshots/{id}
//! GET    /api/cri/snapshots/{id}/mounts
//! GET    /api/cri/snapshots/{id}/usage
//!
//! POST   /api/cri/network/attach
//! POST   /api/cri/network/detach
//! GET    /api/cri/network/status
//! ```

#![forbid(unsafe_code)]

mod archive;
pub mod auth;
mod bundle;
pub mod cgroup;
pub mod cgroup_v2;
mod containment;
pub mod content;
pub mod criu;
pub mod diff;
pub mod error;
mod files;
pub mod health;
mod image_user;
pub mod introspection;
pub mod layers;
pub mod leases;
pub mod log_v2;
pub mod logs;
pub mod manifest_list;
pub mod models;
pub mod monitor;
mod names;
pub mod namespace;
pub mod oci_runtime;
pub mod oci_spec;
pub mod oom_watcher;
pub mod paths;
pub mod pod_sandbox;
pub mod pull_progress;
pub mod registry;
pub mod rootfs;
pub mod routes;
pub mod runtime;
pub mod runtime_handler;
pub mod sandbox;
/// k8s-cri push batch2 2026-05-13: Windows + FreeBSD sandbox
/// runners. Mirrors `pkg/cri/server/podsandbox/sandbox_run_other.go`.
/// State machine + path layout + spec validation are platform-
/// independent (tests run on every host); the real syscall layer
/// (`jail_create` / `CreateJobObjectW` / HCS) belongs to the
/// runtime backend.
pub mod sandbox_other;
mod seccomp;
pub mod state_machine;
pub mod stats;
pub mod store;
pub mod streaming;
pub mod transport;
pub mod userns;

#[cfg(test)]
mod upstream_tests;

#[cfg(test)]
mod parity_tests;

use routes::CriState;
use runtime::{ContainerEngine, EngineOptions};
use std::sync::Arc;

/// Initialize cave-cri state. The containers are those in the folders
/// [`EngineOptions::from_env`] names; whoever calls this is started again as
/// the monitor of every container, so its `main` has to begin with
/// [`monitor::run_if_requested`].
pub fn new_state() -> Arc<CriState> {
    let engine = ContainerEngine::new(EngineOptions::from_env());
    Arc::new(CriState::new(engine, paths::image_cache_dir()))
}

/// Create the axum router for cave-cri.
pub fn router(state: Arc<CriState>) -> axum::Router {
    routes::create_router(state)
}

/// Calculate parity against the local source tree at compile-time crate root.
pub fn calculate_parity() -> Result<cave_kernel::parity::ParityReport, String> {
    cave_kernel::parity::calculate_from_str(
        include_str!("../parity.manifest.toml"),
        env!("CARGO_MANIFEST_DIR"),
    )
    .map_err(|e| e.to_string())
}
