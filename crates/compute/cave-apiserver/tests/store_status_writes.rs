// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A status write changes the status and nothing else, and a write to the main
//! resource does not change the status.
//!
//! The rule stands in the API conventions of Kubernetes ("Spec and Status":
//! "The PUT and POST verbs on objects MUST ignore the `status` values", and the
//! `/status` subresource) and in the documentation of custom resources ("Status
//! subresource": "`PUT` requests to the `/status` subresource take a custom
//! resource object and ignore changes to anything except the status stanza").

use cave_apiserver::error::ApiError;
use cave_apiserver::resources::{
    ContainerDef, Deployment, DeploymentSpec, DeploymentStatus, LabelSelector, ObjectMeta, Pod,
    PodSpec, PodStatus, PodTemplateSpec, Resource,
};
use cave_apiserver::store::{ResourceStore, WatchEventType};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::mpsc::TryRecvError;
use std::sync::Arc;
use std::time::{Duration, Instant};

const NS: &str = "default";

fn new_metadata(name: &str) -> ObjectMeta {
    let mut metadata = ObjectMeta::new(name, NS);
    metadata.resource_version = 0;
    metadata.labels.insert("app".into(), name.into());
    metadata
}

fn pod(name: &str) -> Resource {
    Resource::Pod(Pod {
        api_version: "v1".into(),
        kind: "Pod".into(),
        metadata: new_metadata(name),
        spec: PodSpec {
            node_name: Some("node-a".into()),
            ..PodSpec::default()
        },
        status: PodStatus {
            phase: "Pending".into(),
            ..PodStatus::default()
        },
    })
}

fn deployment(name: &str) -> Resource {
    Resource::Deployment(Deployment {
        api_version: "apps/v1".into(),
        kind: "Deployment".into(),
        metadata: new_metadata(name),
        spec: DeploymentSpec {
            selector: LabelSelector {
                match_labels: HashMap::from([("app".into(), name.into())]),
                ..LabelSelector::default()
            },
            template: PodTemplateSpec {
                metadata: ObjectMeta {
                    namespace: String::new(),
                    name: String::new(),
                    ..new_metadata(name)
                },
                spec: PodSpec {
                    containers: vec![ContainerDef {
                        name: "main".into(),
                        image: "registry.example.com/api:1".into(),
                        ..ContainerDef::default()
                    }],
                    ..PodSpec::default()
                },
            },
            ..DeploymentSpec::default()
        },
        status: DeploymentStatus::default(),
    })
}

fn as_json(resource: &Resource) -> Value {
    serde_json::to_value(resource).unwrap()
}

