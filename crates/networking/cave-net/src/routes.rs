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

/// The services, policies and flows that these routes store reach no kernel.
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
    no_pod_network()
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

#[derive(serde::Deserialize)]
struct CheckReq {
    src_pod: String,
    src_ns: String,
    dst_pod: String,
    dst_ns: String,
    dst_port: u16,
    /// `tcp`, `udp` or `sctp`; TCP when it is not given.
    #[serde(default)]
    protocol: Option<String>,
}

/// The answer comes from the rules that are loaded on this node, not from the
/// policies that were stored with the route for them.
#[cfg(target_os = "linux")]
async fn check_policy(State(s): State<Arc<NetState>>, Json(req): Json<CheckReq>) -> Response {
    use crate::pod_network::{Connection, NetworkError, PodRef, PortProtocol};
    let Some(network) = s.network() else {
        return no_pod_network();
    };
    let protocol = match req.protocol.map(|p| p.to_ascii_lowercase()).as_deref() {
        None | Some("tcp") => PortProtocol::Tcp,
        Some("udp") => PortProtocol::Udp,
        Some("sctp") => PortProtocol::Sctp,
        Some(_) => return refuse(StatusCode::BAD_REQUEST, "the protocol is tcp, udp or sctp"),
    };
    let connection = Connection {
        from: PodRef {
            namespace: req.src_ns,
            name: req.src_pod,
        },
        to: PodRef {
            namespace: req.dst_ns,
            name: req.dst_pod,
        },
        protocol,
        port: req.dst_port,
    };
    let name = |allowed: bool| {
        if allowed {
            FlowVerdict::Allowed
        } else {
            FlowVerdict::Denied
        }
    };
    match network.check(connection).await {
        Ok(verdict) => Json(serde_json::json!({
            "verdict": name(verdict.allowed),
            "ipv4": verdict.ipv4.map(name),
            "ipv6": verdict.ipv6.map(name),
            "egress_checked": verdict.egress_checked,
            "ingress_checked": verdict.ingress_checked,
        }))
        .into_response(),
        Err(e @ NetworkError::UnknownPod(_)) => refuse(StatusCode::NOT_FOUND, &e.to_string()),
        Err(e @ NetworkError::NotAnswered(_)) => refuse(StatusCode::CONFLICT, &e.to_string()),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(not(target_os = "linux"))]
async fn check_policy(Json(_): Json<CheckReq>) -> Response {
    no_pod_network()
}

fn no_pod_network() -> Response {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "the pod network of this node is not running",
    )
}
