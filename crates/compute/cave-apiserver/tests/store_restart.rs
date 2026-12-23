// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A store that is filled again from a snapshot and a log: it holds what the
//! one before held, and its versions go on above every version that was given.
//!
//! The files themselves are written and read by cave-runtime
//! (`cluster_runtime::apiserver_persist`), which has the tests with files.

use cave_apiserver::resources::{ConfigMap, ObjectMeta, Resource};
use cave_apiserver::store::{ResourceStore, Snapshot, WatchEvent, WatchEventType};
use serde_json::{json, Value};
use std::collections::HashMap;

const NS: &str = "default";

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

/// Everything in the store, in one order.
fn held(store: &ResourceStore) -> Value {
    let mut objects = store.list_all();
    objects.sort_by(|a, b| a.name().cmp(b.name()));
    serde_json::to_value(objects).unwrap()
}

fn value(store: &ResourceStore, name: &str) -> Option<String> {
    match store.get("ConfigMap", NS, name) {
        Ok(Resource::ConfigMap(settings)) => settings.data.get("value").cloned(),
        _ => None,
    }
}

/// Runs `work` on a store and returns it with the events it published.
fn with_events(
    store: ResourceStore,
    work: impl Fn(&ResourceStore),
) -> (ResourceStore, Vec<WatchEvent>) {
    let mut watch = store.subscribe();
    work(&store);
    let events = std::iter::from_fn(|| watch.try_recv().expect("no event is lost")).collect();
    (store, events)
}

/// The snapshot as it comes back from the disk.
fn through_json(snapshot: &Snapshot) -> Snapshot {
    Snapshot::from_json(&serde_json::to_vec(snapshot).unwrap()).unwrap()
}

#[test]
fn a_snapshot_holds_the_highest_version_even_if_no_object_has_it() {
    let store = ResourceStore::new();
    store.create(settings("a", "1")).unwrap();
    store.create(settings("b", "1")).unwrap();
    let last = store.delete("ConfigMap", NS, "b").unwrap();

    let snapshot = store.snapshot();
    assert_eq!(snapshot.resource_version, version(&last));
    assert_eq!(snapshot.items.len(), 1);

    let restored = ResourceStore::new();
    restored.restore_snapshot(through_json(&snapshot));
    assert_eq!(held(&restored), held(&store));
    let next = restored.create(settings("b", "2")).unwrap();
    assert!(version(&last) < version(&next));
}

#[test]
fn a_log_alone_restores_the_objects_and_the_highest_version() {
    let (store, events) = with_events(ResourceStore::new(), |store| {
        store.create(settings("a", "1")).unwrap();
        store.create(settings("b", "1")).unwrap();
        store.update(settings("a", "2")).unwrap();
        store.delete("ConfigMap", NS, "b").unwrap();
    });
    let last = version(&events.last().unwrap().resource);

    let restored = ResourceStore::new();
    let mut watch = restored.subscribe();
    for event in events {
        assert!(restored.restore_change(event));
    }
    assert_eq!(held(&restored), held(&store));
    assert!(
        watch.try_recv().unwrap().is_none(),
        "nobody is told: nothing changed"
    );
    let next = restored.create(settings("b", "2")).unwrap();
    assert!(last < version(&next));
}

#[test]
fn a_log_that_goes_on_behind_the_snapshot_adds_what_came_after_it() {
    let (store, mut events) = with_events(ResourceStore::new(), |store| {
        store.create(settings("a", "1")).unwrap();
        store.create(settings("b", "1")).unwrap();
        store.create(settings("c", "1")).unwrap();
    });
    let snapshot = store.snapshot();
    let (store, after) = with_events(store, |store| {
        store.update(settings("a", "2")).unwrap();
        store.delete("ConfigMap", NS, "c").unwrap();
        store.create(settings("d", "1")).unwrap();
    });
    events.extend(after);

    let restored = ResourceStore::new();
    restored.restore_snapshot(through_json(&snapshot));
    let repeated = events
        .into_iter()
        .filter(|event| restored.restore_change(event.clone()))
        .count();
    assert_eq!(repeated, 3, "the first three are in the snapshot");
    assert_eq!(held(&restored), held(&store));
}

