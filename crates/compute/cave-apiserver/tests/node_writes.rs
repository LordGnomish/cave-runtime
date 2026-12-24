// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a node changes of the objects that it may write. Follows
//! kubernetes/kubernetes v1.34.0, `admitNode` and `admitPodStatus` in
//! `plugin/pkg/admission/noderestriction/admission.go`.

use axum::body::Body;
use axum::http::{Method, Request};
use cave_apiserver::access::{Access, Decision, Identity};
use cave_apiserver::store::ResourceStore;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

const MERGE: &str = "application/merge-patch+json";
const LIST: &str = "application/json-patch+json";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
const APPLY: &str = "application/apply-patch+yaml";
const NODE: &str = "/api/v1/nodes/n1";
const STATUS: &str = "/api/v1/nodes/n1/status";
const POD: &str = "/api/v1/namespaces/default/pods/p/status";

struct Cluster {
    store: Arc<ResourceStore>,
    access: Access,
}

impl Cluster {
    fn new() -> Self {
        let store = cave_apiserver::new_state();
        let create = |object: Value| store.create(serde_json::from_value(object).unwrap());
        create(
            json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1", "labels": {
            "kubernetes.io/hostname": "n1", "node-role.kubernetes.io/worker": "", "zone": "a"}},
            "spec": {"taints": [{"key": "a", "effect": "NoSchedule"}]}}),
        )
        .unwrap();
        create(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "namespace": "default", "labels": {"app": "web"}},
            "spec": {"nodeName": "n1", "containers": [{"name": "c", "image": "a"}]}}))
        .unwrap();
        let access = Access::new(store.clone());
        Self { store, access }
    }

    /// The answer to a request of the node, or of an administrator.
    async fn sends(&self, node: bool, how: &str, path: &str, body: &Value) -> (u16, Value) {
        let (user, group) = if node {
            ("system:node:n1", "system:nodes")
        } else {
            ("admin", "system:masters")
        };
        let who = Identity {
            user: user.into(),
            groups: vec![group.into()],
        };
        let (method, kind) = match how {
            "PUT" => (Method::PUT, "application/json"),
            patch => (Method::PATCH, patch),
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", kind)
            .body(Body::from(body.to_string()))
            .unwrap();
        match self
            .access
            .decide(Some(&who), request.method(), request.uri())
        {
            Decision::Allowed => assert!(!node),
            Decision::AllowedTo(node) => {
                request.extensions_mut().insert(node);
            }
            _ => panic!("{path}"),
        }
        let app = cave_apiserver::router(self.store.clone());
        let answer = app.oneshot(request).await.unwrap();
        let code = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
        (code, serde_json::from_slice(&body.unwrap()).unwrap())
    }

    fn read(&self, kind: &str, namespace: &str, name: &str) -> Value {
        json!(self.store.get(kind, namespace, name).unwrap())
    }
}

