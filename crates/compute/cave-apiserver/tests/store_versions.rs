// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Resource versions with several writers.
//!
//! Every write gets a version of its own from one counter, a write that names
//! another version than the stored one is refused, and watchers see the
//! changes in the order of their versions.
//!
//! The rules are those of Kubernetes: the API concepts ("Updates to existing
//! resources", "Resource versions"), the API conventions ("Concurrency Control
//! and Consistency", "Response Status Kind") and kubernetes/kubernetes
//! v1.36.0, `staging/src/k8s.io/apiserver`, `pkg/registry/generic/registry/
//! store.go::Update`, `pkg/registry/rest/update.go::BeforeUpdate` and
//! `pkg/storage/etcd3/store.go::{Create, conditionalDelete}`.

use cave_apiserver::error::ApiError;
use cave_apiserver::resources::{
    ConfigMap, ContainerDef, ObjectMeta, Pod, PodSpec, PodStatus, Resource,
};
use cave_apiserver::store::{ResourceStore, WatchEvent, WatchEventType};
use cave_kernel::eventbus::Subscription;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

const NS: &str = "default";

/// A ConfigMap that carries `version`; 0 is how an object says that it has none.
fn settings_at(version: u64, name: &str, value: &str) -> Resource {
    let mut metadata = ObjectMeta::new(name, NS);
    metadata.resource_version = version;
    Resource::ConfigMap(ConfigMap {
        api_version: "v1".into(),
        kind: "ConfigMap".into(),
        metadata,
        data: HashMap::from([("value".to_string(), value.to_string())]),
    })
}

fn settings(name: &str, value: &str) -> Resource {
    settings_at(0, name, value)
}

fn version(resource: &Resource) -> u64 {
    resource.metadata().resource_version
}

fn value(resource: &Resource) -> &str {
    match resource {
        Resource::ConfigMap(settings) => &settings.data["value"],
        other => panic!("expected a ConfigMap, got {other:?}"),
    }
}

fn stored(store: &ResourceStore, name: &str) -> Resource {
    store.get("ConfigMap", NS, name).unwrap()
}

fn as_json(resource: &Resource) -> Value {
    serde_json::to_value(resource).unwrap()
}

/// Everything the subscriber has been sent so far.
fn seen(watch: &mut Subscription<WatchEvent>) -> Vec<WatchEvent> {
    std::iter::from_fn(|| watch.try_recv().expect("no event is lost")).collect()
}

/// Runs `work` in `writers` threads that start at the same moment.
fn at_once(writers: usize, work: impl Fn(usize) + Sync) {
    let start = Barrier::new(writers);
    std::thread::scope(|scope| {
        for writer in 0..writers {
            let (start, work) = (&start, &work);
            scope.spawn(move || {
                start.wait();
                work(writer);
            });
        }
    });
}

// ── One counter ───────────────────────────────────────────────────────────────

#[test]
fn every_write_gets_a_higher_version_than_the_one_before() {
    let store = ResourceStore::new();
    let versions = [
        store.create(settings("a", "1")).unwrap(),
        store.create(settings("b", "1")).unwrap(),
        store.update(settings("a", "2")).unwrap(),
        store.delete("ConfigMap", NS, "b").unwrap(),
        store.create(settings("b", "2")).unwrap(),
    ]
    .map(|written| version(&written));
    assert!(versions[0] > 0, "0 says that there is no version");
    assert!(
        versions.windows(2).all(|pair| pair[0] < pair[1]),
        "{versions:?}"
    );
}

#[test]
fn the_stored_the_returned_and_the_published_object_are_the_same() {
    let store = ResourceStore::new();
    let mut watch = store.subscribe();
    let created = store.create(settings("a", "1")).unwrap();
    assert_eq!(as_json(&stored(&store, "a")), as_json(&created));
    let updated = store.update(settings("a", "2")).unwrap();
    assert_eq!(as_json(&stored(&store, "a")), as_json(&updated));
    let deleted = store.delete("ConfigMap", NS, "a").unwrap();

    let published: Vec<Value> = seen(&mut watch)
        .iter()
        .map(|event| as_json(&event.resource))
        .collect();
    let returned = [&created, &updated, &deleted].map(as_json);
    assert_eq!(published, returned);
    assert!(
        version(&updated) < version(&deleted),
        "a deletion is a change with a version of its own"
    );
    assert_eq!(value(&deleted), "2", "the object as it was at the end");
}