/// The log can lack changes: its writer is behind the store, and may lose
/// events when it falls back too far. A record that is older than the snapshot
/// then says less than the snapshot does.
#[test]
fn a_record_that_is_older_than_the_snapshot_does_not_undo_it() {
    let (store, events) = with_events(ResourceStore::new(), |store| {
        store.create(settings("changed", "1")).unwrap();
        store.create(settings("deleted", "1")).unwrap();
        store.update(settings("changed", "2")).unwrap();
        store.delete("ConfigMap", NS, "deleted").unwrap();
    });
    let restored = ResourceStore::new();
    restored.restore_snapshot(through_json(&store.snapshot()));
    for creation in events.into_iter().take(2) {
        assert!(!restored.restore_change(creation));
    }
    assert_eq!(value(&restored, "changed").as_deref(), Some("2"));
    assert_eq!(value(&restored, "deleted"), None);
    assert_eq!(held(&restored), held(&store));
}

#[test]
fn versions_that_are_left_out_are_not_given() {
    let store = ResourceStore::new();
    let first = store.create(settings("a", "1")).unwrap();
    store.skip_versions(1000);
    let second = store.create(settings("b", "1")).unwrap();
    assert!(version(&second) > version(&first) + 1000);
}

/// A snapshot has two numbers. Records up to the first are passed over when a
/// log is repeated, so it is the version of the last change that is in the
/// snapshot; versions go on above the second.
#[test]
fn a_snapshot_does_not_claim_changes_for_versions_that_were_left_out() {
    let store = ResourceStore::new();
    let last = store.create(settings("a", "1")).unwrap();
    store.skip_versions(1000);
    let snapshot = through_json(&store.snapshot());
    assert_eq!(snapshot.resource_version, version(&last));
    assert_eq!(snapshot.highest_version, version(&last) + 1000);

    let restored = ResourceStore::new();
    restored.restore_snapshot(snapshot.clone());
    let elsewhere = settings_at(version(&last) + 1, "b", "of another process");
    assert!(restored.restore_change(WatchEvent {
        event_type: WatchEventType::Added,
        resource: elsewhere,
    }));
    let next = restored.create(settings("c", "1")).unwrap();
    assert!(version(&next) > snapshot.highest_version);
}

// ── Files from before the store gave versions ─────────────────────────────────
//
// They hold the versions that clients sent. The snapshot is a list of objects,
// without a version of its own.

fn old_form(objects: &[Resource]) -> Snapshot {
    Snapshot::from_json(&serde_json::to_vec(objects).unwrap()).unwrap()
}

#[test]
fn a_snapshot_in_the_old_form_is_read_and_the_versions_go_on_above_it() {
    let restored = ResourceStore::new();
    restored.restore_snapshot(old_form(&[
        settings_at(1, "a", "kept"),
        settings_at(500, "b", "kept"),
        settings_at(1, "c", "kept"),
    ]));
    assert_eq!(restored.count("ConfigMap"), 3);
    let read = restored.get("ConfigMap", NS, "b").unwrap();
    assert_eq!(version(&read), 500, "an object keeps the version it has");
    let next = restored.update(read).unwrap();
    assert!(version(&next) > 500);
}

/// With a snapshot in the old form nothing says up to where it goes, so the
/// log is repeated in its order, whatever versions stand in it.
#[test]
fn an_old_log_is_repeated_in_its_order() {
    let change = |event_type, resource| WatchEvent {
        event_type,
        resource,
    };
    let restored = ResourceStore::new();
    restored.restore_snapshot(old_form(&[
        settings_at(500, "a", "1"),
        settings_at(1, "b", "1"),
    ]));
    for event in [
        change(WatchEventType::Added, settings_at(500, "a", "1")),
        change(WatchEventType::Added, settings_at(1, "b", "1")),
        change(WatchEventType::Modified, settings_at(1, "a", "2")),
        change(WatchEventType::Deleted, settings_at(1, "b", "1")),
        change(WatchEventType::Added, settings_at(1, "c", "1")),
    ] {
        assert!(restored.restore_change(event));
    }
    assert_eq!(value(&restored, "a").as_deref(), Some("2"));
    assert_eq!(value(&restored, "b"), None);
    assert_eq!(value(&restored, "c").as_deref(), Some("1"));
    let next = restored.create(settings("d", "1")).unwrap();
    assert!(version(&next) > 500);
}