#[tokio::test]
async fn a_node_reports_with_labels_that_are_its_own() {
    let cluster = Cluster::new();
    for (how, path, body) in [
        (
            STRATEGIC,
            STATUS,
            json!({"metadata": {"labels": {"kubernetes.io/arch": "amd64"}}}),
        ),
        (
            MERGE,
            STATUS,
            json!({"metadata": {"labels": {"kubernetes.io/hostname": "n1.example.com"}}}),
        ),
        (
            MERGE,
            NODE,
            json!({"metadata": {"labels": {"kubelet.kubernetes.io/a": "1", "own": "1"}}}),
        ),
        (
            MERGE,
            NODE,
            json!({"metadata": {"labels": {"a.node.kubernetes.io/b": "1", "zone": null}}}),
        ),
        (
            MERGE,
            STATUS,
            json!({"metadata": {"annotations": {"example.com/a": "1"}},
            "status": {"conditions": [{"type": "Ready", "status": "True"}]}}),
        ),
        // What it does not change is no change of it.
        (
            MERGE,
            NODE,
            json!({"metadata": {"labels": {"node-role.kubernetes.io/worker": ""}},
            "spec": {"taints": [{"key": "a", "effect": "NoSchedule"}]}}),
        ),
    ] {
        let (code, answer) = cluster.sends(true, how, path, &body).await;
        assert_eq!(code, 200, "{body}: {answer}");
    }
    let node = cluster.read("Node", "", "n1");
    assert_eq!(
        node["metadata"]["labels"],
        json!({"kubernetes.io/hostname": "n1.example.com", "node-role.kubernetes.io/worker": "",
            "kubernetes.io/arch": "amd64", "kubelet.kubernetes.io/a": "1", "own": "1",
            "a.node.kubernetes.io/b": "1"})
    );
    let mut whole = node.clone();
    whole["status"]["conditions"][0]["status"] = json!("False");
    for path in [NODE, STATUS] {
        whole["metadata"]["resourceVersion"] = json!("0");
        assert_eq!(
            cluster.sends(true, "PUT", path, &whole).await.0,
            200,
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_node_does_not_choose_what_is_run_on_it() {
    let cluster = Cluster::new();
    let before = cluster.read("Node", "", "n1");
    let mut without = before.clone();
    without["metadata"]["resourceVersion"] = json!("0");
    without["metadata"]["labels"]
        .as_object_mut()
        .unwrap()
        .remove("node-role.kubernetes.io/worker");
    let label = |key: &str, value: Value| json!({"metadata": {"labels": {key: value}}});
    let labels = "is not allowed to modify labels: ";
    let mut cases = vec![
        (
            "PUT",
            without,
            format!("{labels}node-role.kubernetes.io/worker"),
        ),
        (
            LIST,
            json!([{"op": "move", "from": "/metadata/labels/zone", "path": "/metadata/labels/node-role.kubernetes.io~1worker"}]),
            format!("{labels}node-role.kubernetes.io/worker"),
        ),
        (
            LIST,
            json!([{"op": "remove", "path": "/metadata/labels"}]),
            format!("{labels}node-role.kubernetes.io/worker"),
        ),
        (
            STRATEGIC,
            json!({"metadata": {"$patch": "replace", "name": "n1"}}),
            format!("{labels}node-role.kubernetes.io/worker"),
        ),
        (
            MERGE,
            json!({"metadata": {"ownerReferences": [{"apiVersion": "v1", "kind": "Pod", "name": "p",
                "uid": "00000000-0000-0000-0000-000000000001"}]}}),
            "node \"n1\" is not allowed to modify ownerReferences".into(),
        ),
    ];
    for key in [
        "node-role.kubernetes.io/control-plane",
        "node-restriction.kubernetes.io/a",
        "a.node-restriction.kubernetes.io/b",
        "kubernetes.io/a",
        "a.k8s.io/b",
    ] {
        cases.push((MERGE, label(key, json!("1")), format!("{labels}{key}")));
    }
    cases.push((
        APPLY,
        json!({"apiVersion": "v1", "kind": "Node", "metadata": {"labels": {"k8s.io/a": "1"}}}),
        format!("{labels}k8s.io/a"),
    ));
    for (how, body, why) in &cases {
        for path in [NODE, STATUS] {
            let path = if *how == APPLY {
                format!("{path}?fieldManager=kubelet&force=true")
            } else {
                path.into()
            };
            let (code, answer) = cluster.sends(true, how, &path, body).await;
            assert_eq!(code, 403, "{path} {body}: {answer}");
            let message = format!("nodes \"n1\" is forbidden: {why}");
            assert_eq!(answer["message"], json!(message), "{path} {body}");
        }
    }
    let taints = json!({"spec": {"taints": null}});
    let (code, answer) = cluster.sends(true, MERGE, NODE, &taints).await;
    let why = "nodes \"n1\" is forbidden: node \"n1\" is not allowed to modify taints";
    assert_eq!((code, &answer["message"]), (403, &json!(why)));
    assert_eq!(cluster.read("Node", "", "n1"), before);
    // Others are not asked.
    let (code, _) = cluster.sends(false, MERGE, NODE, &taints).await;
    assert_eq!(code, 200);
    let role = label("node-role.kubernetes.io/control-plane", json!(""));
    assert_eq!(cluster.sends(false, MERGE, STATUS, &role).await.0, 200);
}

#[tokio::test]
async fn a_node_does_not_choose_what_a_pod_is() {
    let cluster = Cluster::new();
    for body in [
        json!({"metadata": {"labels": {"app": "db"}}}),
        json!({"metadata": {"labels": null}, "status": {"phase": "Running"}}),
        json!({"metadata": {"labels": {"more": "1"}}}),
    ] {
        let (code, answer) = cluster.sends(true, MERGE, POD, &body).await;
        assert_eq!(code, 403, "{answer}");
        assert_eq!(
            answer["message"],
            "pods \"p\" is forbidden: node \"n1\" cannot update labels through pod status"
        );
        assert_eq!(cluster.sends(false, MERGE, POD, &body).await.0, 200);
        let back = json!({"metadata": {"labels": {"app": "web", "more": null}}});
        assert_eq!(cluster.sends(false, MERGE, POD, &back).await.0, 200);
    }
    let claims =
        json!({"status": {"resourceClaimStatuses": [{"name": "a", "resourceClaimName": "b"}]}});
    let (code, answer) = cluster.sends(true, MERGE, POD, &claims).await;
    assert_eq!(code, 403, "{answer}");
    let running = json!({"metadata": {"labels": {"app": "web"}}, "status": {"phase": "Running"}});
    assert_eq!(cluster.sends(true, MERGE, POD, &running).await.0, 200);
}