#[test]
fn a_new_object_that_carries_a_version_is_refused() {
    let store = ResourceStore::new();
    let mut watch = store.subscribe();
    let refused = store.create(settings_at(7, "a", "1")).unwrap_err();
    assert!(matches!(refused, ApiError::Invalid(_)), "{refused:?}");
    assert!(store.get("ConfigMap", NS, "a").is_err());
    assert!(seen(&mut watch).is_empty());
}

// ── Conflicts ─────────────────────────────────────────────────────────────────

#[test]
fn an_update_that_names_the_stored_version_is_written() {
    let store = ResourceStore::new();
    let read = store.create(settings("a", "1")).unwrap();
    let written = store.update(settings_at(version(&read), "a", "2")).unwrap();
    assert_eq!(value(&written), "2");
    assert!(version(&read) < version(&written));
}

#[test]
fn an_update_that_names_another_version_is_refused_and_changes_nothing() {
    let store = ResourceStore::new();
    let first = store.create(settings("a", "1")).unwrap();
    let second = store.update(settings("a", "2")).unwrap();
    let mut watch = store.subscribe();
    for other in [version(&first), version(&second) + 1, u64::MAX] {
        let refused = store.update(settings_at(other, "a", "3")).unwrap_err();
        assert!(matches!(refused, ApiError::Conflict(_)), "{refused:?}");
    }
    assert_eq!(as_json(&stored(&store, "a")), as_json(&second));
    assert!(seen(&mut watch).is_empty());
}

#[test]
fn an_update_without_a_version_goes_over_whatever_is_there() {
    let store = ResourceStore::new();
    store.create(settings("a", "1")).unwrap();
    store.update(settings("a", "2")).unwrap();
    store.update(settings("a", "3")).unwrap();
    assert_eq!(value(&stored(&store, "a")), "3");
}

#[test]
fn an_update_of_an_object_that_was_deleted_is_not_found() {
    let store = ResourceStore::new();
    let read = store.create(settings("a", "1")).unwrap();
    store.delete("ConfigMap", NS, "a").unwrap();
    for version in [version(&read), 0] {
        let refused = store.update(settings_at(version, "a", "2")).unwrap_err();
        assert!(matches!(refused, ApiError::NotFound { .. }), "{refused:?}");
    }
    assert_eq!(store.count("ConfigMap"), 0);
}

#[test]
fn a_version_from_before_the_object_was_created_again_is_refused() {
    let store = ResourceStore::new();
    let read = store.create(settings("a", "1")).unwrap();
    store.delete("ConfigMap", NS, "a").unwrap();
    store.create(settings("a", "2")).unwrap();
    let refused = store
        .update(settings_at(version(&read), "a", "3"))
        .unwrap_err();
    assert!(matches!(refused, ApiError::Conflict(_)), "{refused:?}");
    assert_eq!(value(&stored(&store, "a")), "2");
}

/// An object stays the same one when it is replaced, whatever the sender put
/// into the two fields that the server fills in.
#[test]
fn an_update_keeps_the_uid_and_the_time_of_creation() {
    let store = ResourceStore::new();
    let created = store.create(settings("a", "1")).unwrap();
    let mut sent = ObjectMeta::new("a", NS);
    sent.creation_timestamp += chrono::TimeDelta::days(1);
    assert_ne!(sent.uid, created.metadata().uid);
    let written = store
        .update(Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: sent,
            data: HashMap::new(),
        }))
        .unwrap();
    assert_eq!(written.metadata().uid, created.metadata().uid);
    assert_eq!(
        written.metadata().creation_timestamp,
        created.metadata().creation_timestamp
    );
}

// ── Several writers at once ───────────────────────────────────────────────────