/// 0 says "no version", and above 2^64 - 1 there is none: an object with one
/// of these gets a version, as every other has one, and the counter does not
/// start from there.
#[test]
fn a_saved_object_without_a_version_that_can_be_used_gets_one() {
    let restored = ResourceStore::new();
    restored.restore_snapshot(old_form(&[
        settings_at(0, "none", "kept"),
        settings_at(u64::MAX, "too-high", "kept"),
        settings_at(7, "good", "kept"),
    ]));
    let good = restored.get("ConfigMap", NS, "good").unwrap();
    assert_eq!(version(&good), 7);
    for name in ["none", "too-high"] {
        let read = restored.get("ConfigMap", NS, name).unwrap();
        assert!((1..100).contains(&version(&read)), "{name}");
        assert_eq!(value(&restored, name).as_deref(), Some("kept"));
        let written = restored.update(read.clone()).unwrap();
        assert!(version(&read) < version(&written), "{name}");
    }

    // Once there is a snapshot that says up to where it goes, the old records
    // in the log are behind it, those without a usable version too.
    let next = ResourceStore::new();
    next.restore_snapshot(through_json(&restored.snapshot()));
    for old in [0, 7, u64::MAX] {
        assert!(!next.restore_change(WatchEvent {
            event_type: WatchEventType::Added,
            resource: settings_at(old, "too-high", "old"),
        }));
    }
    assert_eq!(held(&next), held(&restored));
}

/// Whatever number a client once sent, it has no effect on what is written
/// after that: the next start finds all of it in the snapshot and the log.
#[test]
fn an_odd_version_in_an_old_file_does_not_spoil_the_changes_after_it() {
    let record = |event_type, resource| WatchEvent {
        event_type,
        resource,
    };
    let limits = [1 << 40, 1 << 52, 1 << 53, 1 << 63];
    let around = limits.iter().flat_map(|at| [at - 1, *at, at + 1]);
    for odd in around.chain([0, 1, 2, u64::MAX - 1, u64::MAX]) {
        let first = ResourceStore::new();
        first.restore_snapshot(old_form(&[
            settings_at(odd, "odd", "1"),
            settings_at(1, "deleted", "1"),
        ]));
        first.skip_versions(1_000_000);
        let at_the_start = through_json(&first.snapshot());
        let (first, new_records) = with_events(first, |store| {
            store.update(settings("odd", "2")).unwrap();
            store.create(settings("added", "1")).unwrap();
            store.delete("ConfigMap", NS, "deleted").unwrap();
        });
        let last = version(&new_records[2].resource);

        for snapshot in [at_the_start, through_json(&first.snapshot())] {
            let second = ResourceStore::new();
            second.restore_snapshot(snapshot);
            // The log still has the old records in front of the new ones.
            for old in [
                record(WatchEventType::Added, settings_at(odd, "odd", "0")),
                record(WatchEventType::Deleted, settings_at(odd, "odd", "0")),
            ] {
                assert!(!second.restore_change(old), "{odd}");
            }
            for new in new_records.clone() {
                second.restore_change(new);
            }
            assert_eq!(held(&second), held(&first), "{odd}");
            let next = second.create(settings("next", "1")).unwrap();
            assert!(last < version(&next), "{odd}");
        }
    }
}

#[test]
fn a_snapshot_that_is_neither_form_is_an_error() {
    let without_versions = r#"{"items":[]}"#;
    for text in ["", "{", "[{}]", "{}", "17", "null", without_versions] {
        assert!(Snapshot::from_json(text.as_bytes()).is_err(), "{text:?}");
    }
    let empty = Snapshot::from_json(b" \n[]").unwrap();
    assert_eq!((empty.resource_version, empty.items.len()), (0, 0));
    let form = serde_json::to_value(ResourceStore::new().snapshot()).unwrap();
    assert_eq!(
        form,
        json!({ "resource_version": 1, "highest_version": 1, "items": [] })
    );
}
