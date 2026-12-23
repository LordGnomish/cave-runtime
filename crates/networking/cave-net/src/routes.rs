// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! REST API routes for networking.

use crate::dataplane::NetState;
use crate::models::*;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use std::sync::Arc;

pub fn create_router(state: Arc<NetState>) -> Router {
    Router::new()
        .route("/api/net/health", get(health))
        .route("/api/net/pods", get(list_pods))
        .route(
            "/api/net/services",
            get(list_services).post(register_service),
        )
        .route("/api/net/services/{ns}/{name}", delete(remove_service))
        .route("/api/net/policies", get(list_policies).post(apply_policy))
        .route("/api/net/policies/{ns}/{name}", delete(remove_policy))
        .route("/api/net/flows", get(list_flows))
        .route("/api/net/check", post(check_policy))
        .with_state(state)
}

/// Services, policies and flows are kept here and reach no kernel.
async fn health(State(s): State<Arc<NetState>>) -> Json<serde_json::Value> {
    #[cfg(target_os = "linux")]
    let running = s.network().is_some();
    #[cfg(not(target_os = "linux"))]
    let running = {
        let _ = s;
        false
    };
    Json(serde_json::json!({
        "module": "cave-net",
        "status": "ok",
        "upstream": "cilium",
        "pod_network": if running { "running" } else { "not running" },
        "in_memory_only": ["services", "network-policies", "flows"],
    }))
}

/// The pods that are attached to the network of this node. They get their
/// addresses from the kubelet, so there is no route that gives one out.
async fn list_pods(State(s): State<Arc<NetState>>) -> Response {
    #[cfg(target_os = "linux")]
    if let Some(network) = s.network() {
        return Json(network.list().await).into_response();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = s;
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "the pod network of this node is not running",
    )
}

fn refuse(status: StatusCode, reason: &str) -> Response {
    (status, Json(serde_json::json!({ "error": reason }))).into_response()
}

async fn list_services(State(s): State<Arc<NetState>>) -> Json<Vec<ServiceEntry>> {
    Json(s.services.iter().map(|r| r.value().clone()).collect())
}

async fn register_service(
    State(s): State<Arc<NetState>>,
    Json(svc): Json<ServiceEntry>,
) -> (StatusCode, Json<ServiceEntry>) {
    s.register_service(svc.clone());
    (StatusCode::CREATED, Json(svc))
}

async fn remove_service(
    State(s): State<Arc<NetState>>,
    Path((ns, name)): Path<(String, String)>,
) -> StatusCode {
    s.remove_service(&name, &ns);
    StatusCode::OK
}

async fn list_policies(State(s): State<Arc<NetState>>) -> Json<Vec<NetworkPolicy>> {
    Json(s.policies.iter().map(|r| r.value().clone()).collect())
}

async fn apply_policy(
    State(s): State<Arc<NetState>>,
    Json(policy): Json<NetworkPolicy>,
) -> (StatusCode, Json<NetworkPolicy>) {
    s.apply_policy(policy.clone());
    (StatusCode::CREATED, Json(policy))
}

async fn remove_policy(
    State(s): State<Arc<NetState>>,
    Path((ns, name)): Path<(String, String)>,
) -> StatusCode {
    s.remove_policy(&name, &ns);
    StatusCode::OK
}

async fn list_flows(State(s): State<Arc<NetState>>) -> Json<Vec<FlowRecord>> {
    Json(s.flows.iter().map(|r| r.value().clone()).collect())
}

/// What the model says is not what happens to a packet, so it is no answer.
async fn check_policy() -> Response {
    refuse(
        StatusCode::NOT_IMPLEMENTED,
        "network policies are not enforced on this node: every connection is let through",
    )
}
