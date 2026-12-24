// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Large and unusual requests get an answer, and get it soon, and nobody else
//! waits for it.

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request};
use cave_apiserver::api::kinds::by_kind;
use cave_apiserver::resources::{ConfigMap, ObjectMeta, Resource};
use cave_apiserver::store::ResourceStore;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

const JSON: &str = "application/json";
const YAML: &str = "application/yaml";
const JSON_PATCH: &str = "application/json-patch+json";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
const APPLY: &str = "application/apply-patch+yaml";

const MAPS: &str = "/api/v1/namespaces/default/configmaps";
const PODS: &str = "/api/v1/namespaces/default/pods";

/// What a request may take. Each of them took many times as long, in a build
/// without optimizations and next to other tests.
const SOON: Duration = Duration::from_secs(20);

struct Server {
    router: axum::Router,
    store: Arc<ResourceStore>,
}

impl Server {
    fn new() -> Self {
        let store = cave_apiserver::new_state();
        let router = cave_apiserver::router(store.clone());
        Self { router, store }
    }

    async fn ask(
        &self,
        method: &str,
        path: &str,
        kind: &str,
        body: &str,
    ) -> (u16, HeaderMap, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", kind)
            .body(Body::from(body.to_string()))
            .unwrap();
        let from = Instant::now();
        let (parts, body) = self
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap()
            .into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        assert!(
            from.elapsed() < SOON,
            "{method} {path}: {:?}",
            from.elapsed()
        );
        let body = serde_json::from_slice(&body).unwrap();
        (parts.status.as_u16(), parts.headers, body)
    }

    async fn send(&self, method: &str, path: &str, kind: &str, body: &Value) -> (u16, Value) {
        let (code, _, body) = self.ask(method, path, kind, &body.to_string()).await;
        (code, body)
    }

    async fn create(&self, path: &str, object: Value) -> Value {
        let (code, answer) = self.send("POST", path, JSON, &object).await;
        assert_eq!(code, 201, "{}", answer["message"]);
        answer
    }
}

fn map(name: &str) -> Value {
    json!({ "metadata": { "name": name }, "data": { "a": "1" } })
}

fn nested(levels: usize) -> Value {
    (0..levels).fold(json!({}), |value, _| json!({ "a": value }))
}

#[tokio::test]
async fn a_json_patch_does_not_nest_a_value_without_an_end() {
    let server = Server::new();
    server.create(MAPS, map("a")).await;
    let one = format!("{MAPS}/a");
    let round = [
        json!({ "op": "add", "path": "/t", "value": nested(100) }),
        json!({ "op": "move", "from": "/x", "path": format!("/t{}/x", "/a".repeat(100)) }),
        json!({ "op": "move", "from": "/t", "path": "/x" }),
    ];
    let mut patch = vec![json!({ "op": "add", "path": "/x", "value": {} })];
    (0..200).for_each(|_| patch.extend(round.clone()));
    let (code, answer) = server.send("PATCH", &one, JSON_PATCH, &patch.into()).await;
    assert_eq!(code, 422, "{answer}");

    // Neither does it copy a value into itself.
    let copies = |times| -> Value {
        let mut patch = vec![json!({ "op": "add", "path": "/x", "value": { "a": "text" } })];
        for i in 0..times {
            patch.push(json!({ "op": "copy", "from": "/x", "path": format!("/x/b{i}") }));
        }
        patch.into()
    };
    let (code, answer) = server.send("PATCH", &one, JSON_PATCH, &copies(24)).await;
    assert_eq!(code, 422, "{answer}");
    let (code, answer) = server.send("PATCH", &one, JSON_PATCH, &copies(5)).await;
    assert_eq!(code, 200, "{answer}");

    // Whatever is moved by it within a long list.
    let list = json!({ "op": "add", "path": "/x", "value": vec![0; 1_000_000] });
    let mut patch = vec![list];
    patch.resize(10_000, json!({ "op": "add", "path": "/x/0", "value": 1 }));
    let (code, _) = server.send("PATCH", &one, JSON_PATCH, &patch.into()).await;
    assert_eq!(code, 422);
}

#[tokio::test]
async fn a_long_chain_of_owners_goes_with_its_first_one() {
    const LENGTH: usize = 3000;
    let server = Server::new();
    for policy in ["Background", "Foreground"] {
        let mut owner = Value::Null;
        for i in 0..LENGTH {
            let mut object = map(&format!("m{i}"));
            if i > 0 {
                object["metadata"]["ownerReferences"] = json!([{
                    "apiVersion": "v1", "kind": "ConfigMap", "name": format!("m{}", i - 1), "uid": owner,
                }]);
            }
            owner = server.create(MAPS, object).await["metadata"]["uid"].take();
        }
        let first = format!("{MAPS}/m0?propagationPolicy={policy}");
        let (code, answer) = server.send("DELETE", &first, JSON, &json!({})).await;
        assert_eq!(code, 200, "{answer}");
        assert_eq!(server.store.count("ConfigMap"), 0, "{policy}");
    }
}

