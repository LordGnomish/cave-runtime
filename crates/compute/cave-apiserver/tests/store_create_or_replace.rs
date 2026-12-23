// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `create_or_replace`, on which an "apply" can be built: whoever watches the
//! store hears of it, and so does the log, which is written from the events.
//!
//! In Kubernetes this is `Store.Update` with `forceAllowCreate`
//! (kubernetes/kubernetes v1.36.0, `staging/src/k8s.io/apiserver/pkg/registry/
//! generic/registry/store.go`).

use cave_apiserver::error::ApiError;
use cave_apiserver::resources::{ObjectMeta, Pod, PodSpec, PodStatus, Resource};
use cave_apiserver::store::{ResourceStore, WatchEvent, WatchEventType};
use cave_kernel::eventbus::Subscription;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Barrier;

const NS: &str = "default";

/// A pod without a version.
fn pod(name: &str, restart_policy: &str, phase: &str) -> Pod {
    let mut metadata = ObjectMeta::new(name, NS);
    metadata.resource_version = 0;
    Pod {
        api_version: "v1".into(),
        kind: "Pod".into(),
        metadata,
        spec: PodSpec {
            restart_policy: restart_policy.into(),
            ..PodSpec::default()
        },
        status: PodStatus {
            phase: phase.into(),
            ..PodStatus::default()
        },
    }
}

fn version(resource: &Resource) -> u64 {
    resource.metadata().resource_version
}

fn as_json(resource: &Resource) -> Value {
    serde_json::to_value(resource).unwrap()
}

fn seen(watch: &mut Subscription<WatchEvent>) -> Vec<WatchEvent> {
    std::iter::from_fn(|| watch.try_recv().expect("no event is lost")).collect()
}

#[test]
fn a_name_that_is_free_is_created_and_watchers_see_it_added() {
    let store = ResourceStore::new();
    let mut watch = store.subscribe();
    let sent = Resource::Pod(pod("web", "Always", "Pending"));
    let written = store.create_or_replace(sent).unwrap();
    assert!(matches!(written.event_type, WatchEventType::Added));
    assert!(version(&written.resource) > 0);

    let events = seen(&mut watch);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].event_type, WatchEventType::Added));
    let stored = as_json(&store.get("Pod", NS, "web").unwrap());
    assert_eq!(as_json(&events[0].resource), stored);
    assert_eq!(as_json(&written.resource), stored);
}

#[test]
fn a_name_that_is_taken_is_replaced_and_watchers_see_it_modified() {
    let store = ResourceStore::new();
    let created = store
        .create(Resource::Pod(pod("web", "Always", "Pending")))
        .unwrap();
    let mut watch = store.subscribe();
    let sent = Resource::Pod(pod("web", "Never", "Running"));
    let written = store.create_or_replace(sent).unwrap();
    assert!(matches!(written.event_type, WatchEventType::Modified));

    let Resource::Pod(replaced) = &written.resource else {
        unreachable!()
    };
    assert_eq!(replaced.spec.restart_policy, "Never");
    assert_eq!(replaced.status.phase, "Pending", "as with an update");
    assert_eq!(replaced.metadata.uid, created.metadata().uid);
    assert!(version(&created) < version(&written.resource));

    let events = seen(&mut watch);
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].event_type, WatchEventType::Modified));
    assert_eq!(as_json(&events[0].resource), as_json(&written.resource));
}

#[test]
fn a_version_that_is_not_the_stored_one_is_refused() {
    let store = ResourceStore::new();
    let read = store
        .create(Resource::Pod(pod("web", "Always", "Pending")))
        .unwrap();
    let written = store.create_or_replace(read.clone()).unwrap();
    let mut watch = store.subscribe();
    let refused = store.create_or_replace(read).unwrap_err();
    assert!(matches!(refused, ApiError::Conflict(_)), "{refused:?}");

    // Who names a version has read the object. If it is gone, that knowledge
    // is out of date, and it does not come back.
    store.delete("Pod", NS, "web").unwrap();
    let refused = store.create_or_replace(written.resource).unwrap_err();
    assert!(matches!(refused, ApiError::Conflict(_)), "{refused:?}");
    assert_eq!(store.count("Pod"), 0);
    assert_eq!(seen(&mut watch).len(), 1, "the deletion");
}

#[test]
fn of_several_writers_at_once_one_creates_and_the_others_replace() {
    const WRITERS: usize = 8;
    for round in 0..200 {
        let store = ResourceStore::new();
        let mut watch = store.subscribe();
        let created = AtomicUsize::new(0);
        let start = Barrier::new(WRITERS);
        std::thread::scope(|scope| {
            for _ in 0..WRITERS {
                scope.spawn(|| {
                    start.wait();
                    let sent = Resource::Pod(pod("web", "Always", "Pending"));
                    let written = store.create_or_replace(sent).unwrap();
                    if matches!(written.event_type, WatchEventType::Added) {
                        created.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(created.into_inner(), 1, "round {round}");
        let events = seen(&mut watch);
        assert_eq!(events.len(), WRITERS, "round {round}");
        assert!(matches!(events[0].event_type, WatchEventType::Added));
        let versions: Vec<u64> = events.iter().map(|e| version(&e.resource)).collect();
        assert!(
            versions.windows(2).all(|pair| pair[0] < pair[1]),
            "round {round}: {versions:?}"
        );
    }
}
