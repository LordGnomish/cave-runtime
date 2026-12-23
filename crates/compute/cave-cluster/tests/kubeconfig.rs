// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The kubeconfig of a cluster says where the cluster is. This server has no
//! key that the cluster knows, so it gives out no credential.

use axum::body::Body;
use axum::http::Request;
use cave_cluster::{ClusterState, router};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn a_kubeconfig_has_no_credential_that_nobody_has_issued() {
    let app = router(Arc::new(ClusterState::default()));
    let body = r#"{"name": "one", "kubernetes_version": "1.30", "region": "eu-west-1"}"#;
    let create = Request::post("/api/cluster/clusters")
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let answer = app.clone().oneshot(create).await.unwrap();
    let created = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
    let created: serde_json::Value = serde_json::from_slice(&created.unwrap()).unwrap();
    let id = created["id"].as_str().expect("the id of the cluster");

    let get = Request::get("/api/cluster/clusters/one/kubeconfig");
    let answer = app.oneshot(get.body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(answer.status(), 200);
    let text = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
    let text = String::from_utf8(text.unwrap().to_vec()).unwrap();
    assert!(text.contains("server: https://one."), "{text}");
    assert!(text.contains("name: one-admin"), "{text}");
    assert!(!text.contains(id) && !text.contains("token"), "{text}");
}
