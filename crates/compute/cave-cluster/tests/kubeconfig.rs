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
    let state = Arc::new(ClusterState::default());
    // No route makes a cluster yet; the store can know one.
    let request = r#"{"name": "one", "kubernetes_version": "1.38", "region": "eu-west-1"}"#;
    let request = serde_json::from_str(request).unwrap();
    let id = state.store.create(request, "test").unwrap().id.to_string();
    let app = router(state);

    let get = Request::get("/api/cluster/clusters/one/kubeconfig");
    let answer = app.oneshot(get.body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(answer.status(), 200);
    let text = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
    let text = String::from_utf8(text.unwrap().to_vec()).unwrap();
    assert!(text.contains("server: https://one."), "{text}");
    assert!(text.contains("name: one-admin"), "{text}");
    assert!(!text.contains(&id) && !text.contains("token"), "{text}");
}
