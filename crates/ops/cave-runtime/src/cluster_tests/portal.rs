// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Clients that show a certificate, built where the features of all crates come
//! together: the portal reads the cluster with the administrator's kubeconfig,
//! and the gateway builds its client for a service that asks for one.

use super::Running;
use cave_portal::admin::runtime_client::{WireOutcome, probe_data_dir_for_runtime};
use cave_portal::admin::state::AdminState;
use cave_portal::admin::types::TenantId;
use serde_json::json;
use std::fs;

#[tokio::test]
async fn the_portal_reads_from_the_cluster() {
    let cluster = Running::new().await;
    // `init` was asked for any port, so the file does not have the one it is.
    let file = cluster.folder.path().join("kubeconfig/admin.kubeconfig");
    let text = fs::read_to_string(&file).unwrap();
    let port = cluster.ports.apiserver.port();
    fs::write(
        &file,
        text.replace("127.0.0.1:0", &format!("127.0.0.1:{port}")),
    )
    .unwrap();

    let pod = json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web-of-the-cluster", "namespace": "default"},
        "spec": {"containers": [{"name": "web", "image": "example.com/web:1"}]},
    });
    let pods = cluster.api("/api/v1/namespaces/default/pods");
    let made = cluster.administrator().post(pods).json(&pod).send().await;
    assert_eq!(made.unwrap().status(), 201);

    let state = AdminState::seeded();
    let wired = probe_data_dir_for_runtime(&state, Some(cluster.folder.path()));
    assert_eq!(wired, WireOutcome::Wired);

    let platform = TenantId::system();
    state.materialise_kubelet_pods(&platform).await.unwrap();
    state.materialise_scheduler_nodes(&platform).await.unwrap();
    state.materialise_net_endpoints(&platform).await.unwrap();
    state
        .materialise_keda_scaled_objects(&platform)
        .await
        .unwrap();
    let pods = state.kubelet_pods.read().unwrap();
    let names: Vec<_> = pods.iter().map(|pod| pod.pod_name.as_str()).collect();
    assert_eq!(names, ["web-of-the-cluster"]);
}

#[tokio::test]
async fn the_gateway_builds_a_client_with_a_certificate() {
    let cluster = Running::new().await;
    let read = |name: &str| fs::read_to_string(cluster.folder.path().join(name)).unwrap();
    let (certificate, key, ca) = (
        read("pki/peer.crt"),
        read("pki/peer.key"),
        read("pki/ca.crt"),
    );
    cave_gateway::tls::build_mtls_client(&certificate, &key, Some(&ca)).unwrap();
}
