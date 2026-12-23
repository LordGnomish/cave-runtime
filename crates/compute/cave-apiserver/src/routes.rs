// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The router: the paths of Kubernetes, and a few of our own.

use crate::api::serve;
use crate::store::ResourceStore;
use axum::{routing::get, Json, Router};
use std::sync::Arc;

/// Serves `state`. The namespaces that every cluster has are created in it if
/// they are missing.
pub fn create_router(state: Arc<ResourceStore>) -> Router {
    serve::create_system_namespaces(&state);
    serve::finish_namespaces(&state);
    serve::router()
        .route("/api/apiserver/health", get(health))
        .route("/api/apiserver/parity", get(parity))
        .route("/healthz", get(ok))
        .route("/readyz", get(ok))
        .with_state(state)
}

async fn parity() -> Json<serde_json::Value> {
    match crate::calculate_parity() {
        Ok(report) => Json(serde_json::to_value(&report).unwrap_or_default()),
        Err(e) => Json(serde_json::json!({ "error": e })),
    }
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"module":"cave-apiserver","status":"ok","upstream":"kube-apiserver"}))
}

async fn ok() -> &'static str {
    "ok"
}
