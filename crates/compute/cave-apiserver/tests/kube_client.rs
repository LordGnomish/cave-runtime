// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The server with a client that is not ours: the `kube` crate, with the types
//! of `k8s-openapi`, over HTTP.

use futures::{StreamExt, TryStreamExt};
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{
    ConfigMap, Namespace, Node, PersistentVolumeClaim, Pod, Secret, Service, ServiceAccount,
};
use k8s_openapi::api::networking::v1::Ingress;
use k8s_openapi::api::rbac::v1::{ClusterRole, ClusterRoleBinding, Role, RoleBinding};
use kube::api::{
    Api, DeleteParams, EvictParams, ListParams, Patch, PatchParams, PostParams, WatchEvent,
    WatchParams,
};
use kube::runtime::wait::{await_condition, conditions};
use kube::runtime::{watcher, WatchStreamExt};
use kube::{Client, Config, Resource, ResourceExt};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::time::Duration;

/// In a build of several crates rustls has two providers, and one has to be
/// named. `ring` is the one `kube` comes with.
#[allow(deprecated)]
async fn client() -> Client {
    // All crates together have two TLS providers, and the client wants one named.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = cave_apiserver::router(cave_apiserver::new_state());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::try_from(Config::new(url.parse().unwrap())).unwrap()
}

fn object<K: DeserializeOwned>(json: Value) -> K {
    serde_json::from_value(json).unwrap()
}

fn pod(name: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": name, "labels": { "app": name } },
        "spec": { "containers": [{ "name": "main", "image": "registry.example.com/web:1" }] },
    })
}

fn deployment(name: &str) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment", "metadata": { "name": name },
        "spec": {
            "replicas": 2, "selector": { "matchLabels": { "app": name } },
            "template": { "metadata": { "labels": { "app": name } }, "spec": pod(name)["spec"] },
        },
    })
}

fn api_code(error: kube::Error) -> u16 {
    match error {
        kube::Error::Api(status) => status.code,
        other => panic!("{other:?}"),
    }
}

/// Creates, reads, lists, watches, patches, applies and deletes one object.
async fn all_verbs<K>(api: Api<K>, manifest: Value)
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Serialize + Debug + Send + 'static,
{
    let kind = K::kind(&()).to_string();
    let sent: K = object(manifest.clone());
    let name = sent.name_unchecked();
    let before = api.list(&ListParams::default()).await.unwrap();
    let version = before.metadata.resource_version.unwrap();
    let mut events = api
        .watch(&WatchParams::default().timeout(20), &version)
        .await
        .unwrap()
        .boxed();

    let created = api.create(&PostParams::default(), &sent).await.unwrap();
    assert!(
        created.uid().is_some() && created.creation_timestamp().is_some(),
        "{kind}"
    );
    assert_eq!(
        api_code(api.create(&PostParams::default(), &sent).await.unwrap_err()),
        409,
        "{kind}"
    );
    let read = api.get(&name).await.unwrap();
    assert_eq!(json!(read), json!(created), "{kind}");
    let listed = api
        .list(&ListParams::default().fields(&format!("metadata.name={name}")))
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1, "{kind}");
    assert_eq!(
        json!(listed.items[0].meta()),
        json!(created.meta()),
        "{kind}"
    );

    let patch = json!({ "metadata": { "annotations": { "example.com/note": "patched" } } });
    let patched = api
        .patch(&name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .unwrap();
    assert_eq!(
        patched.annotations()["example.com/note"],
        "patched",
        "{kind}"
    );

    let mut config = manifest;
    config["metadata"]["labels"]["applied"] = json!("yes");
    let applied = api
        .patch(
            &name,
            &PatchParams::apply("test").force(),
            &Patch::Apply(&config),
        )
        .await
        .unwrap();
    assert_eq!(applied.labels()["applied"], "yes", "{kind}");
    assert_eq!(
        applied.annotations()["example.com/note"],
        "patched",
        "{kind}"
    );
    let managers: Vec<_> = applied
        .managed_fields()
        .iter()
        .filter_map(|m| m.manager.clone())
        .collect();
    assert!(
        managers.contains(&"test".to_string()),
        "{kind}: {managers:?}"
    );

    let mut replaced = applied.clone();
    replaced
        .labels_mut()
        .insert("replaced".into(), "yes".into());
    let replaced = api
        .replace(&name, &PostParams::default(), &replaced)
        .await
        .unwrap();
    assert_eq!(replaced.labels()["replaced"], "yes", "{kind}");
    let refused = api
        .replace(&name, &PostParams::default(), &applied)
        .await
        .unwrap_err();
    assert_eq!(api_code(refused), 409, "{kind}");

    api.delete(&name, &DeleteParams::default()).await.unwrap();
    assert_eq!(api_code(api.get(&name).await.unwrap_err()), 404, "{kind}");

    let mut seen = Vec::new();
    while seen.last() != Some(&"deleted") {
        let event = tokio::time::timeout(Duration::from_secs(10), events.try_next())
            .await
            .expect(&kind);
        let (event, object) = match event.unwrap().expect(&kind) {
            WatchEvent::Added(object) => ("added", object),
            WatchEvent::Modified(object) => ("modified", object),
            WatchEvent::Deleted(object) => ("deleted", object),
            other => panic!("{kind}: {other:?}"),
        };
        assert_eq!(object.name_unchecked(), name, "{kind}");
        seen.push(event);
    }
    assert_eq!(
        seen,
        ["added", "modified", "modified", "modified", "deleted"],
        "{kind}"
    );
}

