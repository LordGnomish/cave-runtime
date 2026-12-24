// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CAVE Cluster — Kubernetes cluster lifecycle management.
//!
//! Compatible with: Rancher, Cluster API, cluster management tooling
//!
//! What is here is the knowledge about clusters: their description, the versions
//! of Kubernetes and which can follow which, node pools, add-ons, tenants, roles
//! and policies, and the kubeconfig. Nothing makes, changes or removes a cluster
//! yet, and nothing backs one up: those routes answer 501.

pub mod addons;
pub mod cluster;
pub mod error;
pub mod health;
pub mod kubeconfig;
pub mod network;
pub mod nodepool;
pub mod rbac;
pub mod routes;
pub mod tenant;
pub mod version;

use axum::Router;
use std::sync::Arc;

pub use cluster::ClusterStore;
pub use error::{ClusterError, ClusterResult};

pub const MODULE_NAME: &str = "cluster";

/// Shared state for the cluster module.
pub struct ClusterState {
    pub store: Arc<ClusterStore>,
}

impl Default for ClusterState {
    fn default() -> Self {
        Self {
            store: Arc::new(ClusterStore::new()),
        }
    }
}

/// Build Axum router for cluster lifecycle API.
pub fn router(state: Arc<ClusterState>) -> Router {
    routes::create_router(state)
}
