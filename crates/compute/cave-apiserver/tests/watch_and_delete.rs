// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Watches over HTTP, line by line, and what happens to other objects when one
//! is deleted.
//!
//! The rules stand in the Kubernetes API concepts ("Efficient detection of
//! changes", "Watch bookmarks", "410 Gone responses") and in "Garbage
//! Collection", "Finalizers" and "Namespaces" of its documentation.

use cave_apiserver::store::ResourceStore;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

struct Server {
    url: String,
    store: Arc<ResourceStore>,
    client: reqwest::Client,
}

/// The lines of a watch.
struct Lines(reqwest::Response, Vec<u8>);

impl Lines {
    /// The next event; `None` at the end.
    async fn next(&mut self) -> Option<Value> {
        loop {
            if let Some(end) = self.1.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.1.drain(..=end).collect();
                return Some(serde_json::from_slice(&line).unwrap());
            }
            let chunk = tokio::time::timeout(Duration::from_secs(10), self.0.chunk());
            self.1
                .extend(chunk.await.expect("an event in time").unwrap()?);
        }
    }

    /// The type and the name of the next event.
    async fn short(&mut self) -> String {
        let event = self.next().await.expect("one more event");
        let name = event["object"]["metadata"]["name"]
            .as_str()
            .unwrap_or_default();
        format!("{} {name}", event["type"].as_str().unwrap())
    }
}

impl Server {
    async fn start() -> Self {
        Self::with(cave_apiserver::new_state()).await
    }

