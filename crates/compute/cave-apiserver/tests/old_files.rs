// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A store that was written before the objects had the form of Kubernetes is
//! read, and nothing of it is lost.
//!
//! `old_files/snapshot.json` and `old_files/log.txt` were written by the
//! program at 8f07577: a snapshot with one object of every kind, and the
//! payloads of the log after it, with the type of the change in front. The uids
//! have been replaced. Files from before the store gave versions are read in
//! the tests of cave-runtime, `cluster_runtime.rs`.

use cave_apiserver::resources::Resource;
use cave_apiserver::store::{ResourceStore, Snapshot, WatchEvent, WatchEventType};
use serde_json::{json, Value};

const SNAPSHOT: &str = include_str!("old_files/snapshot.json");
const LOG: &str = include_str!("old_files/log.txt");

fn restored() -> ResourceStore {
    let store = ResourceStore::new();
    store.restore_snapshot(Snapshot::from_json(SNAPSHOT.as_bytes()).unwrap());
    store
}

fn get(store: &ResourceStore, kind: &str, namespace: &str, name: &str) -> Value {
    serde_json::to_value(store.get(kind, namespace, name).unwrap()).unwrap()
}

/// Every plain value of an old object with the fields around it.
fn values(value: &Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                values(value, &format!("{path}.{name}"), out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| values(item, path, out)),
        Value::Null => {}
        Value::String(text) if text.is_empty() => {}
        // Left out when they say nothing, or written as text.
        Value::Bool(false) => {}
        Value::Number(number) if number.as_f64() == Some(0.0) => {}
        Value::String(text) => out.push((path.into(), text.clone())),
        value => out.push((path.into(), value.to_string())),
    }
}

#[test]
fn every_value_of_every_kind_is_there() {
    let store = restored();
    let old: Value = serde_json::from_str(SNAPSHOT).unwrap();
    let items = old["items"].as_array().unwrap();
    assert_eq!(items.len(), 26);
    for old in items {
        let text = |field: &str| old["metadata"][field].as_str().unwrap();
        let kind = old["kind"].as_str().unwrap();
        let new = get(&store, kind, text("namespace"), text("name"));
        let mut found = Vec::new();
        values(&new, "", &mut found);
        let mut before = Vec::new();
        values(old, "", &mut before);
        for (path, value) in before {
            // A template is no object and has none of these; Kubernetes writes
            // times to the second; and what is no base 64 becomes it.
            let of_a_template = path.contains("template") || path.contains("Template");
            if of_a_template && (path.ends_with(".uid") || path.ends_with("_timestamp"))
                || path.ends_with("creation_timestamp")
                || kind == "Secret" && path == ".data.plain"
                || kind == "KubeEvent" && path == ".kind"
            {
                continue;
            }
            assert!(
                found.iter().any(|(_, v)| *v == value),
                "{kind}: {path} = {value} is not in {new}"
            );
        }
        assert_eq!(new["metadata"]["uid"], old["metadata"]["uid"], "{kind}");
        let version = old["metadata"]["resource_version"].to_string();
        assert_eq!(new["metadata"]["resourceVersion"], json!(version), "{kind}");
    }
}

#[test]
fn the_fields_have_their_names_in_kubernetes() {
    let store = restored();
    let pod = get(&store, "Pod", "demo", "web");
    assert_eq!(pod["apiVersion"], "v1");
    let container = &pod["spec"]["containers"][0];
    assert_eq!(
        container["env"][1]["valueFrom"]["secretKeyRef"],
        json!({ "name": "s", "key": "k" })
    );
    assert_eq!(container["livenessProbe"]["httpGet"]["port"], 8080);
    assert_eq!(container["volumeMounts"][0]["mountPath"], "/v");
    assert_eq!(pod["status"]["conditions"][0]["type"], "Ready");
    assert_eq!(pod["status"]["podIP"], "192.0.2.20");
    assert_eq!(pod["metadata"]["ownerReferences"][0]["name"], "web");

    let deployment = get(&store, "Deployment", "demo", "web");
    let rolling = json!({ "type": "RollingUpdate", "rollingUpdate": { "maxUnavailable": 1, "maxSurge": "50%" } });
    assert_eq!(deployment["spec"]["strategy"], rolling);
    assert_eq!(
        deployment["spec"]["template"]["metadata"],
        json!({ "labels": { "app": "web" } })
    );

    let secret = get(&store, "Secret", "demo", "s");
    assert_eq!(
        secret["data"],
        json!({ "encoded": "dGV4dA==", "plain": "anVzdCB0ZXh0" })
    );
    assert_eq!(secret["type"], "Opaque");

    let volume = get(&store, "PersistentVolume", "", "disk");
    assert_eq!(volume["spec"]["persistentVolumeReclaimPolicy"], "Delete");
    let event = get(&store, "Event", "demo", "web.1");
    assert_eq!(
        (&event["kind"], &event["involvedObject"]["name"]),
        (&json!("Event"), &json!("web"))
    );

    // The access rules are read as types.
    let Resource::Role(role) = store.get("Role", "demo", "reader").unwrap() else {
        panic!()
    };
    assert_eq!(role.rules[0].verbs, ["get"]);
}

#[test]
fn the_log_goes_on_after_the_snapshot_and_new_files_can_be_read() {
    let store = restored();
    for line in LOG.lines() {
        let (event_type, resource) = line.split_once(' ').unwrap();
        let event_type = match event_type {
            "Added" => WatchEventType::Added,
            "Modified" => WatchEventType::Modified,
            "Deleted" => WatchEventType::Deleted,
            other => panic!("{other}"),
        };
        let resource = serde_json::from_str(resource).unwrap();
        assert!(store.restore_change(WatchEvent {
            event_type,
            resource
        }));
    }
    assert_eq!(
        get(&store, "Pod", "demo", "web")["spec"]["nodeName"],
        "node-b"
    );
    assert_eq!(get(&store, "ConfigMap", "demo", "late")["data"]["b"], "2");
    assert!(store.get("Service", "demo", "web").is_err());

    let written = serde_json::to_vec(&store.snapshot()).unwrap();
    let again = ResourceStore::new();
    again.restore_snapshot(Snapshot::from_json(&written).unwrap());
    let all = |store: &ResourceStore| serde_json::to_value(store.list_all()).unwrap();
    assert_eq!(all(&again), all(&store));
}
