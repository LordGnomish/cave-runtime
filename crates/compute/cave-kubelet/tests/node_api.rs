// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The whole kubelet over HTTP: against a small server of the test, with an
//! engine of the test. It needs nothing of the computer, so it runs
//! everywhere. `node_real.rs` has the same against Kubernetes itself.

#![cfg(target_os = "linux")]

#[path = "common/fake.rs"]
mod fake;
#[path = "common/small.rs"]
mod small;

use cave_kubelet::node::clock::Clock;
use cave_kubelet::node::cluster::{ApiCluster, Cluster, Lookup, TokenWish};
use cave_kubelet::node::config::NodeConfig;
use cave_kubelet::node::measure::{Disk, Memory};
use cave_kubelet::node::nodeobject::{conditions, Health};
use cave_kubelet::node::pods::Parts;
use cave_kubelet::node::run::run_with;
use cave_kubelet::node::server::ServerConfig;
use fake::{Fake, FakeImages, FakeNetwork};
use serde_json::{json, Value};
use small::Small;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const POD: &str = "/api/v1/namespaces/shop/pods/web";
const NODE: &str = "/api/v1/nodes/n1";
const LEASE: &str = "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/n1";

async fn until(what: &str, done: impl Fn() -> bool) {
    let begin = Instant::now();
    while !done() {
        assert!(begin.elapsed() < Duration::from_secs(30), "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn pod(node: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web", "namespace": "shop"},
        "spec": {"nodeName": node, "containers": [{"name": "a", "image": "example.org/app:v1"}]},
        "status": {"phase": "Pending", "written": "by somebody else"}
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kubelet_takes_its_pods_and_no_others() {
    let small = Small::start().await;
    small.put(POD, pod("n1"));
    small.put("/api/v1/namespaces/shop/pods/other", pod("n2"));
    let dir = tempfile::tempdir().unwrap();
    let engine = Fake::new(Clock::of_computer());
    let mut config = NodeConfig::new("n1", dir.path());
    config.host_ips = vec!["192.0.2.10".parse().unwrap()];
    config.capacity = [("cpu", 4000), ("memory", 8 << 30), ("pods", 110)]
        .map(|(name, amount)| (name.to_string(), amount))
        .into();
    config.node_status_period = Duration::from_millis(100);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    config.server = Some(ServerConfig {
        address,
        certificate: None,
        client_ca: None,
    });
    let parts = Parts {
        config: Arc::new(config),
        clock: Clock::of_computer(),
        runtime: engine.clone(),
        images: Arc::new(FakeImages::default()),
        network: Arc::new(FakeNetwork::default()),
        cluster: ApiCluster::new(small.client(), "n1"),
    };
    let stop = CancellationToken::new();
    let kubelet = tokio::spawn(run_with(small.client(), parts, stop.clone()));

    let phase = || small.get(POD).map(|pod| pod["status"]["phase"].clone());
    until("the pod runs", || phase() == Some(json!("Running"))).await;
    let status = small.get(POD).unwrap()["status"].clone();
    assert_eq!(status["written"], "by somebody else");
    assert_eq!(status["podIPs"], json!([{"ip": "10.42.0.2"}]));
    let other = small.get("/api/v1/namespaces/shop/pods/other").unwrap();
    assert_eq!(other["status"]["phase"], "Pending");
    assert_eq!(engine.running(), ["a"]);

    // The node is there, ready, and what others say about it stays.
    until("the node is ready", || {
        let node = small.get(NODE).unwrap_or_default();
        let conditions = node["status"]["conditions"].as_array().cloned();
        let mut conditions = conditions.unwrap_or_default().into_iter();
        conditions.any(|c| c["type"] == "Ready" && c["status"] == "True")
    })
    .await;
    let node = small.get(NODE).unwrap();
    assert_eq!(node["status"]["capacity"]["cpu"], "4");
    assert_eq!(node["status"]["capacity"]["memory"], "8388608Ki");
    assert_eq!(
        node["status"]["nodeInfo"]["containerRuntimeVersion"],
        "fake://1"
    );
    until("the lease is there", || small.get(LEASE).is_some()).await;
    let lease = small.get(LEASE).unwrap();
    assert_eq!(lease["spec"]["holderIdentity"], "n1");
    assert_eq!(lease["metadata"]["ownerReferences"][0]["name"], "n1");
    // One that somebody deleted comes back.
    small.delete(NODE);

    // The port asks the apiserver who may.
    let client = reqwest::Client::builder();
    let client = client
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .build()
        .unwrap();
    let pods = format!("https://{address}/pods");
    let get = |token: Option<&str>| {
        let request = client.get(&pods);
        match token {
            Some(token) => request.bearer_auth(token).send(),
            None => request.send(),
        }
    };
    assert_eq!(get(None).await.unwrap().status(), 401);
    assert_eq!(get(Some("something")).await.unwrap().status(), 401);
    assert_eq!(get(Some("i am anna")).await.unwrap().status(), 403);
    let answer = get(Some("i am admin")).await.unwrap();
    assert_eq!(answer.status(), 200);
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(answer["items"].as_array().unwrap().len(), 1);
    // The answers are remembered for a while.
    for _ in 0..5 {
        get(Some("i am admin")).await.unwrap();
    }
    let calls = small.calls();
    let reviews = calls
        .iter()
        .filter(|(_, path)| path.ends_with("/tokenreviews"));
    assert_eq!(reviews.count(), 3);

    // Somebody deletes the pod: it ends here, and then its object goes.
    let mut marked = small.get(POD).unwrap();
    marked["metadata"]["deletionTimestamp"] = json!("2023-11-14T22:30:00Z");
    marked["metadata"]["deletionGracePeriodSeconds"] = json!(3);
    small.put(POD, marked);
    until("the pod is gone", || small.get(POD).is_none()).await;
    assert_eq!(engine.count("stop a 3"), 1);
    until("nothing is left", || engine.there() == (0, 0, 0)).await;
    until("the node is back", || small.get(NODE).is_some()).await;
    // It never touched the pod of another node.
    let calls = small.calls();
    assert!(calls.iter().all(|(_, path)| !path.contains("/pods/other")));

    stop.cancel();
    kubelet.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_read_is_good_as_long_as_nobody_answers() {
    let small = Small::start().await;
    let path = "/api/v1/namespaces/shop/configmaps/settings";
    small.put(
        path,
        json!({"metadata": {"name": "settings"}, "data": {"a": "1"}}),
    );
    let cluster = ApiCluster::new(small.client(), "n1");
    let get = || cluster.config_map("shop", "settings");
    let Ok(Lookup::Found(map)) = get().await else {
        panic!("it is there")
    };
    assert_eq!(map.data.unwrap()["a"], "1");
    let Ok(Lookup::Missing(why)) = cluster.config_map("shop", "other").await else {
        panic!("it is not there")
    };
    assert_eq!(why, "configmap \"other\" not found");
    let wish = TokenWish {
        namespace: "shop".into(),
        account: "default".into(),
        audience: None,
        seconds: 3600,
        pod_name: "web".into(),
        pod_uid: "u-1".into(),
    };
    let token = cluster.token(&wish).await.unwrap();
    assert_eq!(token.text, "made for web");
    let left = (token.expires_at - chrono::Utc::now()).num_seconds();
    assert!((3590..=3600).contains(&left));
}

#[test]
fn the_conditions_follow_from_what_was_measured() {
    let now = chrono::Utc::now();
    let good = Health {
        runtime: Ok(()),
        network: Ok(()),
        memory: Memory {
            total: 8 << 30,
            available: 1 << 30,
        },
        disks: vec![Disk {
            size: 1000,
            available: 500,
            inodes: 1000,
            inodes_free: 500,
        }],
        processes: (100, 1000),
    };
    let of = |health: &Health| -> Vec<(String, String)> {
        let conditions = conditions(health, now);
        let conditions = conditions.as_array().unwrap().iter();
        let text = |value: &Value| value.as_str().unwrap().to_string();
        conditions
            .map(|c| (text(&c["type"]), text(&c["status"])))
            .collect()
    };
    let changed = |change: fn(&mut Health)| -> Vec<String> {
        let mut health = good.clone();
        change(&mut health);
        let (now, before) = (of(&health), of(&good));
        let changed = now.into_iter().zip(before).filter(|(a, b)| a != b);
        changed.map(|(now, _)| now.0).collect()
    };
    let expected = [
        ("MemoryPressure", "False"),
        ("DiskPressure", "False"),
        ("PIDPressure", "False"),
        ("NetworkUnavailable", "False"),
        ("Ready", "True"),
    ]
    .map(|(kind, status)| (kind.to_string(), status.to_string()));
    assert_eq!(of(&good), expected);
    assert_eq!(
        changed(|h| h.memory.available = 50 << 20),
        ["MemoryPressure"]
    );
    assert_eq!(changed(|h| h.disks[0].available = 99), ["DiskPressure"]);
    assert_eq!(changed(|h| h.disks[0].inodes_free = 49), ["DiskPressure"]);
    // A file system without a fixed number of inodes.
    assert!(changed(|h| (h.disks[0].inodes, h.disks[0].inodes_free) = (0, 0)).is_empty());
    assert_eq!(changed(|h| h.processes.0 = 901), ["PIDPressure"]);
    assert_eq!(
        changed(|h| h.network = Err("no".into())),
        ["NetworkUnavailable"]
    );
    assert_eq!(changed(|h| h.runtime = Err("no".into())), ["Ready"]);
}

#[tokio::test]
async fn the_same_event_again_is_counted_and_not_written_again() {
    let small = Small::start().await;
    let cluster = ApiCluster::new(small.client(), "n1");
    let mut of = pod("n1");
    of["metadata"]["uid"] = json!("u-1");
    let of = serde_json::from_value(of).unwrap();
    for _ in 0..3 {
        cluster.event(&of, true, "BackOff", "it waits").await;
    }
    cluster.event(&of, false, "Pulled", "it is there").await;
    let events = || -> Vec<Value> {
        let made = small.calls().into_iter();
        let made = made.filter(|(method, _)| method == "PATCH" || method == "POST");
        assert!(made.clone().all(|(_, path)| path.starts_with(EVENTS)));
        small.all(EVENTS)
    };
    let there = events();
    assert_eq!(there.len(), 2);
    let paused = there
        .iter()
        .find(|event| event["reason"] == "BackOff")
        .unwrap();
    assert_eq!(
        (&paused["count"], &paused["type"]),
        (&json!(3), &json!("Warning"))
    );
    assert_eq!(paused["message"], "it waits");
    assert_eq!(
        paused["source"],
        json!({"component": "kubelet", "host": "n1"})
    );
    let about = &paused["involvedObject"];
    assert_eq!(
        (&about["kind"], &about["uid"]),
        (&json!("Pod"), &json!("u-1"))
    );
    assert!(paused["firstTimestamp"].is_string() && paused["lastTimestamp"].is_string());
    // One pod does not fill the store, whatever goes wrong with it.
    for n in 0..100 {
        cluster
            .event(&of, true, "Failed", &format!("the try {n}"))
            .await;
    }
    assert_eq!(events().len(), 25);
}

const EVENTS: &str = "/api/v1/namespaces/shop/events";