    async fn with(store: Arc<ResourceStore>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = cave_apiserver::router(store.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        Self { url, store, client }
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let kind = match method {
            "PATCH" => "application/merge-patch+json",
            _ => "application/json",
        };
        let request = self
            .client
            .request(method.parse().unwrap(), format!("{}{path}", self.url));
        let request = match body {
            Value::Null => request,
            body => request.header("content-type", kind).body(body.to_string()),
        };
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }

    /// Waits until the object is not there any more.
    async fn gone(&self, path: &str) {
        for _ in 0..100 {
            if !self.exists(path).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{path} is still there");
    }

    async fn create(&self, path: &str, body: Value) -> Value {
        let (code, answer) = self.send("POST", path, body).await;
        assert_eq!(code, 201, "{answer}");
        answer
    }

    async fn exists(&self, path: &str) -> bool {
        self.send("GET", path, Value::Null).await.0 == 200
    }

    async fn watch(&self, path: &str) -> Lines {
        let answer = self
            .client
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 200);
        Lines(answer, Vec::new())
    }

    /// The version of an empty list now.
    async fn version(&self) -> String {
        let (_, list) = self.send("GET", MAPS, Value::Null).await;
        list["metadata"]["resourceVersion"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

const MAPS: &str = "/api/v1/namespaces/default/configmaps";
const PODS: &str = "/api/v1/namespaces/default/pods";

fn map(name: &str, labels: Value) -> Value {
    json!({ "metadata": { "name": name, "labels": labels } })
}

fn owned(name: &str, owner: &Value, more: Value) -> Value {
    let mut owned = map(name, Value::Null);
    owned["metadata"]["ownerReferences"] = json!([{
        "apiVersion": "v1", "kind": "ConfigMap", "name": owner["metadata"]["name"],
        "uid": owner["metadata"]["uid"], "blockOwnerDeletion": true,
    }]);
    for (field, value) in more.as_object().unwrap() {
        owned["metadata"][field] = value.clone();
    }
    owned
}

#[tokio::test]
async fn a_watch_goes_on_after_the_version_it_names() {
    let server = Server::start().await;
    server.create(MAPS, map("a", Value::Null)).await;
    let version = server.version().await;
    server.create(MAPS, map("b", Value::Null)).await;
    server
        .send("DELETE", &format!("{MAPS}/a"), Value::Null)
        .await;

    let mut lines = server
        .watch(&format!("{MAPS}?watch=true&resourceVersion={version}"))
        .await;
    assert_eq!(lines.short().await, "ADDED b");
    let deleted = lines.next().await.unwrap();
    assert_eq!(deleted["type"], "DELETED");
    let object = &deleted["object"];
    assert_eq!(
        (&object["kind"], &object["apiVersion"]),
        (&json!("ConfigMap"), &json!("v1"))
    );
    // The version of the deletion, so that a watch can go on after it.
    assert_eq!(
        object["metadata"]["resourceVersion"],
        server.version().await
    );
    server.create(MAPS, map("c", Value::Null)).await;
    assert_eq!(lines.short().await, "ADDED c");
}

#[tokio::test]
async fn a_watch_without_a_version_starts_with_what_is_there() {
    let server = Server::start().await;
    server.create(MAPS, map("a", Value::Null)).await;
    let mut lines = server.watch("/api/v1/configmaps?watch=1").await;
    assert_eq!(lines.short().await, "ADDED a");
    server.create(MAPS, map("b", Value::Null)).await;
    assert_eq!(lines.short().await, "ADDED b");

    let mut lines = server
        .watch(&format!(
            "{MAPS}?watch=true&allowWatchBookmarks=true&sendInitialEvents=true&\
             resourceVersionMatch=NotOlderThan"
        ))
        .await;
    assert_eq!(lines.short().await, "ADDED a");
    assert_eq!(lines.short().await, "ADDED b");
    let bookmark = lines.next().await.unwrap();
    assert_eq!(bookmark["type"], "BOOKMARK");
    let metadata = &bookmark["object"]["metadata"];
    assert_eq!(
        metadata["annotations"],
        json!({ "k8s.io/initial-events-end": "true" })
    );
    assert_eq!(metadata["resourceVersion"], server.version().await);
}

/// For a selector, an object that comes to match is new, and one that does not
/// match any more is gone (`etcd3/watcher.go`, `transform`).
#[tokio::test]
async fn a_watch_with_a_selector_sees_what_comes_and_goes() {
    let server = Server::start().await;
    let version = server.version().await;
    let path = format!("{MAPS}?watch=true&resourceVersion={version}&labelSelector=on%3Dyes");
    let mut lines = server.watch(&path).await;
    server.create(MAPS, map("a", json!({ "on": "no" }))).await;
    let set = |on: &str| json!({ "metadata": { "labels": { "on": on } } });
    server.send("PATCH", &format!("{MAPS}/a"), set("yes")).await;
    server
        .send(
            "PATCH",
            &format!("{MAPS}/a"),
            json!({ "data": { "k": "v" } }),
        )
        .await;
    let (_, left) = server.send("PATCH", &format!("{MAPS}/a"), set("no")).await;
    server
        .send("DELETE", &format!("{MAPS}/a"), Value::Null)
        .await;
    server.create(MAPS, map("b", json!({ "on": "yes" }))).await;

    assert_eq!(lines.short().await, "ADDED a");
    assert_eq!(lines.short().await, "MODIFIED a");
    let gone = lines.next().await.unwrap();
    assert_eq!(gone["type"], "DELETED");
    let metadata = &gone["object"]["metadata"];
    assert_eq!(
        metadata["labels"]["on"], "yes",
        "as it was when it still matched"
    );
    assert_eq!(
        metadata["resourceVersion"],
        left["metadata"]["resourceVersion"]
    );
    assert_eq!(lines.short().await, "ADDED b");
}

#[tokio::test]
async fn a_watch_ends_in_time_and_leaves_a_bookmark() {
    let server = Server::start().await;
    let version = server.version().await;
    let path = format!(
        "{MAPS}?watch=true&resourceVersion={version}&timeoutSeconds=1&allowWatchBookmarks=true"
    );
    let mut lines = server.watch(&path).await;
    // Of another kind, so the watch tells nothing but how far it is.
    let made = server
        .create("/api/v1/namespaces/default/secrets", map("s", Value::Null))
        .await;
    let last = lines.next().await.unwrap();
    assert_eq!(last["type"], "BOOKMARK");
    assert_eq!(last["object"]["kind"], "ConfigMap");
    assert_eq!(
        last["object"]["metadata"]["resourceVersion"],
        made["metadata"]["resourceVersion"]
    );
    assert!(lines.next().await.is_none(), "the end");
}

#[tokio::test]
async fn a_version_that_is_too_old_is_gone() {
    let server = Server::start().await;
    let created = server.create(MAPS, map("a", Value::Null)).await;
    let old = created["metadata"]["resourceVersion"].as_str().unwrap();
    let (_, page) = server
        .send("GET", "/api/v1/namespaces?limit=1", Value::Null)
        .await;
    let token = page["metadata"]["continue"].as_str().unwrap();
    for i in 0..5000 {
        let mut read = server.store.get("ConfigMap", "default", "a").unwrap();
        read.metadata_mut()
            .annotations
            .insert("i".into(), i.to_string());
        server.store.update(read).unwrap();
    }
    let mut lines = server
        .watch(&format!("{MAPS}?watch=true&resourceVersion={old}"))
        .await;
    let event = lines.next().await.unwrap();
    assert_eq!(event["type"], "ERROR");
    let status = &event["object"];
    assert_eq!(
        (&status["code"], &status["reason"]),
        (&json!(410), &json!("Expired")),
        "{status}"
    );
    assert!(lines.next().await.is_none());
    for path in [
        format!("/api/v1/namespaces?limit=1&continue={token}"),
        format!("{MAPS}?resourceVersion={old}&resourceVersionMatch=Exact"),
    ] {
        let (code, status) = server.send("GET", &path, Value::Null).await;
        assert_eq!(
            (code, &status["reason"]),
            (410, &json!("Expired")),
            "{status}"
        );
    }
    let (code, _) = server
        .send(
            "GET",
            &format!("{MAPS}?resourceVersion=999999999"),
            Value::Null,
        )
        .await;
    assert_eq!(code, 504);
}

// ── What follows from a deletion ──────────────────────────────────────────────

#[tokio::test]
async fn what_belongs_to_a_deleted_object_goes_too() {
    let server = Server::start().await;
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    let child = server.create(MAPS, owned("child", &owner, json!({}))).await;
    server
        .create(MAPS, owned("grandchild", &child, json!({})))
        .await;
    let other = server.create(MAPS, map("other", Value::Null)).await;
    let mut shared = owned("shared", &owner, json!({}));
    let second = owned("", &other, json!({}))["metadata"]["ownerReferences"][0].clone();
    shared["metadata"]["ownerReferences"]
        .as_array_mut()
        .unwrap()
        .push(second.clone());
    server.create(MAPS, shared).await;

    server
        .send("DELETE", &format!("{MAPS}/owner"), Value::Null)
        .await;
    for gone in ["owner", "child", "grandchild"] {
        assert!(!server.exists(&format!("{MAPS}/{gone}")).await, "{gone}");
    }
    let (_, shared) = server
        .send("GET", &format!("{MAPS}/shared"), Value::Null)
        .await;
    assert_eq!(
        shared["metadata"]["ownerReferences"],
        json!([second]),
        "its other owner is there"
    );
}

/// An owner is what the whole reference names: the uid alone does not say so.
#[tokio::test]
async fn an_owner_is_more_than_its_uid() {
    let server = Server::start().await;
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    let elsewhere = "/api/v1/namespaces/kube-public/configmaps";
    let hold = json!({ "finalizers": ["example.com/hold"] });
    server
        .create(elsewhere, owned("a", &owner, hold.clone()))
        .await;
    let mut other = owned("b", &owner, hold);
    other["metadata"]["ownerReferences"][0]["name"] = json!("nobody");
    server.create(MAPS, other).await;
    // Neither belongs to it, so it does not wait for them.
    let path = format!("{MAPS}/owner?propagationPolicy=Foreground");
    server.send("DELETE", &path, Value::Null).await;
    assert!(!server.exists(&format!("{MAPS}/owner")).await);
}

/// A controller can create a pod when its owner has just gone.
#[tokio::test]
async fn what_comes_after_its_owner_has_gone_goes_too() {
    let server = Server::start().await;
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    let there = server.create(MAPS, map("there", Value::Null)).await;
    server
        .send("DELETE", &format!("{MAPS}/owner"), Value::Null)
        .await;
    server.create(MAPS, owned("late", &owner, json!({}))).await;
    let mut shared = owned("shared", &owner, json!({}));
    let second = owned("", &there, json!({}))["metadata"]["ownerReferences"][0].clone();
    let owners = &mut shared["metadata"]["ownerReferences"];
    owners.as_array_mut().unwrap().push(second.clone());
    server.create(MAPS, shared).await;
    // Of a kind that the server does not have nobody can say that it is gone.
    let mut foreign = owned("foreign", &owner, json!({}));
    foreign["metadata"]["ownerReferences"][0]["apiVersion"] = json!("example.com/v1");
    server.create(MAPS, foreign).await;
    server.create(MAPS, owned("good", &there, json!({}))).await;

    server.gone(&format!("{MAPS}/late")).await;
    for stays in ["shared", "foreign", "good"] {
        assert!(server.exists(&format!("{MAPS}/{stays}")).await, "{stays}");
    }
    let (_, shared) = server
        .send("GET", &format!("{MAPS}/shared"), Value::Null)
        .await;
    assert_eq!(shared["metadata"]["ownerReferences"], json!([second]));
}

/// Controllers ask for it, so that not two of them do the same work.
#[tokio::test]
async fn the_server_says_that_it_collects() {
    let server = Server::start().await;
    let url = format!("{}/version", server.url);
    let answer = server.client.get(url).send().await.unwrap();
    assert_eq!(answer.headers()["cave-collects"], "dependents, namespaces");
}

/// A thousand pods go in a moment, also in a program that was built to be
/// looked at.
#[tokio::test]
async fn many_go_quickly() {
    let server = Server::start().await;
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    let kind = cave_apiserver::api::kinds::by_kind("ConfigMap").unwrap();
    for i in 0..3000 {
        let mut one = owned(&format!("c{i}"), &owner, json!({}));
        one["kind"] = json!("ConfigMap");
        one["apiVersion"] = json!("v1");
        one["metadata"]["namespace"] = json!("default");
        one["metadata"]["uid"] = json!(uuid::Uuid::new_v4().to_string());
        let store = &server.store;
        store
            .create_object(kind, one, false, |_, _| Ok(()))
            .unwrap();
    }
    let start = std::time::Instant::now();
    for i in 0..100 {
        let path = format!("{MAPS}/c{i}");
        assert_eq!(server.send("DELETE", &path, Value::Null).await.0, 200);
    }
    server
        .send("DELETE", &format!("{MAPS}/owner"), Value::Null)
        .await;
    println!("{:?}", start.elapsed());
    assert_eq!(server.store.count("ConfigMap"), 0);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn an_orphan_stays_and_belongs_to_nobody() {
    let server = Server::start().await;
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    server.create(MAPS, owned("child", &owner, json!({}))).await;
    server
        .send(
            "DELETE",
            &format!("{MAPS}/owner?propagationPolicy=Orphan"),
            Value::Null,
        )
        .await;
    assert!(!server.exists(&format!("{MAPS}/owner")).await);
    let (code, child) = server
        .send("GET", &format!("{MAPS}/child"), Value::Null)
        .await;
    assert_eq!(
        (code, child["metadata"].get("ownerReferences")),
        (200, None)
    );
}

/// Of a kind that the server does not have, too: nobody can say that it is gone
/// (`attemptToDeleteItem` in pkg/controller/garbagecollector/garbagecollector.go
/// of kubernetes/kubernetes v1.34.0).
#[tokio::test]
async fn what_has_another_owner_stays() {
    for policy in ["Background", "Foreground"] {
        let server = Server::start().await;
        let owner = server.create(MAPS, map("owner", Value::Null)).await;
        let other = server.create(MAPS, map("other", Value::Null)).await;
        let below = server.create(MAPS, owned("below", &owner, json!({}))).await;
        let reference =
            |to: &Value| owned("", to, json!({}))["metadata"]["ownerReferences"][0].clone();
        let mut widget = reference(&other);
        widget["apiVersion"] = json!("example.com/v1");
        widget["kind"] = json!("Widget");
        let stay = [
            ("shared", [reference(&owner), reference(&other)]),
            ("foreign", [reference(&owner), widget]),
            ("lower", [reference(&below), reference(&other)]),
        ];
        for (name, owners) in &stay {
            let mut object = map(name, Value::Null);
            object["metadata"]["ownerReferences"] = json!(owners);
            server.create(MAPS, object).await;
        }
        let path = format!("{MAPS}/owner?propagationPolicy={policy}");
        server.send("DELETE", &path, Value::Null).await;
        for gone in ["owner", "below"] {
            assert!(
                !server.exists(&format!("{MAPS}/{gone}")).await,
                "{policy}: {gone}"
            );
        }
        for (name, [_, second]) in stay {
            let (code, object) = server
                .send("GET", &format!("{MAPS}/{name}"), Value::Null)
                .await;
            assert_eq!(code, 200, "{policy}: {name}");
            assert_eq!(object["metadata"]["ownerReferences"], json!([second]));
            assert!(object["metadata"].get("deletionTimestamp").is_none());
        }
    }
}

#[tokio::test]
async fn an_owner_in_the_foreground_waits_for_what_belongs_to_it() {
    let server = Server::start().await;
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    let waits = json!({ "finalizers": ["example.com/wait"] });
    server.create(MAPS, owned("slow", &owner, waits)).await;
    server.create(MAPS, owned("fast", &owner, json!({}))).await;
    let options = json!({ "propagationPolicy": "Foreground" });
    let (_, owner) = server
        .send("DELETE", &format!("{MAPS}/owner"), options)
        .await;
    assert_eq!(
        owner["metadata"]["finalizers"],
        json!(["foregroundDeletion"])
    );
    assert!(!server.exists(&format!("{MAPS}/fast")).await);
    let (_, slow) = server
        .send("GET", &format!("{MAPS}/slow"), Value::Null)
        .await;
    assert!(slow["metadata"]["deletionTimestamp"].is_string(), "{slow}");
    // What a controller still creates for it goes, too.
    server.create(MAPS, owned("late", &owner, json!({}))).await;
    server.gone(&format!("{MAPS}/late")).await;
    assert!(server.exists(&format!("{MAPS}/owner")).await);

    let done = json!({ "metadata": { "finalizers": null } });
    server.send("PATCH", &format!("{MAPS}/slow"), done).await;
    assert!(!server.exists(&format!("{MAPS}/slow")).await);
    assert!(!server.exists(&format!("{MAPS}/owner")).await);
}

/// The garbage collector of Kubernetes looks at the owners that an object no
/// longer names (`processGraphChanges` in graph_builder.go).
#[tokio::test]
async fn an_owner_in_the_foreground_goes_when_nothing_names_it_any_more() {
    let server = Server::start().await;
    let options = json!({ "propagationPolicy": "Foreground" });
    // By a patch, by an update, and with the finalizer in the same request.
    for (n, how) in ["PATCH", "PUT", "both"].into_iter().enumerate() {
        let name = format!("owner-{n}");
        let owner = server.create(MAPS, map(&name, Value::Null)).await;
        let waits = json!({ "finalizers": ["example.com/wait"] });
        for below in ["first", "last"] {
            server
                .create(MAPS, owned(below, &owner, waits.clone()))
                .await;
        }
        let owner = format!("{MAPS}/{name}");
        server.send("DELETE", &owner, options.clone()).await;
        for below in ["first", "last"] {
            assert!(server.exists(&owner).await, "{how}: {below} names it");
            let path = format!("{MAPS}/{below}");
            let (code, answer) = match how {
                "PUT" => {
                    let (_, mut there) = server.send("GET", &path, Value::Null).await;
                    there["metadata"]["ownerReferences"] = json!([]);
                    server.send("PUT", &path, there).await
                }
                "PATCH" => {
                    let none = json!({ "metadata": { "ownerReferences": null } });
                    server.send("PATCH", &path, none).await
                }
                _ => {
                    let none = json!({ "ownerReferences": null, "finalizers": null });
                    server
                        .send("PATCH", &path, json!({ "metadata": none }))
                        .await
                }
            };
            assert_eq!(code, 200, "{answer}");
            assert_eq!(server.exists(&path).await, how != "both", "{how}");
        }
        assert!(!server.exists(&owner).await, "{how}: nothing names it");
        let done = json!({ "metadata": { "finalizers": null } });
        for below in ["first", "last"].iter().filter(|_| how != "both") {
            let path = format!("{MAPS}/{below}");
            server.send("PATCH", &path, done.clone()).await;
            assert!(!server.exists(&path).await);
        }
    }
}

/// An owner waits in the foreground only for what belongs to it. Kubernetes takes
/// the finalizer away as well (`deletionFinalizersForGarbageCollection` in
/// `registry/generic/registry/store.go` of k8s.io/apiserver).
#[tokio::test]
async fn an_owner_does_not_wait_for_nothing() {
    let server = Server::start().await;
    let path = |name: &str| format!("{MAPS}/{name}");
    let delete = |name: &str, policy: &str| {
        let options = json!({ "propagationPolicy": policy });
        let (server, path) = (&server, path(name));
        async move { server.send("DELETE", &path, options).await }
    };
    // What belongs to it is let go after all.
    let owner = server.create(MAPS, map("owner", Value::Null)).await;
    let waits = json!({ "finalizers": ["example.com/wait"] });
    server.create(MAPS, owned("below", &owner, waits)).await;
    delete("owner", "Foreground").await;
    assert!(server.exists(&path("owner")).await);
    let (code, _) = delete("owner", "Orphan").await;
    assert_eq!(code, 200);
    assert!(!server.exists(&path("owner")).await);
    let (_, below) = server.send("GET", &path("below"), Value::Null).await;
    assert_eq!(below["metadata"].get("ownerReferences"), None, "{below}");

    // It was made with the finalizer, and nothing belongs to it. That is so for
    // one that goes because of another one, too.
    let of_its_own = json!({ "finalizers": ["foregroundDeletion"] });
    for policy in ["Background", "Foreground", "Orphan"] {
        let mut alone = map("alone", Value::Null);
        alone["metadata"]["finalizers"] = of_its_own["finalizers"].clone();
        server.create(MAPS, alone).await;
        delete("alone", policy).await;
        assert!(!server.exists(&path("alone")).await, "{policy}");
    }
    for policy in ["Background", "Foreground"] {
        let top = server.create(MAPS, map("top", Value::Null)).await;
        server
            .create(MAPS, owned("under", &top, of_its_own.clone()))
            .await;
        delete("top", policy).await;
        for name in ["under", "top"] {
            assert!(!server.exists(&path(name)).await, "{policy}: {name}");
        }
    }
}

#[tokio::test]
async fn a_namespace_takes_everything_in_it_along() {
    let server = Server::start().await;
    let space = |name: &str| json!({ "metadata": { "name": name } });
    let (demo, maps) = (
        "/api/v1/namespaces/demo",
        "/api/v1/namespaces/demo/configmaps",
    );
    server.create("/api/v1/namespaces", space("demo")).await;
    server.create(maps, map("a", Value::Null)).await;
    let (_, answer) = server.send("DELETE", demo, Value::Null).await;
    assert_eq!(answer["kind"], "Namespace");
    assert_eq!(answer["status"]["phase"], "Terminating");
    // For five seconds everything in it is still there, so that a client that
    // deletes a manifest from top to bottom finds the rest of it
    // (`namespaceDeletionGracePeriod` in pkg/controller/namespace).
    let a = format!("{maps}/a");
    assert!(server.exists(demo).await && server.exists(&a).await);
    server.gone(demo).await;
    assert!(!server.exists(&a).await);

    // It does not wait for nothing.
    server.create("/api/v1/namespaces", space("demo")).await;
    server.create(maps, map("a", Value::Null)).await;
    server.send("DELETE", demo, Value::Null).await;
    let (code, _) = server.send("DELETE", &a, Value::Null).await;
    assert_eq!(code, 200);
    assert!(!server.exists(demo).await);

    // A pod on a node has its time, and the namespace waits for it.
    server.create("/api/v1/namespaces", space("demo")).await;
    let pods = "/api/v1/namespaces/demo/pods";
    server
        .create(
            pods,
            json!({ "metadata": { "name": "p" }, "spec": {
        "nodeName": "node-a", "containers": [{ "name": "a", "image": "a" }] } }),
        )
        .await;
    server.send("DELETE", demo, Value::Null).await;
    let (_, waiting) = server.send("GET", demo, Value::Null).await;
    assert_eq!(waiting["status"]["phase"], "Terminating");
    let (code, _) = server.send("POST", maps, map("late", Value::Null)).await;
    assert_eq!(code, 403);
    server
        .send(
            "DELETE",
            &format!("{pods}/p?gracePeriodSeconds=0"),
            Value::Null,
        )
        .await;
    assert!(!server.exists(demo).await);
}

/// A server that stops in between goes on when it is back.
#[tokio::test]
async fn a_namespace_is_emptied_after_a_restart() {
    let server = Server::start().await;
    let demo = "/api/v1/namespaces/demo";
    let body = json!({ "metadata": { "name": "demo" } });
    server.create("/api/v1/namespaces", body).await;
    let maps = format!("{demo}/configmaps");
    server.create(&maps, map("a", Value::Null)).await;
    server.send("DELETE", demo, Value::Null).await;

    let after = Arc::new(ResourceStore::new());
    after.restore_snapshot(server.store.snapshot());
    let server = Server::with(after).await;
    assert!(!server.exists(demo).await && !server.exists(&format!("{maps}/a")).await);
}

/// What a part of this program writes in the store has the same effect.
#[tokio::test]
async fn a_controller_can_take_the_last_finalizer_away() {
    let server = Server::start().await;
    let mut waits = map("a", Value::Null);
    waits["metadata"]["finalizers"] = json!(["example.com/wait"]);
    server.create(MAPS, waits).await;
    server
        .send("DELETE", &format!("{MAPS}/a"), Value::Null)
        .await;
    let mut read = server.store.get("ConfigMap", "default", "a").unwrap();
    assert!(read.metadata().deletion_timestamp.is_some());
    read.metadata_mut().finalizers.clear();
    server.store.update(read).unwrap();
    assert!(!server.exists(&format!("{MAPS}/a")).await);
}

// ── Views and whole objects ───────────────────────────────────────────────────

/// A controller works with a type that has a few fields of a pod. The others
/// are there after it has written the pod.
#[tokio::test]
async fn a_controller_loses_no_field_that_it_does_not_know() {
    use cave_apiserver::resources::Resource;
    let server = Server::start().await;
    let sent = json!({
        "metadata": { "name": "web", "annotations": { "a": "b" } },
        "spec": {
            "hostname": "web", "affinity": { "nodeAffinity": {} },
            "topologySpreadConstraints": [{ "maxSkew": 1, "topologyKey": "z", "whenUnsatisfiable": "ScheduleAnyway" }],
            "containers": [
                { "name": "a", "image": "a:1", "tty": true, "livenessProbe": { "httpGet": { "port": "http" } } },
                { "name": "b", "image": "b:1", "securityContext": { "runAsUser": 0 } },
            ],
        },
    });
    let mut expected = server.create(PODS, sent).await;
    let Resource::Pod(mut pod) = server.store.get("Pod", "default", "web").unwrap() else {
        panic!()
    };
    pod.spec.containers[1].image = "b:2".into();
    pod.metadata.labels.insert("seen".into(), "yes".into());
    server.store.update(Resource::Pod(pod)).unwrap();

    let (_, stored) = server
        .send("GET", &format!("{PODS}/web"), Value::Null)
        .await;
    expected["spec"]["containers"][1]["image"] = json!("b:2");
    expected["metadata"]["labels"] = json!({ "seen": "yes" });
    for field in ["resourceVersion", "generation"] {
        expected["metadata"][field] = stored["metadata"][field].clone();
    }
    assert_eq!(stored, expected);
}

/// The JSON of a field managers' entry, `levels` deep.
fn deep(levels: usize) -> Value {
    let mut fields = json!({});
    for _ in 1..levels {
        fields = json!({ "f:a": fields });
    }
    let mut map = map("deep", Value::Null);
    map["metadata"]["managedFields"] = json!([{
        "manager": "a", "operation": "Update", "apiVersion": "v1",
        "time": "2026-01-01T00:00:00Z", "fieldsType": "FieldsV1", "fieldsV1": fields,
    }]);
    map
}

/// Times have a year of four digits, as in Go, and values without a type have
/// at most 64 levels. So what is stored can be written to a file and read.
#[tokio::test]
async fn everything_that_is_stored_can_be_read_again() {
    let server = Server::start().await;
    let event = |time: &str| {
        json!({
            "metadata": { "name": "e" }, "involvedObject": { "namespace": "default" },
            "lastTimestamp": time,
        })
    };
    let events = "/api/v1/namespaces/default/events";
    for time in ["9999-12-31T23:59:59-01:00", "0000-01-01T00:00:00+01:00"] {
        let (code, answer) = server.send("POST", events, event(time)).await;
        assert_eq!(code, 400, "{time}: {answer}");
    }
    let last = "9999-12-31T23:59:59Z";
    let created = server.create(events, event(last)).await;
    assert_eq!(created["lastTimestamp"], last);

    for levels in [65, 120] {
        let (code, answer) = server.send("POST", MAPS, deep(levels)).await;
        assert_eq!(code, 400, "{levels}: {answer}");
    }
    server.create(MAPS, deep(64)).await;

    // However long a pod may take to end, there is a time for it.
    let pods = "/api/v1/namespaces/default/pods";
    for (name, seconds) in [
        ("a", 999_999_999_999_i64),
        ("b", 9_000_000_000_000),
        ("c", i64::MAX),
    ] {
        let pod = json!({ "metadata": { "name": name }, "spec": {
            "nodeName": "node-a", "containers": [{ "name": "a", "image": "a" }] } });
        server.create(pods, pod).await;
        let one = format!("{pods}/{name}?gracePeriodSeconds={seconds}");
        let (code, answer) = server.send("DELETE", &one, Value::Null).await;
        assert_eq!(code, 200, "{answer}");
        let metadata = &answer["metadata"];
        assert_eq!(metadata["deletionTimestamp"], last, "{seconds}");
        assert_eq!(metadata["deletionGracePeriodSeconds"], seconds);
    }

    let written = serde_json::to_vec(&server.store.snapshot()).unwrap();
    let again = ResourceStore::new();
    again.restore_snapshot(cave_apiserver::store::Snapshot::from_json(&written).unwrap());
    let all = |store: &ResourceStore| serde_json::to_value(store.list_all()).unwrap();
    assert_eq!(all(&again), all(&server.store));
}

/// `pkg/registry/core/pod/storage/eviction.go`, `addConditionAndDeletePod`: the
/// condition is set only on a pod that is what the client says.
#[tokio::test]
async fn an_eviction_changes_only_the_pod_it_is_about() {
    let server = Server::start().await;
    let pod = json!({ "metadata": { "name": "a" }, "spec": {
        "nodeName": "node-a", "containers": [{ "name": "a", "image": "a" }] } });
    let pods = "/api/v1/namespaces/default/pods";
    let pod = server.create(pods, pod).await;
    let one = format!("{pods}/a");
    let evict = async |preconditions: Value| {
        let eviction = json!({
            "metadata": { "name": "a" }, "deleteOptions": { "preconditions": preconditions },
        });
        server
            .send("POST", &format!("{one}/eviction"), eviction)
            .await
            .0
    };
    assert_eq!(evict(json!({ "uid": "another" })).await, 409);
    assert_eq!(evict(json!({ "resourceVersion": "1" })).await, 409);
    let (_, after) = server.send("GET", &one, Value::Null).await;
    assert_eq!(
        after["metadata"]["resourceVersion"],
        pod["metadata"]["resourceVersion"]
    );

    let own = json!({
        "uid": pod["metadata"]["uid"], "resourceVersion": pod["metadata"]["resourceVersion"],
    });
    assert_eq!(evict(own).await, 201);
    let (_, after) = server.send("GET", &one, Value::Null).await;
    assert!(after["metadata"]["deletionTimestamp"].is_string());
    assert_eq!(after["status"]["conditions"][0]["type"], "DisruptionTarget");
}

/// Kubernetes has no verb for it (`pkg/registry/core/namespace/storage`).
#[tokio::test]
async fn the_namespaces_are_not_deleted_all_at_once() {
    let server = Server::start().await;
    let namespaces = "/api/v1/namespaces";
    let (code, answer) = server.send("DELETE", namespaces, Value::Null).await;
    assert_eq!((code, &answer["reason"]), (405, &json!("MethodNotAllowed")));
    let (_, kinds) = server.send("GET", "/api/v1", Value::Null).await;
    let verbs = |name: &str| {
        let mut kinds = kinds["resources"].as_array().unwrap().iter();
        let kind = kinds.find(|kind| kind["name"] == name).unwrap();
        kind["verbs"].as_array().unwrap().clone()
    };
    assert!(!verbs("namespaces").contains(&json!("deletecollection")));
    assert!(verbs("pods").contains(&json!("deletecollection")));
}

/// What is not on the disk is not there any more when the power goes.
#[tokio::test]
async fn a_watch_hears_of_a_change_when_it_is_kept() {
    let server = Server::start().await;
    let start = server.store.version();
    server.store.has_a_log(start);
    let path = format!("{MAPS}?watch=true&resourceVersion={start}");
    let mut lines = server.watch(&path).await;
    server.create(MAPS, map("one", Value::Null)).await;
    let first = server.store.version();
    server.create(MAPS, map("two", Value::Null)).await;
    let soon = tokio::time::timeout(Duration::from_millis(200), lines.next());
    assert!(soon.await.is_err(), "nothing is kept yet");

    server.store.is_kept_up_to(first);
    assert_eq!(lines.short().await, "ADDED one");
    let soon = tokio::time::timeout(Duration::from_millis(200), lines.next());
    assert!(soon.await.is_err(), "the second one is not kept yet");
    server.store.is_kept_up_to(server.store.version());
    assert_eq!(lines.short().await, "ADDED two");
}