/// Serves `store` on a free port of 127.0.0.1; the address with `path` behind it.
async fn serve(store: &Arc<ResourceStore>, path: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = cave_apiserver::router(store.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    format!("http://{address}{path}")
}

async fn put(url: &str, body: &Value) -> (u16, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answer = client.put(url).json(body).send().await.unwrap();
    let code = answer.status().as_u16();
    (code, answer.json().await.unwrap())
}

/// Sends `sent` to the status route of the stored `kind`, and states that the
/// status in it arrives, these parts of its metadata, and nothing else.
async fn this_arrives(
    store: &Arc<ResourceStore>,
    kind: &str,
    path: &str,
    sent: Value,
    metadata: &[&str],
) {
    let name = sent["metadata"]["name"].as_str().unwrap();
    let before = as_json(&store.get(kind, NS, name).unwrap());
    let url = serve(store, path).await;
    let mut watch = store.subscribe();

    let (code, answer) = put(&url, &sent).await;
    assert_eq!(code, 200, "{answer}");

    let mut expected = before.clone();
    expected["status"] = sent["status"].clone();
    for field in metadata {
        assert_ne!(expected["metadata"][*field], sent["metadata"][*field]);
        expected["metadata"][*field] = sent["metadata"][*field].clone();
    }
    expected["metadata"]["resourceVersion"] = answer["metadata"]["resourceVersion"].clone();
    assert_ne!(expected["status"], before["status"]);
    assert_ne!(
        expected["metadata"]["resourceVersion"],
        before["metadata"]["resourceVersion"]
    );
    assert_eq!(answer, expected, "the answer");
    let stored = as_json(&store.get(kind, NS, name).unwrap());
    assert_eq!(stored, expected, "the stored object");
    let event = watch.try_recv().unwrap().expect("watchers are told");
    assert!(matches!(event.event_type, WatchEventType::Modified));
    assert_eq!(as_json(&event.resource), expected, "the event");
}

/// `resource` with something else in every part of its metadata that a client
/// can set, and without a version. Its uid stays: Kubernetes takes another one
/// for another object (`registry/rest/update.go`, `Preconditions`).
fn with_other_metadata(resource: &Resource) -> Value {
    let mut sent = as_json(resource);
    let metadata = &mut sent["metadata"];
    metadata["resourceVersion"] = json!("0");
    metadata["creationTimestamp"] = json!("2026-01-01T00:00:00Z");
    metadata["labels"] = json!({ "app": "another" });
    metadata["annotations"] = json!({ "note": "sent with the status" });
    metadata["finalizers"] = json!(["example.com/wait"]);
    metadata["ownerReferences"] = json!([{ "apiVersion": "v1", "kind": "Node", "name": "none",
        "uid": "00000000-0000-0000-0000-000000000001" }]);
    sent
}

/// The owners of a pod stay (`podStatusStrategy.PrepareForUpdate` in
/// pkg/registry/core/pod/strategy.go of kubernetes/kubernetes v1.34.0).
#[tokio::test]
async fn the_status_route_of_a_pod_changes_no_spec_and_no_owner() {
    let store = Arc::new(ResourceStore::new());
    let stored = store.create(pod("web")).unwrap();
    let mut sent = with_other_metadata(&stored);
    sent["spec"]["nodeName"] = json!("node-b");
    sent["spec"]["restartPolicy"] = json!("Never");
    sent["status"]["phase"] = json!("Running");
    sent["status"]["podIP"] = json!("192.0.2.7");
    sent["status"]["podIPs"] = json!([{ "ip": "192.0.2.7" }]);
    let path = "/api/v1/namespaces/default/pods/web/status";
    let metadata = ["labels", "annotations", "finalizers"];
    this_arrives(&store, "Pod", path, sent, &metadata).await;
}

/// The labels of a deployment stay (`deploymentStatusStrategy.PrepareForUpdate`
/// in pkg/registry/apps/deployment/strategy.go of kubernetes/kubernetes
/// v1.34.0).
#[tokio::test]
async fn the_status_route_of_a_deployment_changes_no_spec_and_no_label() {
    let store = Arc::new(ResourceStore::new());
    let stored = store.create(deployment("api")).unwrap();
    let mut sent = with_other_metadata(&stored);
    sent["spec"]["replicas"] = json!(9);
    sent["spec"]["selector"]["matchLabels"] = json!({ "app": "another" });
    sent["status"]["readyReplicas"] = json!(1);
    let path = "/apis/apps/v1/namespaces/default/deployments/api/status";
    let metadata = ["annotations", "finalizers", "ownerReferences"];
    this_arrives(&store, "Deployment", path, sent, &metadata).await;
}

#[tokio::test]
async fn a_status_write_that_names_another_version_is_refused() {
    let store = Arc::new(ResourceStore::new());
    let path = "/apis/apps/v1/namespaces/default/deployments/api/status";
    let url = serve(&store, path).await;
    let read = store.create(deployment("api")).unwrap();
    let mut other = as_json(&read);
    other["metadata"]["resourceVersion"] = json!("0");
    let written = store
        .update(serde_json::from_value(other).unwrap())
        .unwrap();

    let mut sent = as_json(&read);
    sent["status"]["readyReplicas"] = json!(1);
    let (code, status) = put(&url, &sent).await;
    assert_eq!(code, 409);
    assert_eq!(status["kind"], "Status");
    assert_eq!(status["reason"], "Conflict");
    assert_eq!(
        status["details"],
        json!({ "name": "api", "group": "apps", "kind": "deployments" })
    );
    assert_eq!(
        status["message"],
        "Operation cannot be fulfilled on deployments.apps \"api\": the object has been modified; \
         please apply your changes to the latest version and try again"
    );
    let stored = as_json(&store.get("Deployment", NS, "api").unwrap());
    assert_eq!(stored, as_json(&written));
}

#[tokio::test]
async fn a_status_write_to_an_object_that_is_not_there_is_not_found() {
    let store = Arc::new(ResourceStore::new());
    let path = "/api/v1/namespaces/default/pods/web/status";
    let (code, status) = put(&serve(&store, path).await, &as_json(&pod("web"))).await;
    assert_eq!(code, 404);
    assert_eq!(status["kind"], "Status");
    assert_eq!(status["reason"], "NotFound");
    assert_eq!(status["message"], "pods \"web\" not found");
    assert_eq!(store.count("Pod"), 0);
}

#[test]
fn a_write_to_the_main_resource_does_not_change_the_status() {
    let store = ResourceStore::new();
    store.create(pod("web")).unwrap();
    let Resource::Pod(mut sent) = pod("web") else {
        unreachable!()
    };
    sent.spec.restart_policy = "Never".into();
    sent.status.phase = "Running".into();
    let Resource::Pod(written) = store.update(Resource::Pod(sent)).unwrap() else {
        unreachable!()
    };
    assert_eq!(written.spec.restart_policy, "Never");
    assert_eq!(written.status.phase, "Pending");
}

// ── The scale route: one number of the main resource ──────────────────────────

const SCALE: &str = "/apis/apps/v1/namespaces/default/deployments/api/scale";

fn scale(version: &Value, replicas: u32) -> Value {
    json!({
        "apiVersion": "autoscaling/v1",
        "kind": "Scale",
        "metadata": { "name": "api", "namespace": NS, "resourceVersion": version },
        "spec": { "replicas": replicas },
        "status": { "replicas": 0 }
    })
}

#[tokio::test]
async fn the_scale_route_changes_the_replicas_only_and_answers_with_the_new_version() {
    let store = Arc::new(ResourceStore::new());
    let before = as_json(&store.create(deployment("api")).unwrap());
    let (code, answer) = put(&serve(&store, SCALE).await, &scale(&json!("0"), 3)).await;
    assert_eq!(code, 200, "{answer}");
    assert_eq!(answer["spec"]["replicas"], 3);

    let stored = as_json(&store.get("Deployment", NS, "api").unwrap());
    // The names and the version of the object; a scale has no labels
    // (`pkg/registry/apps/deployment/storage`, `scaleFromDeployment`).
    for field in [
        "name",
        "namespace",
        "uid",
        "resourceVersion",
        "creationTimestamp",
    ] {
        let of_the_object = &stored["metadata"][field];
        assert_eq!(&answer["metadata"][field], of_the_object, "{field}");
    }
    let mut expected = before.clone();
    expected["spec"]["replicas"] = json!(3);
    // The spec has changed (`deployment/strategy.go`, `PrepareForUpdate`).
    expected["metadata"]["generation"] = json!(2);
    expected["metadata"]["resourceVersion"] = stored["metadata"]["resourceVersion"].clone();
    assert_ne!(expected["metadata"], before["metadata"]);
    assert_eq!(stored, expected);
}

#[tokio::test]
async fn a_scale_that_names_another_version_is_refused() {
    let store = Arc::new(ResourceStore::new());
    let created = as_json(&store.create(deployment("api")).unwrap());
    let url = serve(&store, SCALE).await;
    let read = &created["metadata"]["resourceVersion"];

    let (code, _) = put(&url, &scale(read, 3)).await;
    assert_eq!(code, 200);
    let (code, status) = put(&url, &scale(read, 5)).await;
    assert_eq!(code, 409, "{status}");
    assert_eq!(status["reason"], "Conflict");
    let stored = as_json(&store.get("Deployment", NS, "api").unwrap());
    assert_eq!(stored["spec"]["replicas"], 3);
}

/// How long a scale takes at most while somebody else writes without a pause. It
/// is a fraction of a second if the lock of the store gives whoever waits a turn.
const LONGEST: Duration = Duration::from_secs(5);

/// Without a version the count goes over whatever is there: another writer in
/// between is no reason to refuse it or to let it wait, and what that one wrote
/// stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scale_without_a_version_is_never_refused_and_undoes_nothing() {
    let store = Arc::new(ResourceStore::new());
    store.create(deployment("api")).unwrap();
    let url = serve(&store, SCALE).await;

    // Another writer counts in an annotation for as long as the requests take:
    // until `requests` is dropped, at the end or when an assertion fails.
    let (requests, over) = std::sync::mpsc::channel::<()>();
    let counting = store.clone();
    let counter = tokio::task::spawn_blocking(move || {
        let mut counted = 0;
        while matches!(over.try_recv(), Err(TryRecvError::Empty)) {
            change(&counting, "Deployment", "api", |read| {
                let Resource::Deployment(api) = read else {
                    unreachable!()
                };
                let count = api.metadata.annotations.entry("count".into());
                let count = count.or_insert_with(|| "0".into());
                *count = (count.parse::<u64>().unwrap() + 1).to_string();
            });
            counted += 1;
        }
        counted
    });
    for replicas in 1..=100 {
        let sent = Instant::now();
        let (code, answer) = put(&url, &scale(&json!("0"), replicas)).await;
        let took = sent.elapsed();
        assert_eq!(code, 200, "{answer}");
        assert_eq!(answer["spec"]["replicas"], replicas);
        assert!(took < LONGEST, "scale {replicas} took {took:?}");
    }
    drop(requests);
    let counted: u64 = counter.await.unwrap();

    let stored = as_json(&store.get("Deployment", NS, "api").unwrap());
    assert_eq!(stored["spec"]["replicas"], 100);
    let count = &stored["metadata"]["annotations"]["count"];
    assert_eq!(count, &json!(counted.to_string()));
}

