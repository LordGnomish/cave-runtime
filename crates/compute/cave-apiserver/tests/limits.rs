// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Large and unusual requests get an answer, and get it soon, and others wait
//! little for it.

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request};
use cave_apiserver::api::kinds::by_kind;
use cave_apiserver::error::ApiError;
use cave_apiserver::resources::{ConfigMap, ObjectMeta, Resource};
use cave_apiserver::store::{Deletion, ResourceStore};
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
        .create_object(kind, sent, false, |_, _| Ok::<_, ApiError>(()))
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

// ── Those who wait ────────────────────────────────────────────────────────────

/// Those who wait until they can change an object have no thread meanwhile, so
/// every other request is answered.
#[test]
fn who_waits_for_an_object_keeps_nobody_from_the_others() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build();
    runtime.unwrap().block_on(async {
        let server = Arc::new(Server::new());
        server.create(MAPS, map("a")).await;
        let turn = server
            .store
            .turn(by_kind("ConfigMap").unwrap(), "default", "a");
        let turn = turn.await;
        let writers: Vec<_> = (0..20)
            .map(|i| {
                let server = server.clone();
                tokio::spawn(async move {
                    let patch = json!({ "data": { format!("k{i}"): "1" } });
                    server
                        .send("PATCH", &format!("{MAPS}/a"), STRATEGIC, &patch)
                        .await
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        server.create(MAPS, map("b")).await;
        let (code, _) = server
            .send("GET", &format!("{MAPS}/a"), JSON, &Value::Null)
            .await;
        assert_eq!(code, 200);
        assert!(writers.iter().all(|writer| !writer.is_finished()));
        drop(turn);
        for writer in writers {
            assert_eq!(writer.await.unwrap().0, 200);
        }
        let (_, a) = server
            .send("GET", &format!("{MAPS}/a"), JSON, &Value::Null)
            .await;
        assert_eq!(a["data"].as_object().unwrap().len(), 21);
    });
}

/// `--max-mutating-requests-inflight` of kube-apiserver, 200: whoever comes when
/// that many are waiting is told to come again.
#[tokio::test]
async fn who_comes_when_too_many_wait_is_told_so() {
    let server = Arc::new(Server::new());
    server.create(MAPS, map("a")).await;
    let turn = server
        .store
        .turn(by_kind("ConfigMap").unwrap(), "default", "a")
        .await;
    let writers: Vec<_> = (0..200)
        .map(|_| {
            let server = server.clone();
            tokio::spawn(async move {
                server
                    .send("PATCH", &format!("{MAPS}/a"), STRATEGIC, &map("a"))
                    .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (code, headers, answer) = server.ask("POST", MAPS, JSON, &map("b").to_string()).await;
    assert_eq!((code, &answer["reason"]), (429, &json!("TooManyRequests")));
    assert_eq!(headers["retry-after"], "1");
    // Who only reads does not wait for them.
    let (code, _) = server
        .send("GET", &format!("{MAPS}/a"), JSON, &Value::Null)
        .await;
    assert_eq!(code, 200);
    drop(turn);
    for writer in writers {
        assert_eq!(writer.await.unwrap().0, 200);
    }
    server.create(MAPS, map("b")).await;
}

/// What a text in YAML can stand for goes with its length.
#[test]
fn a_short_yaml_stands_for_little_and_a_long_one_without_aliases_for_itself() {
    use cave_apiserver::api::json::parse_yaml;
    let numbers = vec!["1"; 1700].join(",");
    let again = vec!["*l"; 1700].join(",");
    let yaml = format!("a: &l [{numbers}]\nb: [{again}]\n");
    assert!(parse_yaml(yaml.as_bytes()).is_err());

    let long = format!("[{}]", vec!["{a,b}"; 500_000].join(","));
    let read = parse_yaml(long.as_bytes()).unwrap();
    assert_eq!(read.as_array().unwrap().len(), 500_000);
}

// ── The size of an object ─────────────────────────────────────────────────────

/// Who manages which field is given up before an object is refused for its size,
/// but not after an apply (`create.go`, `update.go` and `patch.go` in
/// `staging/src/k8s.io/apiserver/pkg/endpoints/handlers`).
#[tokio::test]
async fn an_object_can_be_stored_without_the_managers_of_its_fields() {
    let server = Server::new();
    let data: serde_json::Map<String, Value> = (0..25_000)
        .map(|i| (format!("key-{i:05}"), json!("x".repeat(33))))
        .collect();
    let mut object = json!({
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": "a" }, "data": data,
    });
    let created = server.create(MAPS, object.clone()).await;
    assert!(created["metadata"].get("managedFields").is_none());

    object["metadata"]["name"] = "b".into();
    let path = format!("{MAPS}/b?fieldManager=a");
    let (code, answer) = server.send("PATCH", &path, APPLY, &object).await;
    assert_eq!(code, 413);
    let message = answer["message"].as_str().unwrap();
    assert!(
        message.contains("1572864") && message.contains("the object"),
        "{message}"
    );
}

/// An object that is over the limit since before there was one, because of who
/// manages which field, can be scaled and get a status.
#[tokio::test]
async fn an_object_that_is_too_large_already_can_still_be_worked_with() {
    let server = Server::new();
    let kind = by_kind("Deployment").unwrap();
    let fields: serde_json::Map<String, Value> = (0..15_000)
        .map(|i| (format!("f:field-{i:05}"), json!({})))
        .collect();
    let large = json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {
            "name": "a", "namespace": "default", "uid": "00000000-0000-0000-0000-000000000001",
            "annotations": { "example.com/a": "x".repeat(200 * 1024) },
            "managedFields": [{ "manager": "a", "operation": "Update", "apiVersion": "apps/v1",
                "fieldsType": "FieldsV1", "fieldsV1": { "f:metadata": fields } }],
        },
        "spec": {
            "replicas": 3, "selector": { "matchLabels": { "a": "b" } },
            "template": { "metadata": { "labels": { "a": "b" } }, "spec": { "containers": [{
                "name": "c", "image": "i", "args": ["x".repeat(1200 * 1024)],
            }] } },
        },
    });
    let stored = server
        .store
        .create_object(kind, large, false, |_, _| Ok::<_, ApiError>(()));
    stored.unwrap();
    let one = "/apis/apps/v1/namespaces/default/deployments/a";
    let scale = json!({ "spec": { "replicas": 0 } });
    let merge = "application/merge-patch+json";
    let (code, answer) = server
        .send("PATCH", &format!("{one}/scale"), merge, &scale)
        .await;
    assert_eq!(code, 200, "{}", answer["message"]);
    let status = json!({ "status": { "observedGeneration": 2 } });
    let (code, answer) = server
        .send("PATCH", &format!("{one}/status"), merge, &status)
        .await;
    assert_eq!(code, 200, "{}", answer["message"]);
}

// ── What goes meanwhile ───────────────────────────────────────────────────────

/// An object that is made while its namespace goes is not left behind.
#[test]
fn an_object_is_not_stored_in_a_namespace_that_has_gone() {
    let store = cave_apiserver::new_state();
    let namespaces = by_kind("Namespace").unwrap();
    let object = |kind: &str, name: &str, namespace: &str| {
        json!({ "apiVersion": "v1", "kind": kind,
                "metadata": { "name": name, "namespace": namespace } })
    };
    let made = store.create_object(namespaces, object("Namespace", "n", ""), false, |_, _| {
        Ok::<_, ApiError>(())
    });
    made.unwrap();
    let mut seen = Vec::new();
    let maps = by_kind("ConfigMap").unwrap();
    let made = store.create_object(maps, object("ConfigMap", "a", "n"), false, |around, _| {
        seen.push(around.namespace.is_some());
        if around.namespace.is_none() {
            return Err(ApiError::Invalid("no namespace".into()));
        }
        let how = Deletion::default();
        let gone = store.delete_object(namespaces, "", "n", &how, chrono::Utc::now());
        assert!(gone.unwrap().gone);
        Ok(())
    });
    assert!(matches!(made, Err(ApiError::Invalid(_))), "{made:?}");
    assert_eq!(seen, [true, false]);
    assert!(store.object(maps, "n", "a").is_none());
}

/// An owner that waited for what belongs to it does not wait any more when all
/// of it is gone, also if it waits for something else.
#[tokio::test]
async fn an_owner_waits_for_each_thing_only_as_long_as_it_is_there() {
    let server = Server::new();
    let mut owner = map("owner");
    owner["metadata"]["finalizers"] = json!(["example.com/a"]);
    let owner = server.create(MAPS, owner).await;
    let mut below = map("below");
    below["metadata"]["finalizers"] = json!(["example.com/b"]);
    below["metadata"]["ownerReferences"] = json!([{
        "apiVersion": "v1", "kind": "ConfigMap", "name": "owner", "uid": owner["metadata"]["uid"],
    }]);
    server.create(MAPS, below).await;
    let one = |name: &str| format!("{MAPS}/{name}");
    let foreground = json!({ "propagationPolicy": "Foreground" });
    let (code, waits) = server
        .send("DELETE", &one("owner"), JSON, &foreground)
        .await;
    assert_eq!(code, 200);
    let finalizers = json!(["example.com/a", "foregroundDeletion"]);
    assert_eq!(waits["metadata"]["finalizers"], finalizers);

    let merge = "application/merge-patch+json";
    let none = json!({ "metadata": { "finalizers": null } });
    server.send("PATCH", &one("below"), merge, &none).await;
    let (_, waits) = server.send("GET", &one("owner"), JSON, &Value::Null).await;
    assert_eq!(waits["metadata"]["finalizers"], json!(["example.com/a"]));
    server.send("PATCH", &one("owner"), merge, &none).await;
    let (code, _) = server.send("GET", &one("owner"), JSON, &Value::Null).await;
    assert_eq!(code, 404);
}

/// Of two that make one object with an update, or while it goes, none is
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_makes_or_changes_whatever_happens_meanwhile() {
    let server = Arc::new(Server::new());
    let send = |method: &'static str, path: String, kind: &'static str, body: Value| {
        let server = server.clone();
        tokio::spawn(async move { server.send(method, &path, kind, &body).await })
    };
    for round in 0..150 {
        let path = format!("/api/v1/namespaces/default/services/s{round}");
        let service = json!({ "apiVersion": "v1", "kind": "Service",
            "metadata": { "name": format!("s{round}") }, "spec": { "ports": [{ "port": 80 }] } });
        let one = send("PUT", path.clone(), JSON, service.clone());
        let two = send("PUT", path, JSON, service);
        let mut codes = [one.await.unwrap().0, two.await.unwrap().0];
        codes.sort_unstable();
        assert_eq!(codes, [200, 201], "round {round}");
    }
    let one = format!("{MAPS}/a?fieldManager=a");
    let config = json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": "a" } });
    for round in 0..300 {
        let apply = send("PATCH", one.clone(), APPLY, config.clone());
        let delete = send("DELETE", format!("{MAPS}/a"), JSON, json!({}));
        let (code, answer) = apply.await.unwrap();
        assert!(matches!(code, 200 | 201), "round {round}: {answer}");
        delete.await.unwrap();
    }
}

/// Whoever deletes all objects of a kind waits for nobody's turn. An update that
/// may make its object is done all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_is_done_whenever_somebody_deletes_its_object() {
    let server = Server::new();
    let store = server.store.clone();
    let deletes = tokio::task::spawn_blocking(move || {
        let kind = by_kind("LimitRange").unwrap();
        for n in 0..1000 {
            let now = chrono::Utc::now();
            let _ = store.delete_object(kind, "default", "a", &Deletion::default(), now);
            // At another moment of the next update each time.
            std::thread::sleep(Duration::from_micros(n * 7 % 500));
        }
    });
    let path = "/api/v1/namespaces/default/limitranges/a";
    for n in 0.. {
        if deletes.is_finished() {
            break;
        }
        // An update that changes nothing has nothing to write.
        let limits = json!({ "apiVersion": "v1", "kind": "LimitRange",
            "metadata": { "name": "a", "labels": { "n": n.to_string() } },
            "spec": { "limits": [] } });
        let (code, answer) = server.send("PUT", path, JSON, &limits).await;
        assert!(matches!(code, 200 | 201), "{answer}");
    }
    deletes.await.unwrap();
}