#[tokio::test]
async fn every_verb_for_the_kinds_of_an_application() {
    let client = client().await;
    let namespaced = |json: Value| json;
    let rbac = "rbac.authorization.k8s.io";
    let meta = |name: &str| json!({ "name": name, "labels": { "app": "web" } });
    let rules = json!([{ "apiGroups": [""], "resources": ["pods"], "verbs": ["get"] }]);

    let mut unscheduled = pod("web");
    unscheduled["metadata"] = meta("web");
    all_verbs::<Pod>(Api::default_namespaced(client.clone()), unscheduled).await;
    all_verbs::<Node>(
        Api::all(client.clone()),
        namespaced(json!({
            "apiVersion": "v1", "kind": "Node", "metadata": meta("node-a"),
            "status": { "capacity": { "cpu": "4", "memory": "8Gi" } },
        })),
    )
    .await;
    let mut web = deployment("web");
    web["metadata"] = meta("web");
    all_verbs::<Deployment>(Api::default_namespaced(client.clone()), web.clone()).await;
    web["kind"] = json!("ReplicaSet");
    all_verbs::<ReplicaSet>(Api::default_namespaced(client.clone()), web).await;
    all_verbs::<Service>(Api::default_namespaced(client.clone()), json!({
        "apiVersion": "v1", "kind": "Service", "metadata": meta("web"),
        "spec": { "selector": { "app": "web" }, "ports": [{ "port": 80, "targetPort": "http" }] },
    })).await;
    all_verbs::<ConfigMap>(Api::default_namespaced(client.clone()), json!({
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": meta("settings"), "data": { "a": "1" },
    })).await;
    all_verbs::<Secret>(Api::default_namespaced(client.clone()), json!({
        "apiVersion": "v1", "kind": "Secret", "metadata": meta("settings"), "data": { "a": "MQ==" },
    })).await;
    all_verbs::<ServiceAccount>(
        Api::default_namespaced(client.clone()),
        json!({
            "apiVersion": "v1", "kind": "ServiceAccount", "metadata": meta("web"),
        }),
    )
    .await;
    all_verbs::<Job>(
        Api::default_namespaced(client.clone()),
        json!({
            "apiVersion": "batch/v1", "kind": "Job", "metadata": meta("once"),
            "spec": { "template": { "spec": {
                "restartPolicy": "Never", "containers": [{ "name": "main", "image": "a:1" }] } } },
        }),
    )
    .await;
    all_verbs::<PersistentVolumeClaim>(Api::default_namespaced(client.clone()), json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": meta("data"),
        "spec": { "accessModes": ["ReadWriteOnce"], "resources": { "requests": { "storage": "1Gi" } } },
    })).await;
    all_verbs::<Ingress>(Api::default_namespaced(client.clone()), json!({
        "apiVersion": "networking.k8s.io/v1", "kind": "Ingress", "metadata": meta("web"),
        "spec": { "defaultBackend": { "service": { "name": "web", "port": { "number": 80 } } } },
    })).await;
    let api_version = format!("{rbac}/v1");
    all_verbs::<Role>(
        Api::default_namespaced(client.clone()),
        json!({
            "apiVersion": api_version, "kind": "Role", "metadata": meta("reader"), "rules": rules,
        }),
    )
    .await;
    all_verbs::<ClusterRole>(Api::all(client.clone()), json!({
        "apiVersion": api_version, "kind": "ClusterRole", "metadata": meta("reader"), "rules": rules,
    })).await;
    let subjects = json!([{ "kind": "User", "name": "jane", "apiGroup": rbac }]);
    all_verbs::<RoleBinding>(
        Api::default_namespaced(client.clone()),
        json!({
            "apiVersion": api_version, "kind": "RoleBinding", "metadata": meta("readers"),
            "subjects": subjects, "roleRef": { "apiGroup": rbac, "kind": "Role", "name": "reader" },
        }),
    )
    .await;
    all_verbs::<ClusterRoleBinding>(Api::all(client.clone()), json!({
        "apiVersion": api_version, "kind": "ClusterRoleBinding", "metadata": meta("readers"),
        "subjects": subjects, "roleRef": { "apiGroup": rbac, "kind": "ClusterRole", "name": "reader" },
    })).await;
}

