// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Clients that are written in Go may send an object in protobuf. `kubectl
//! create deployment` is one of them.
//!
//! `kubernetes/protobuf.json` has bodies of `kubernetes/recorded.json` as
//! k8s.io/apimachinery v0.34.0 writes them, in base64.

use k8s_openapi::ByteString;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const PROTOBUF: &str = "application/vnd.kubernetes.protobuf";

async fn start() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = cave_apiserver::router(cave_apiserver::new_state());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

async fn post(url: &str, kind: &str, body: Vec<u8>) -> (u16, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(url).header("content-type", kind).body(body);
    let answer = request.send().await.unwrap();
    (answer.status().as_u16(), answer.json().await.unwrap())
}

/// Takes out what differs between two writes of the same body.
fn comparable(object: Value) -> Value {
    // The uid of a job is in its selector and labels too.
    let uid = object["metadata"]["uid"].as_str().unwrap_or("none");
    let text = object.to_string().replace(uid, "uid");
    let mut object: Value = serde_json::from_str(&text).unwrap();
    if let Some(metadata) = object["metadata"].as_object_mut() {
        for field in ["uid", "creationTimestamp", "managedFields"] {
            metadata.remove(field);
        }
    }
    // Every service gets a free address.
    if object["spec"]["clusterIP"]
        .as_str()
        .is_some_and(|ip| ip.starts_with("10.96."))
    {
        object["spec"]["clusterIP"] = Value::Null;
        object["spec"]["clusterIPs"] = Value::Null;
        for port in object["spec"]["ports"].as_array_mut().into_iter().flatten() {
            port["nodePort"] = Value::Null;
        }
    }
    // One second can end between the two.
    if object["kind"] == "PersistentVolume" {
        object["status"]["lastPhaseTransitionTime"] = Value::Null;
    }
    // Protobuf has no difference between an empty list and none.
    if object["rules"] == json!([]) {
        object["rules"] = Value::Null;
    }
    object
}

#[tokio::test]
async fn a_body_in_protobuf_says_the_same_as_in_json() {
    let encoded: BTreeMap<String, ByteString> =
        serde_json::from_str(include_str!("kubernetes/protobuf.json")).unwrap();
    let steps: Vec<Value> = serde_json::from_str(include_str!("kubernetes/recorded.json")).unwrap();
    let url = start().await;
    let mut kinds = BTreeSet::new();
    let mut compared = 0;
    for step in &steps {
        let name = step["name"].as_str().unwrap();
        let Some(protobuf) = encoded.get(name) else {
            continue;
        };
        let path = step["path"].as_str().unwrap();
        let at = format!("{url}{path}");
        let json = step["body"].to_string().into_bytes();
        // The namespaces and what is bound have to be there.
        if path == "/api/v1/namespaces" || name == "a pod to be updated" {
            let (code, answer) = post(&at, "application/json", json.clone()).await;
            assert_eq!(code, 201, "{answer}");
            continue;
        }
        let at = format!("{at}?dryRun=All");
        let (expected_code, expected) = post(&at, "application/json", json).await;
        let (code, answer) = post(&at, PROTOBUF, protobuf.0.clone()).await;
        assert_eq!(code, expected_code, "{name}: {answer}");
        assert_eq!(comparable(answer), comparable(expected), "{name}");
        kinds.insert(step["body"]["kind"].as_str().unwrap());
        compared += 1;
    }
    assert!(compared > 40, "{compared}");
    assert!(kinds.len() > 20, "{kinds:?}");
}

/// Not everything that says it is protobuf is.
#[tokio::test]
async fn a_body_that_is_not_protobuf_is_a_bad_request() {
    let encoded: BTreeMap<String, ByteString> =
        serde_json::from_str(include_str!("kubernetes/protobuf.json")).unwrap();
    let url = start().await;
    let nodes = format!("{url}/api/v1/nodes");
    let node = encoded["a node"].0.clone();
    for body in [b"{}".to_vec(), node[..node.len() - 30].to_vec()] {
        let (code, answer) = post(&nodes, PROTOBUF, body).await;
        assert_eq!(code, 400, "{answer}");
        assert_eq!(answer["reason"], "BadRequest");
    }
    let (code, answer) = post(&nodes, PROTOBUF, node).await;
    assert_eq!(code, 201, "{answer}");
}