/// The time grows with their number and not with its square.
#[tokio::test]
async fn many_go_with_one_owner() {
    const MANY: usize = 8000;
    let server = Server::new();
    let kind = by_kind("ConfigMap").unwrap();
    for policy in ["Background", "Foreground"] {
        let uid = server.create(MAPS, map("owner")).await["metadata"]["uid"].take();
        for i in 0..MANY {
            let below = json!({
                "apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {
                    "name": format!("m{i}"), "namespace": "default",
                    "uid": format!("00000000-0000-0000-0000-{i:012}"),
                    "ownerReferences": [{
                        "apiVersion": "v1", "kind": "ConfigMap", "name": "owner", "uid": uid,
                    }],
                },
            });
            let created = server
                .store
                .create_object(kind, below, false, |_, _| Ok(()));
            created.unwrap();
        }
        let one = format!("{MAPS}/owner?propagationPolicy={policy}");
        let (code, answer) = server.send("DELETE", &one, JSON, &json!({})).await;
        assert_eq!(code, 200, "{answer}");
        assert_eq!(server.store.count("ConfigMap"), 0, "{policy}");
    }
}

/// An owner that waits for something else is looked at once, however often it is
/// named.
#[tokio::test]
async fn an_owner_is_looked_at_once() {
    let server = Server::new();
    let mut owner = map("owner");
    owner["metadata"]["finalizers"] = json!(["example.com/hold"]);
    let data = (0..20_000).map(|i| (format!("k{i}"), "x".into()));
    owner["data"] = data.collect::<serde_json::Map<_, _>>().into();
    let uid = server.create(MAPS, owner).await["metadata"]["uid"].take();
    let named = json!({ "apiVersion": "v1", "kind": "ConfigMap", "name": "owner", "uid": uid });
    let mut below = map("below");
    below["metadata"]["ownerReferences"] = vec![named; 8000].into();
    server.create(MAPS, below).await;
    for name in ["owner", "below"] {
        let one = format!("{MAPS}/{name}");
        let (code, answer) = server.send("DELETE", &one, JSON, &json!({})).await;
        assert_eq!(code, 200, "{answer}");
    }
    assert_eq!(server.store.count("ConfigMap"), 1, "the owner is held");
}

#[tokio::test]
async fn an_answer_does_not_name_every_mistake() {
    let server = Server::new();
    let pod =
        json!({ "metadata": { "name": "a" }, "spec": { "containers": vec![json!({}); 20_000] } });
    let (code, answer) = server.send("POST", PODS, JSON, &pod).await;
    assert_eq!(code, 422);
    let causes = answer["details"]["causes"].as_array().unwrap().len();
    assert!((10..=200).contains(&causes), "{causes}");
    let message = answer["message"].as_str().unwrap();
    assert!(message.contains("spec.containers[0].name: Required value"));

    // The same for fields that nobody knows, by their number and their size.
    let mut object = map("b");
    for i in 0..5_000 {
        object[format!("{i}-{}", "x".repeat(100))] = 1.into();
    }
    let (code, headers, _) = server.ask("POST", MAPS, JSON, &object.to_string()).await;
    assert_eq!(code, 201);
    let all = headers.get_all("warning").iter();
    let size: usize = all.map(|warning| warning.len()).sum();
    assert!((1000..8 * 1024).contains(&size), "{size}");
    let mut deep = json!({});
    for i in 0..100_000 {
        deep[format!("{i}")] = 1.into();
    }
    let mut object = map("c");
    object["x".repeat(1_000_000)] = deep;
    server.create(MAPS, object).await;
}

/// Aliases of YAML are written out, so a short text can stand for a long one.
#[tokio::test]
async fn yaml_does_not_stand_for_more_than_a_body_can_have() {
    let server = Server::new();
    let yaml = format!(
        "metadata: {{ name: a }}\nlong: &long {}\nlist: [{}]\n",
        "x".repeat(10_000),
        vec!["*long"; 3000].join(", ")
    );
    let (code, _, answer) = server.ask("POST", MAPS, YAML, &yaml).await;
    assert_eq!(code, 400, "{answer}");
    let one = format!("{MAPS}/a?fieldManager=a");
    let (code, _, answer) = server.ask("PATCH", &one, APPLY, &yaml).await;
    assert_eq!(code, 400, "{answer}");

    let short = "metadata: { name: a, labels: &l { a: b } }\ndata: *l\n";
    let (code, _, answer) = server.ask("POST", MAPS, YAML, short).await;
    assert_eq!(code, 201, "{answer}");
}

