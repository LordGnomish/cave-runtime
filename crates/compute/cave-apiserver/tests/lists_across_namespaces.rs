// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A namespaced resource is listed for one namespace under
//! `…/namespaces/<name>/<resource>` and for all of them under `…/<resource>`,
//! which is what `kubectl get <resource> -A` asks for ("Resource URIs" in the
//! Kubernetes API concepts).

use cave_apiserver::resources::{ConfigMap, ObjectMeta, Resource};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

const LISTS: &[(&str, &str)] = &[
    ("/api/v1/pods", "PodList"),
    ("/api/v1/services", "ServiceList"),
    ("/api/v1/configmaps", "ConfigMapList"),
    ("/api/v1/secrets", "SecretList"),
    ("/api/v1/serviceaccounts", "ServiceAccountList"),
    ("/api/v1/events", "EventList"),
    ("/api/v1/endpoints", "EndpointsList"),
    (
        "/api/v1/persistentvolumeclaims",
        "PersistentVolumeClaimList",
    ),
    ("/api/v1/resourcequotas", "ResourceQuotaList"),
    ("/api/v1/limitranges", "LimitRangeList"),
    ("/apis/apps/v1/deployments", "DeploymentList"),
    ("/apis/apps/v1/statefulsets", "StatefulSetList"),
    ("/apis/apps/v1/daemonsets", "DaemonSetList"),
    ("/apis/apps/v1/replicasets", "ReplicaSetList"),
    ("/apis/batch/v1/jobs", "JobList"),
    ("/apis/batch/v1/cronjobs", "CronJobList"),
    ("/apis/networking.k8s.io/v1/ingresses", "IngressList"),
    (
        "/apis/networking.k8s.io/v1/networkpolicies",
        "NetworkPolicyList",
    ),
    ("/apis/rbac.authorization.k8s.io/v1/roles", "RoleList"),
    (
        "/apis/rbac.authorization.k8s.io/v1/rolebindings",
        "RoleBindingList",
    ),
];

#[tokio::test]
async fn a_list_without_a_namespace_has_the_objects_of_all_of_them() {
    let store = cave_apiserver::new_state();
    for (name, namespace) in [("one", "default"), ("two", "demo")] {
        store
            .create(Resource::ConfigMap(ConfigMap {
                api_version: "v1".into(),
                kind: "ConfigMap".into(),
                metadata: ObjectMeta::new(name, namespace),
                data: HashMap::new(),
            }))
            .unwrap();
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = cave_apiserver::router(store);
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut missing = Vec::new();
    for (path, kind) in LISTS {
        let answer = reqwest::get(format!("{url}{path}")).await.unwrap();
        let status = answer.status();
        let list: Value = answer.json().await.unwrap_or_default();
        if list["kind"] != *kind {
            missing.push(format!("{path}: {status} {list}"));
            continue;
        }
        let names: BTreeSet<&str> = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|object| object["metadata"]["name"].as_str())
            .collect();
        let expected = if *kind == "ConfigMapList" {
            BTreeSet::from(["one", "two"])
        } else {
            BTreeSet::new()
        };
        assert_eq!(names, expected, "{path}");
    }
    assert!(missing.is_empty(), "\n{}", missing.join("\n"));
}