#[test]
fn no_increment_of_several_writers_is_lost() {
    const WRITERS: usize = 8;
    const EACH: usize = 25;
    for round in 0..20 {
        let store = ResourceStore::new();
        store.create(settings("counter", "0")).unwrap();
        at_once(WRITERS, |_| {
            for _ in 0..EACH {
                loop {
                    let read = stored(&store, "counter");
                    let next = value(&read).parse::<usize>().unwrap() + 1;
                    let sent = settings_at(version(&read), "counter", &next.to_string());
                    match store.update(sent) {
                        Ok(_) => break,
                        Err(ApiError::Conflict(_)) => continue,
                        Err(other) => panic!("{other:?}"),
                    }
                }
            }
        });
        assert_eq!(
            value(&stored(&store, "counter")),
            (WRITERS * EACH).to_string(),
            "round {round}"
        );
    }
}

#[test]
fn of_several_creations_of_one_name_one_succeeds() {
    for round in 0..200 {
        let store = ResourceStore::new();
        let mut watch = store.subscribe();
        let created = AtomicUsize::new(0);
        at_once(8, |writer| {
            match store.create(settings("one", &writer.to_string())) {
                Ok(_) => {
                    created.fetch_add(1, Ordering::Relaxed);
                }
                Err(ApiError::AlreadyExists { .. }) => {}
                Err(other) => panic!("{other:?}"),
            }
        });
        assert_eq!(created.into_inner(), 1, "round {round}");
        assert_eq!(seen(&mut watch).len(), 1, "round {round}");
    }
}

/// Whoever follows the events from the start has the same objects as the
/// store, at every moment and at the end.
#[test]
fn watchers_see_the_changes_in_the_order_of_their_versions() {
    for round in 0..60 {
        let store = ResourceStore::new();
        let mut watch = store.subscribe();
        at_once(8, |writer| {
            for step in 0..60 {
                let name = format!("shared-{}", step % 3);
                let sent = settings(&name, &format!("{writer}/{step}"));
                // Another writer may have been faster: a refusal is no change.
                let _ = match (writer + step) % 4 {
                    0 => store.create(sent),
                    1 => store.delete("ConfigMap", NS, &name),
                    _ => store.update(sent),
                };
            }
        });

        let events = seen(&mut watch);
        let versions: Vec<u64> = events.iter().map(|e| version(&e.resource)).collect();
        assert!(
            versions.windows(2).all(|pair| pair[0] < pair[1]),
            "round {round}: {versions:?}"
        );

        let mut followed = BTreeMap::new();
        for event in &events {
            let name = event.resource.name().to_string();
            let before = match event.event_type {
                WatchEventType::Deleted => followed.remove(&name),
                _ => followed.insert(name, as_json(&event.resource)),
            };
            let was_new = matches!(event.event_type, WatchEventType::Added);
            assert_eq!(before.is_none(), was_new, "round {round}: {event:?}");
        }
        let held: BTreeMap<String, Value> = store
            .list_all()
            .iter()
            .map(|resource| (resource.name().to_string(), as_json(resource)))
            .collect();
        assert_eq!(followed, held, "round {round}");
    }
}

// ── Over HTTP ─────────────────────────────────────────────────────────────────

fn pod(name: &str) -> Resource {
    let mut metadata = ObjectMeta::new(name, NS);
    metadata.resource_version = 0;
    Resource::Pod(Pod {
        api_version: "v1".into(),
        kind: "Pod".into(),
        metadata,
        spec: PodSpec {
            containers: vec![ContainerDef {
                name: "main".into(),
                image: "registry.example.com/web:1".into(),
                ..ContainerDef::default()
            }],
            ..PodSpec::default()
        },
        status: PodStatus::default(),
    })
}