/// The time grows with the size and not with its square.
#[tokio::test]
async fn long_lists_are_merged_soon() {
    const LENGTH: usize = 12_000;
    let server = Server::new();
    let finalizers: Vec<String> = (0..LENGTH).map(|i| format!("example.com/f{i}")).collect();
    let config = json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": { "name": "a", "finalizers": finalizers },
    });
    let one = format!("{MAPS}/a");
    for (manager, expected) in [("a", 201), ("b", 200)] {
        let path = format!("{one}?fieldManager={manager}");
        let (code, _) = server.send("PATCH", &path, APPLY, &config).await;
        assert_eq!(code, expected);
    }
    let (code, _) = server.send("PATCH", &one, STRATEGIC, &config).await;
    assert_eq!(code, 200);

    let conditions: Vec<Value> = (0..LENGTH)
        .map(|i| json!({ "type": format!("T{i}"), "status": "True" }))
        .collect();
    let mut node = json!({ "metadata": { "name": "n" } });
    server.create("/api/v1/nodes", node.clone()).await;
    node["status"] = json!({ "conditions": conditions });
    for _ in 0..2 {
        let status = "/api/v1/nodes/n/status";
        let (code, _) = server.send("PATCH", status, STRATEGIC, &node).await;
        assert_eq!(code, 200);
    }
}

/// Whoever works on one object keeps nobody from the others, and works on the
/// last state of it.
#[test]
fn a_change_is_made_while_others_write() {
    let store = cave_apiserver::new_state();
    let kind = by_kind("ConfigMap").unwrap();
    let object = |name: &str| {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, "default"),
            data: HashMap::new(),
        })
    };
    store.create(object("a")).unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    let others = store.clone();
    std::thread::spawn(move || {
        let mut times = 0;
        let changed = others.change_object(kind, "default", "a", false, |live, _| {
            times += 1;
            if times == 1 {
                others.create(object("b")).unwrap();
                let mut a = others.get("ConfigMap", "default", "a").unwrap();
                a.metadata_mut()
                    .labels
                    .insert("from".into(), "another".into());
                others.update(a).unwrap();
            }
            let mut new = Value::clone(live);
            new["data"] = json!({ "a": "1" });
            Ok::<_, ()>(new)
        });
        let _ = tell.send(changed.unwrap().unwrap());
    });
    let changed = told.recv_timeout(SOON).expect("nobody waits for ever");
    assert_eq!(changed["data"]["a"], "1");
    assert_eq!(changed["metadata"]["labels"]["from"], "another");
    assert!(store.get("ConfigMap", "default", "b").is_ok());
}

/// The size that etcd takes (`--max-request-bytes`), 1.5 MiB.
#[tokio::test]
async fn an_object_has_a_size_that_can_be_stored() {
    const PART: usize = 200 * 1024;
    let server = Server::new();
    let annotated = |name: &str| {
        let mut object = map(name);
        object["metadata"]["annotations"] = json!({ "example.com/a": "x".repeat(PART) });
        object["binaryData"] = json!({ "b": "eHh4".repeat(1024 * 1024 / 4) });
        object
    };
    server.create(MAPS, annotated("a")).await;
    // Many small patches do not make it larger than one request could.
    let one = format!("{MAPS}/a");
    let mut last = 200;
    for i in 0..40 {
        let owner = json!({
            "apiVersion": "v1", "kind": "x".repeat(50_000), "name": "a", "uid": format!("{i}"),
        });
        let patch = json!({ "metadata": { "ownerReferences": [owner] } });
        last = server.send("PATCH", &one, STRATEGIC, &patch).await.0;
        if last != 200 {
            break;
        }
    }
    assert_eq!(last, 413);
    let small = json!({ "binaryData": null });
    let (code, _) = server.send("PATCH", &one, STRATEGIC, &small).await;
    assert_eq!(code, 200);
}

/// What the store remembers for watches has a size, not only a number.
#[test]
fn the_changes_that_are_kept_have_a_size() {
    let store = cave_apiserver::new_state();
    let kind = by_kind("ConfigMap").unwrap();
    let object = |i: usize| {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new("a", "default"),
            data: HashMap::from([("a".into(), format!("{i}{}", "x".repeat(1024 * 1024)))]),
        })
    };
    store.create(object(0)).unwrap();
    let first = store.version();
    for i in 1..200 {
        store.update(object(i)).unwrap();
    }
    assert!(store.changes_since(kind, "default", first).is_err());
    let last = store.version();
    let (_, changes) = store.changes_since(kind, "default", last - 3).unwrap();
    assert_eq!(changes.len(), 3);
}

/// The metadata of one object can be the start of another one's.
#[test]
fn what_is_carried_along_is_for_one_kind() {
    let store = cave_apiserver::new_state();
    let kind = by_kind("ConfigMap").unwrap();
    let sent = json!({
        "apiVersion": "v1", "kind": "ConfigMap", "immutable": true, "data": { "a": "1" },
        "metadata": { "name": "a", "namespace": "default" },
    });
    store
        .create_object(kind, sent, false, |_, _| Ok(()))
        .unwrap();
    let mut metadata = store
        .get("ConfigMap", "default", "a")
        .unwrap()
        .metadata()
        .clone();
    metadata.resource_version = 0;
    let secret = store
        .create(Resource::Secret(cave_apiserver::resources::Secret {
            api_version: "v1".into(),
            kind: "Secret".into(),
            metadata,
            secret_type: "Opaque".into(),
            data: HashMap::new(),
        }))
        .unwrap();
    let secret = serde_json::to_value(secret).unwrap();
    assert_eq!(secret["kind"], "Secret");
    assert_eq!((secret.get("immutable"), secret.get("data")), (None, None));
}
