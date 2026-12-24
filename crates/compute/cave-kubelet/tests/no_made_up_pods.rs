// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `/api/kubelet` says what is true: as long as no kubelet runs in this
//! program, there are no pods, and nobody can make one up.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let app = cave_kubelet::router(cave_kubelet::new_state());
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = app.oneshot(request).await.unwrap();
    let status = answer.status();
    let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
    let body = body.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn nobody_can_make_a_pod_up() {
    let pod = json!({"name": "web", "namespace": "shop", "containers": [["a", "app:v1"]]});
    let of_one = "/api/kubelet/pods/0f0e0d0c-0000-4000-8000-000000000001";
    for (method, path) in [
        ("POST", "/api/kubelet/pods".to_string()),
        ("POST", format!("{of_one}/start")),
        ("POST", format!("{of_one}/stop")),
        ("DELETE", of_one.to_string()),
    ] {
        let (status, body) = call(method, &path, pod.clone()).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{method} {path}");
        let why = body["error"].as_str().unwrap();
        assert!(why.contains("apiserver"), "{why}");
    }
    let (status, pods) = call("GET", "/api/kubelet/pods", json!({})).await;
    assert_eq!((status, pods), (StatusCode::OK, json!([])));
}

#[tokio::test]
async fn a_node_without_a_kubelet_is_not_ready() {
    let (status, node) = call("GET", "/api/kubelet/status", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(node["ready"], false);
    let conditions = node["conditions"].as_array().unwrap();
    let ready = conditions.iter().find(|c| c["condition_type"] == "Ready");
    assert_eq!(ready.unwrap()["status"], false);
    assert_eq!(node["pod_count"], 0);
    #[cfg(target_os = "linux")]
    {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap();
        let there = cpuinfo
            .lines()
            .filter(|l| l.starts_with("processor"))
            .count();
        assert_eq!(node["cpu_capacity_millicores"], there * 1000);
        assert!(node["memory_used_bytes"].as_u64().unwrap() > 0);
    }
    let (_, health) = call("GET", "/api/kubelet/health", json!({})).await;
    assert_eq!(health["module"], "cave-kubelet");
}
