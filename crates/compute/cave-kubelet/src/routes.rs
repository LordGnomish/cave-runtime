// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `/api/kubelet`: what is known of the node of this program.
//!
//! A pod gets to a node through the apiserver. The calls that would make,
//! start or stop one here say so and do nothing.

use crate::agent::{self, KubeletState};
use crate::models::*;
use axum::{
    extract::State,
    http::StatusCode,
    routing::{delete, get, post},
    Json, Router,
};
use std::sync::Arc;

pub fn create_router(state: Arc<KubeletState>) -> Router {
    Router::new()
        .route("/api/kubelet/health", get(health))
        .route("/api/kubelet/status", get(node_status))
        .route("/api/kubelet/pods", get(list_pods).post(not_here))
        .route("/api/kubelet/pods/{uid}/start", post(not_here))
        .route("/api/kubelet/pods/{uid}/stop", post(not_here))
        .route("/api/kubelet/pods/{uid}", delete(not_here))
        .with_state(state)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"module":"cave-kubelet","status":"ok","upstream":"kubelet"}))
}

async fn node_status(State(s): State<Arc<KubeletState>>) -> Json<NodeStatusReport> {
    Json(agent::node_status(&s))
}

/// The pods of the kubelet in this program, if there is one.
async fn list_pods(State(s): State<Arc<KubeletState>>) -> Json<Vec<ManagedPod>> {
    Json(s.pods())
}

async fn not_here() -> (StatusCode, Json<serde_json::Value>) {
    let why = "pods are made, changed and deleted through the apiserver; one with the name of a \
               node in `spec.nodeName` runs there";
    let body = serde_json::json!({ "error": why });
    (StatusCode::NOT_IMPLEMENTED, Json(body))
}