// ── Three writers of one pod ──────────────────────────────────────────────────

/// Reads, changes and writes until no other writer came in between.
fn change(store: &ResourceStore, kind: &str, name: &str, change: impl Fn(&mut Resource)) {
    loop {
        let mut read = store.get(kind, NS, name).unwrap();
        change(&mut read);
        match store.update(read) {
            Ok(_) => return,
            Err(ApiError::Conflict(_)) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
}

fn change_pod(store: &ResourceStore, set: impl Fn(&mut Pod)) {
    change(store, "Pod", "web", |read| match read {
        Resource::Pod(pod) => set(pod),
        other => panic!("expected a Pod, got {other:?}"),
    });
}

/// The person who applies a pod, the scheduler that writes the node and the
/// kubelet that reports the status write one object at the same time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_writers_of_the_spec_and_of_the_status_do_not_undo_each_other() {
    for round in 0..20 {
        let store = Arc::new(ResourceStore::new());
        let Resource::Pod(mut unscheduled) = pod("web") else {
            unreachable!()
        };
        unscheduled.spec.node_name = None;
        store.create(Resource::Pod(unscheduled)).unwrap();
        let path = "/api/v1/namespaces/default/pods/web/status";
        let url = serve(&store, path).await;

        let person = store.clone();
        let person = tokio::task::spawn_blocking(move || {
            for step in 0..500 {
                change_pod(&person, |pod| {
                    pod.metadata.labels.insert("step".into(), step.to_string());
                });
            }
        });
        let scheduler = store.clone();
        let scheduler = tokio::task::spawn_blocking(move || {
            change_pod(&scheduler, |pod| pod.spec.node_name = Some("node-a".into()));
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        // The kubelet sends what it knows about the pod, as a patch: a whole
        // pod would bring its metadata of that time along.
        for step in 0..10 {
            let report = json!({ "status": { "phase": format!("Running/{step}") } });
            let sent = client.patch(&url).body(report.to_string());
            let sent = sent.header("content-type", "application/merge-patch+json");
            assert_eq!(sent.send().await.unwrap().status(), 200, "round {round}");
        }
        person.await.unwrap();
        scheduler.await.unwrap();

        let stored = as_json(&store.get("Pod", NS, "web").unwrap());
        assert_eq!(stored["metadata"]["labels"]["step"], "499", "{round}");
        assert_eq!(stored["spec"]["nodeName"], "node-a", "round {round}");
        assert_eq!(stored["status"]["phase"], "Running/9", "round {round}");
    }
}