/// Serves `store` on a free port of 127.0.0.1; the address with `path` behind it.
async fn serve(store: Arc<ResourceStore>, path: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = cave_apiserver::router(store);
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}{path}")
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn a_conflict_is_answered_with_409_and_a_status() {
    let store = Arc::new(ResourceStore::new());
    let created = store.create(pod("web")).unwrap();
    let url = serve(store.clone(), "/api/v1/namespaces/default/pods/web/status").await;
    let mut body = as_json(&created);
    // A write that changes nothing gets no version (`etcd3/store.go`,
    // `GuaranteedUpdate`: "no-op"), so this one changes something.
    body["status"]["message"] = json!("first");

    let answer = client().put(&url).json(&body).send().await.unwrap();
    assert_eq!(answer.status(), 200);
    let written: Value = answer.json().await.unwrap();
    assert_eq!(written, as_json(&store.get("Pod", NS, "web").unwrap()));
    let number = |object: &Value| -> u64 {
        let version = object["metadata"]["resourceVersion"].as_str().unwrap();
        version.parse().unwrap()
    };
    assert!(number(&written) > number(&body));

    // Another request with the version of the first: that is not the stored one now.
    body["status"]["message"] = json!("second");
    let answer = client().put(&url).json(&body).send().await.unwrap();
    assert_eq!(answer.status(), 409);
    assert_eq!(answer.headers()["content-type"], "application/json");
    let status: Value = answer.json().await.unwrap();
    assert_eq!(
        status,
        json!({
            "kind": "Status",
            "apiVersion": "v1",
            "metadata": {},
            "status": "Failure",
            "message": "Operation cannot be fulfilled on pods \"web\": the object has been \
                        modified; please apply your changes to the latest version and try again",
            "reason": "Conflict",
            "details": { "name": "web", "kind": "pods" },
            "code": 409
        })
    );
    assert_eq!(written, as_json(&store.get("Pod", NS, "web").unwrap()));

    // What the status says to do: take the latest version and try again.
    body["metadata"]["resourceVersion"] = written["metadata"]["resourceVersion"].clone();
    let answer = client().put(&url).json(&body).send().await.unwrap();
    assert_eq!(answer.status(), 200);
}

#[tokio::test]
async fn a_new_object_that_carries_a_version_is_answered_with_an_error() {
    let store = Arc::new(ResourceStore::new());
    let url = serve(store.clone(), "/api/v1/namespaces/default/pods").await;
    let mut body = as_json(&pod("web"));

    // 500, as in `tests/kubernetes/recorded.json`, "a version on a new object":
    // `registry/rest/create.go` has no better error for it.
    body["metadata"]["resourceVersion"] = json!("7");
    let answer = client().post(&url).json(&body).send().await.unwrap();
    assert_eq!(answer.status(), 500);
    assert_eq!(store.count("Pod"), 0);

    body["metadata"]["resourceVersion"] = json!("");
    let answer = client().post(&url).json(&body).send().await.unwrap();
    assert_eq!(answer.status(), 201);
    let created: Value = answer.json().await.unwrap();
    assert_ne!(created["metadata"]["resourceVersion"], "");
    assert_eq!(created, as_json(&store.get("Pod", NS, "web").unwrap()));

    let answer = client().post(&url).json(&body).send().await.unwrap();
    assert_eq!(answer.status(), 409, "the name is taken now");
}

#[tokio::test]
async fn of_several_requests_with_the_same_version_one_is_written() {
    for round in 0..20 {
        let store = Arc::new(ResourceStore::new());
        let created = store.create(pod("web")).unwrap();
        let url = serve(store.clone(), "/api/v1/namespaces/default/pods/web/status").await;
        let mut watch = store.subscribe();

        let mut requests = tokio::task::JoinSet::new();
        for writer in 0..8 {
            let (url, mut body) = (url.clone(), as_json(&created));
            body["status"]["message"] = json!(format!("writer {writer}"));
            requests.spawn(async move { client().put(url).json(&body).send().await.unwrap() });
        }
        let mut codes: Vec<u16> = requests
            .join_all()
            .await
            .iter()
            .map(|answer| answer.status().as_u16())
            .collect();
        codes.sort_unstable();
        assert_eq!(codes, [200, 409, 409, 409, 409, 409, 409, 409], "{round}");
        assert_eq!(seen(&mut watch).len(), 1, "round {round}");
    }
}