#[tokio::test]
async fn a_pod_goes_from_its_manifest_to_its_end() {
    let client = client().await;
    let pods: Api<Pod> = Api::default_namespaced(client.clone());
    let created = pods
        .create(&PostParams::default(), &object(pod("web")))
        .await
        .unwrap();
    assert_eq!(created.status.unwrap().phase.as_deref(), Some("Pending"));

    // The scheduler.
    let binding = json!({
        "apiVersion": "v1", "kind": "Binding", "metadata": { "name": "web" },
        "target": { "kind": "Node", "name": "node-a" },
    });
    let request = http::Request::post("/api/v1/namespaces/default/pods/web/binding")
        .header("content-type", "application/json")
        .body(binding.to_string().into_bytes())
        .unwrap();
    let status: Value = client.request(request).await.unwrap();
    assert_eq!(status["status"], "Success");

    // The kubelet, which sees the pods of its node only.
    let of_node = ListParams::default().fields("spec.nodeName=node-a");
    assert_eq!(pods.list(&of_node).await.unwrap().items.len(), 1);
    let running = json!({ "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }],
        "containerStatuses": [{ "name": "main", "ready": true, "started": true, "restartCount": 0,
            "image": "a", "imageID": "a", "state": { "running": { "startedAt": "2026-01-01T00:00:00Z" } } }] } });
    pods.patch_status("web", &PatchParams::default(), &Patch::Strategic(&running))
        .await
        .unwrap();
    let wait = await_condition(pods.clone(), "web", conditions::is_pod_running());
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .unwrap()
        .unwrap();

    // Its owner, who does not wait for the end.
    let deleted = pods.delete("web", &DeleteParams::default()).await.unwrap();
    let deleted = deleted.left().expect("the pod still has its time");
    assert_eq!(deleted.meta().deletion_grace_period_seconds, Some(30));
    assert!(pods
        .get("web")
        .await
        .unwrap()
        .meta()
        .deletion_timestamp
        .is_some());
    // The kubelet again, after the containers have ended.
    pods.delete("web", &DeleteParams::default().grace_period(0))
        .await
        .unwrap();
    assert_eq!(api_code(pods.get("web").await.unwrap_err()), 404);
}

#[tokio::test]
async fn a_watcher_keeps_up_and_starts_again() {
    let client = client().await;
    let maps: Api<ConfigMap> = Api::default_namespaced(client.clone());
    let map = |name: &str| -> ConfigMap {
        object(json!({ "metadata": { "name": name, "labels": { "watched": "yes" } } }))
    };
    maps.create(&PostParams::default(), &map("before"))
        .await
        .unwrap();
    let config = watcher::Config::default()
        .labels("watched=yes")
        .page_size(1);
    let mut stream = watcher(maps.clone(), config).applied_objects().boxed();
    let mut next = async || {
        let next = tokio::time::timeout(Duration::from_secs(10), stream.try_next()).await;
        next.unwrap().unwrap().unwrap().name_unchecked()
    };
    assert_eq!(next().await, "before");
    maps.create(&PostParams::default(), &map("after"))
        .await
        .unwrap();
    assert_eq!(next().await, "after");
}

