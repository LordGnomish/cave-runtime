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
use cave_kubelet::node::server::{Listen, ServerConfig};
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
    let kubelet = Kubelet::start(&small);
    let (engine, address) = (kubelet.engine.clone(), kubelet.address);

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

    kubelet.end().await;
}

/// A kubelet with an engine of the test.
struct Kubelet {
    dir: tempfile::TempDir,
    engine: Arc<Fake>,
    address: std::net::SocketAddr,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl Kubelet {
    fn start(small: &Small) -> Self {
        Self::start_with(small, None)
    }

    fn start_with(small: &Small, shown: Option<Arc<cave_kubelet::agent::KubeletState>>) -> Self {
        Self::start_at(small, shown, "192.0.2.10", |address| Listen::At(address))
    }

    /// The same on a node with the address `node`.
    fn start_at(
        small: &Small,
        shown: Option<Arc<cave_kubelet::agent::KubeletState>>,
        node: &str,
        listen: impl Fn(std::net::SocketAddr) -> Listen,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let engine = Fake::new(Clock::of_computer());
        let mut config = NodeConfig::new("n1", dir.path());
        config.host_ips = vec![node.parse().unwrap()];
        config.capacity = [("cpu", 4000), ("memory", 8 << 30), ("pods", 110)]
            .map(|(name, amount)| (name.to_string(), amount))
            .into();
        config.node_status_period = Duration::from_millis(100);
        config.shown = shown;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        config.server = Some(ServerConfig {
            listen: listen(address),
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
        Self {
            dir,
            engine,
            address,
            task: tokio::spawn(run_with(small.client(), parts, stop.clone())),
            stop,
        }
    }

    async fn end(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn where_there_are_no_leases_they_are_asked_for_less_and_less() {
    let small = Small::start().await;
    let leases = "/apis/coordination.k8s.io";
    small.has_no(leases);
    let kubelet = Kubelet::start(&small);
    tokio::time::sleep(Duration::from_secs(8)).await;
    let calls = small.calls().into_iter();
    let tries = calls.filter(|(method, path)| method == "PATCH" && path.starts_with(leases));
    // After one second, two more and four more.
    let tries = tries.count();
    assert!((3..=4).contains(&tries), "{tries}");
    kubelet.end().await;
}

fn a_client() -> reqwest::Client {
    let client = reqwest::Client::builder().no_proxy();
    let client = client.danger_accept_invalid_certs(true);
    client.build().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_port_leaves_room_for_the_pods() {
    use tokio::io::AsyncReadExt;
    let small = Small::start().await;
    let kubelet = Kubelet::start(&small);
    let pods = format!("https://{}/pods", kubelet.address);
    until("the port is open", || {
        std::net::TcpStream::connect(kubelet.address).is_ok()
    })
    .await;
    // Those who said who they are stay.
    let mut known = Vec::new();
    for _ in 0..120 {
        let client = a_client();
        let answer = client.get(&pods).bearer_auth("i am admin").send().await;
        assert_eq!(answer.unwrap().bytes().await.unwrap()[..1], b"{"[..]);
        known.push(client);
    }
    // Of the others there are only some at a time, and only for a while.
    let mut silent = Vec::new();
    for _ in 0..300 {
        silent.push(
            tokio::net::TcpStream::connect(kubelet.address)
                .await
                .unwrap(),
        );
    }
    let mut open = Vec::new();
    for mut stream in silent {
        let answer = stream.read_u8();
        let answer = tokio::time::timeout(Duration::from_millis(20), answer).await;
        if answer.is_err() {
            open.push(stream);
        }
    }
    assert!((1..=100).contains(&open.len()), "{}", open.len());
    for client in &known {
        let answer = client.get(&pods).bearer_auth("i am admin").send().await;
        assert_eq!(answer.unwrap().status(), 200);
    }
    // One that never says who it is has only so long, also if it talks.
    let begin = Instant::now();
    let talks = a_client();
    loop {
        // The first ones make room soon.
        match talks.get(&pods).bearer_auth("i am admin").send().await {
            Ok(answer) => break assert_eq!(answer.status(), 200),
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
        assert!(begin.elapsed() < Duration::from_secs(20));
    }
    for mut stream in open {
        let end = tokio::time::timeout(Duration::from_secs(12), stream.read_u8());
        assert!(end.await.expect("it is still open").is_err());
    }
    kubelet.end().await;
}

/// The port is open where the others of the cluster look for it, and nowhere
/// else.
#[tokio::test(flavor = "multi_thread")]
async fn the_port_is_open_at_the_address_of_the_node_alone() {
    let small = Small::start().await;
    let node = "127.0.0.2";
    let kubelet = Kubelet::start_at(&small, None, node, |address| Listen::AtNode(address.port()));
    let port = kubelet.address.port();
    let connects = |ip: &str| std::net::TcpStream::connect((ip, port)).is_ok();
    until("the port is open", || connects(node)).await;
    assert!(!connects("127.0.0.1"));
    until("the node says which", || {
        let node = small.get(NODE).unwrap_or_default();
        node["status"]["daemonEndpoints"]["kubeletEndpoint"]["Port"] == port
    })
    .await;
    kubelet.end().await;
}

/// A port that somebody else has is an error, as it is for a given address.
#[tokio::test(flavor = "multi_thread")]
async fn a_port_of_the_node_that_is_taken_ends_the_kubelet() {
    let small = Small::start().await;
    let taken = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let kubelet = Kubelet::start_at(&small, None, "127.0.0.2", |_| Listen::AtNode(port));
    let ended = tokio::time::timeout(Duration::from_secs(10), kubelet.task).await;
    let why = ended.expect("it goes on").unwrap().unwrap_err();
    assert!(why.contains(&format!("127.0.0.2:{port}")), "{why}");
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
    // Those that only counted are among the 25.
    assert_eq!(events().len(), 23);
}

#[tokio::test]
async fn an_event_that_repeats_is_not_written_every_time() {
    let small = Small::start().await;
    let cluster = ApiCluster::new(small.client(), "n1");
    let mut of = pod("n1");
    of["metadata"]["uid"] = json!("u-1");
    let of = serde_json::from_value(of).unwrap();
    for _ in 0..200 {
        cluster.event(&of, true, "BackOff", "it waits").await;
    }
    assert_eq!(small.all(EVENTS).len(), 1);
    assert_eq!(small.calls().len(), 25);
}

const EVENTS: &str = "/api/v1/namespaces/shop/events";

#[tokio::test(flavor = "multi_thread")]
async fn what_the_program_shows_of_its_kubelet_is_what_there_is() {
    use axum::body::Body;
    use tower::ServiceExt;
    let shown = cave_kubelet::new_state();
    let get = |path: &'static str| {
        let app = cave_kubelet::router(shown.clone());
        async move {
            let request = axum::http::Request::get(path).body(Body::empty()).unwrap();
            let answer = app.oneshot(request).await.unwrap();
            let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
            serde_json::from_slice::<Value>(&body.unwrap()).unwrap()
        }
    };
    let small = Small::start().await;
    small.put(POD, pod("n1"));
    let kubelet = Kubelet::start_with(&small, Some(shown.clone()));
    let runs = || small.get(POD).unwrap()["status"]["phase"] == "Running";
    until("the pod runs", runs).await;
    let is_ready = || {
        small
            .get(NODE)
            .is_some_and(|node| !node["status"].is_null())
    };
    until("the node has said something", is_ready).await;
    let pods = get("/api/kubelet/pods").await;
    let [web] = &pods.as_array().unwrap()[..] else {
        panic!("{pods}")
    };
    assert_eq!(
        (&web["name"], &web["namespace"]),
        (&json!("web"), &json!("shop"))
    );
    assert_eq!(
        (&web["status"], &web["node_name"]),
        (&json!("Running"), &json!("n1"))
    );
    assert_eq!(web["uid"], small.get(POD).unwrap()["metadata"]["uid"]);
    let container = &web["containers"][0];
    assert_eq!(
        (&container["name"], &container["ready"]),
        (&json!("a"), &json!(true))
    );
    assert!(container["state"]["Running"]["started_at"].is_string());
    let node = get("/api/kubelet/status").await;
    assert_eq!(
        (&node["ready"], &node["node_name"]),
        (&json!(true), &json!("n1"))
    );
    assert_eq!(
        (&node["pod_count"], &node["pod_capacity"]),
        (&json!(1), &json!(110))
    );
    // Without it there is nothing again.
    kubelet.end().await;
    assert_eq!(get("/api/kubelet/pods").await, json!([]));
    assert_eq!(get("/api/kubelet/status").await["ready"], false);
}

/// A node can begin before it has an address. A certificate without one is not
/// for its later life.
#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_without_an_address_is_not_kept() {
    let small = Small::start().await;
    let kubelet = Kubelet::start(&small);
    let port = kubelet.address;
    until("the port is open", || {
        std::net::TcpStream::connect(port).is_ok()
    })
    .await;
    let dir = kubelet.dir.path().to_path_buf();
    // This one had an address.
    assert!(dir.join("pki/kubelet.crt").exists());
    kubelet.end().await;
    let folder = tempfile::tempdir().unwrap();
    let config = NodeConfig::new("n1", folder.path());
    let make = |ips: &[&str]| {
        let ips = ips.iter().map(|ip| ip.parse().unwrap()).collect();
        cave_kubelet::node::server::own_certificate(&config, ips).unwrap()
    };
    let read = |files: &(std::path::PathBuf, std::path::PathBuf)| std::fs::read(&files.0).unwrap();
    let without = read(&make(&[]));
    let first = read(&make(&["192.0.2.10"]));
    assert_ne!(without, first);
    assert_eq!(read(&make(&["192.0.2.10"])), first);
}
