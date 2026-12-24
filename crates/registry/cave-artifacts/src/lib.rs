// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Source: META — cave-artifacts crate root (consolidation, no single upstream)
//! cave-artifacts — consolidated artifact repository platform.
//!
//! Bundles best-of-breed upstream parities under one crate, mirroring the
//! cave-streams pattern of merging multiple upstream surfaces:
//! - `harbor` — container registry (Harbor v2 + Docker Registry V2 + OCI)
//! - `pulp`   — multi-format artifact repository (Pulp v3 — RPM/Deb/PyPI/etc.)
//! - `nexus`  — universal binary repository (Sonatype Nexus 3) — initial
//!              port: repository/component/asset/cleanup/routing + raw
//!              format end-to-end; remaining format adapters land later
//! - `cosign` — supply-chain signature module: ECDSA-P256 and
//!              the hybrid of Ed25519 and ML-DSA-65 (from cave-certs)
//!
//! Surfaces:
//! - [`ArtifactsState`] — combined module state graph
//! - [`router`]         — combined axum Router merging all sub-modules

pub mod core;
pub mod cosign;
pub mod harbor;
pub mod integrations;
pub mod nexus;
pub mod pulp;

use axum::{Json, Router, routing::get};
use harbor::storage::{LARGEST_LAYER, LONGEST_IDLE, RegistryStorage};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Combined state graph composing one Arc per upstream sub-module.
///
/// Each field is independently constructible and exposed publicly so callers
/// that only need one upstream (e.g. `cave-registry` alias re-export of harbor)
/// can build it in isolation without paying for the others.
pub struct ArtifactsState {
    pub harbor: Arc<harbor::RegistryState>,
    pub pulp: Arc<pulp::ArtifactsState>,
    pub nexus: Arc<nexus::NexusState>,
    pub cosign: Arc<cosign::CosignState>,
}

impl Default for ArtifactsState {
    fn default() -> Self {
        Self::with_harbor(harbor::RegistryState::default())
    }
}

impl ArtifactsState {
    /// With the layers that clients push in `folder`.
    pub fn in_folder(folder: PathBuf) -> Self {
        let storage = RegistryStorage::new(folder, LARGEST_LAYER);
        Self::with_harbor(harbor::RegistryState::with_storage(storage))
    }

    /// Ends uploads that nobody goes on with, for as long as this state is there.
    pub fn end_idle_uploads(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let storage = Arc::downgrade(&self.harbor.storage);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Some(storage) = storage.upgrade() else {
                    return;
                };
                let ended = storage.end_idle_uploads(LONGEST_IDLE).await;
                if ended > 0 {
                    tracing::info!(ended, "uploads that nobody went on with");
                }
            }
        })
    }

    fn with_harbor(harbor: harbor::RegistryState) -> Self {
        Self {
            harbor: Arc::new(harbor),
            pulp: Arc::new(pulp::ArtifactsState::default()),
            nexus: Arc::new(nexus::NexusState::default()),
            cosign: Arc::new(cosign::CosignState::default()),
        }
    }
}

/// Build the combined axum router (harbor ∪ pulp ∪ nexus ∪ cosign ∪ /api/artifacts/health).
pub fn router(state: Arc<ArtifactsState>) -> Router {
    harbor::router(Arc::clone(&state.harbor))
        .merge(pulp::router(Arc::clone(&state.pulp)))
        .merge(nexus::router(Arc::clone(&state.nexus)))
        .merge(cosign::router(Arc::clone(&state.cosign)))
        .merge(health_router())
}

pub const MODULE_NAME: &str = "artifacts";

fn health_router() -> Router {
    Router::new().route(
        "/api/artifacts/health",
        get(|| async {
            Json(serde_json::json!({
                "status": "ok",
                "module": MODULE_NAME,
                "subsystems": {
                    "harbor": harbor::MODULE_NAME,
                    "pulp":   pulp::MODULE_NAME,
                    "nexus":  nexus::MODULE_NAME,
                    "cosign": cosign::MODULE_NAME,
                }
            }))
        }),
    )
}