#[tokio::test]
async fn lists_come_in_pages_of_one_moment() {
    let client = client().await;
    let maps: Api<ConfigMap> = Api::default_namespaced(client);
    for i in 0..5 {
        let map = object(json!({ "metadata": { "name": format!("m{i}") } }));
        maps.create(&PostParams::default(), &map).await.unwrap();
    }
    let first = maps.list(&ListParams::default().limit(2)).await.unwrap();
    assert_eq!(first.metadata.remaining_item_count, Some(3));
    // What happens in between is not in the pages that follow.
    maps.delete("m3", &DeleteParams::default()).await.unwrap();
    maps.create(
        &PostParams::default(),
        &object(json!({ "metadata": { "name": "m31" } })),
    )
    .await
    .unwrap();
    let mut names: Vec<String> = first.items.iter().map(|map| map.name_unchecked()).collect();
    let mut token = first.metadata.continue_;
    while let Some(next) = token.filter(|token| !token.is_empty()) {
        let page = maps
            .list(&ListParams::default().limit(2).continue_token(&next))
            .await
            .unwrap();
        assert_eq!(
            page.metadata.resource_version,
            first.metadata.resource_version
        );
        names.extend(page.items.iter().map(|map| map.name_unchecked()));
        token = page.metadata.continue_;
    }
    assert_eq!(names, ["m0", "m1", "m2", "m3", "m4"]);
}

#[tokio::test]
async fn a_scale_an_eviction_and_what_the_server_has() {
    let client = client().await;
    let deployments: Api<Deployment> = Api::default_namespaced(client.clone());
    deployments
        .create(&PostParams::default(), &object(deployment("web")))
        .await
        .unwrap();
    let scale = json!({ "spec": { "replicas": 5 } });
    let scale = deployments
        .patch_scale("web", &PatchParams::default(), &Patch::Merge(&scale))
        .await
        .unwrap();
    assert_eq!(scale.spec.unwrap().replicas, Some(5));
    assert_eq!(scale.status.unwrap().selector.as_deref(), Some("app=web"));
    assert_eq!(
        deployments.get("web").await.unwrap().spec.unwrap().replicas,
        Some(5)
    );

    let pods: Api<Pod> = Api::default_namespaced(client.clone());
    pods.create(&PostParams::default(), &object(pod("web")))
        .await
        .unwrap();
    pods.evict("web", &EvictParams::default()).await.unwrap();
    assert!(pods.get_opt("web").await.unwrap().is_none());

    let version = client.apiserver_version().await.unwrap();
    assert_eq!(
        (version.major.as_str(), version.minor.as_str()),
        ("1", "34")
    );
    for discovery in [
        kube::Discovery::new(client.clone()).run().await.unwrap(),
        kube::Discovery::new(client.clone())
            .run_aggregated()
            .await
            .unwrap(),
    ] {
        let mut kinds = BTreeMap::new();
        for group in discovery.groups() {
            for (resource, capabilities) in group.recommended_resources() {
                assert!(capabilities.supports_operation("watch"), "{resource:?}");
                kinds.insert(resource.kind, resource.plural);
            }
        }
        assert_eq!(kinds.len(), 32, "{kinds:?}");
        assert_eq!(kinds["NetworkPolicy"], "networkpolicies");
    }
}

#[tokio::test]
async fn a_name_can_be_left_to_the_server() {
    let client = client().await;
    let pods: Api<Pod> = Api::default_namespaced(client.clone());
    let mut manifest = pod("web");
    manifest["metadata"] = json!({ "generateName": "web-" });
    let mut names = Vec::new();
    for _ in 0..3 {
        let created: Pod = pods
            .create(&PostParams::default(), &object(manifest.clone()))
            .await
            .unwrap();
        names.push(created.name_unchecked());
    }
    names.sort();
    names.dedup();
    assert!(
        names.len() == 3 && names.iter().all(|n| n.len() == 9 && n.starts_with("web-")),
        "{names:?}"
    );
    let namespaces: Api<Namespace> = Api::all(client);
    let names: Vec<_> = namespaces.list(&ListParams::default()).await.unwrap().items;
    assert_eq!(names.len(), 4, "the namespaces that every cluster has");
}
