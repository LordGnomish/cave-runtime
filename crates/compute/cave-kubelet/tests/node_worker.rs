// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The life of a pod with an engine, a cluster and a clock written for the
//! test. Hours pass in no time, and every step can be seen.

#![cfg(target_os = "linux")]

#[path = "common/cluster.rs"]
mod cluster;
#[path = "common/fake.rs"]
mod fake;

use cave_kubelet::node::clock::Clock;
use cave_kubelet::node::config::NodeConfig;
use cave_kubelet::node::pods::{Parts, Pods};
use cluster::TestCluster;
use fake::{Fake, FakeImages, FakeNetwork};
use k8s_openapi::api::core::v1::Pod;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

struct Scene {
    dir: tempfile::TempDir,
    clock: Clock,
    engine: Arc<Fake>,
    images: Arc<FakeImages>,
    network: Arc<FakeNetwork>,
    cluster: Arc<TestCluster>,
    pods: Pods,
}

fn pods(
    dir: &std::path::Path,
    clock: &Clock,
    engine: &Arc<Fake>,
    images: &Arc<FakeImages>,
    network: &Arc<FakeNetwork>,
    cluster: &Arc<TestCluster>,
) -> Pods {
    let mut config = NodeConfig::new("n1", dir);
    config.host_ips = vec!["192.0.2.10".parse().unwrap()];
    config.capacity = [("cpu", 4000), ("memory", 8 << 30), ("pods", 5)]
        .map(|(name, amount)| (name.to_string(), amount))
        .into();
    Pods::new(Parts {
        config: Arc::new(config),
        clock: clock.clone(),
        runtime: engine.clone(),
        images: images.clone(),
        network: network.clone(),
        cluster: cluster.clone(),
    })
}

impl Scene {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Clock::of_tokio();
        let engine = Fake::new(clock.clone());
        let images = Arc::new(FakeImages::default());
        let network = Arc::new(FakeNetwork::default());
        let cluster = Arc::new(TestCluster::default());
        let pods = pods(dir.path(), &clock, &engine, &images, &network, &cluster);
        Self {
            dir,
            clock,
            engine,
            images,
            network,
            cluster,
            pods,
        }
    }

    /// Put a pod into the cluster and give it to the kubelet.
    async fn give(&self, spec: Value) -> Pod {
        let mut spec = spec;
        spec["nodeName"] = json!("n1");
        let pod: Pod = serde_json::from_value(json!({
            "metadata": {
                "name": "web", "namespace": "shop", "uid": "u-1",
                "creationTimestamp": "2023-11-14T22:00:00Z"
            },
            "spec": spec
        }))
        .unwrap();
        self.cluster.put_pod(&pod);
        self.pods.update(pod.clone()).await;
        pod
    }

    /// Somebody deletes the pod.
    async fn delete(&self, pod: &Pod, grace: i64) {
        let mut pod = pod.clone();
        let time = json!("2023-11-14T22:30:00Z");
        pod.metadata.deletion_timestamp = Some(serde_json::from_value(time).unwrap());
        pod.metadata.deletion_grace_period_seconds = Some(grace);
        let status = self.status();
        pod.status = serde_json::from_value(status).ok();
        self.cluster.put_pod(&pod);
        self.pods.update(pod).await;
    }

    fn status(&self) -> Value {
        let pod = self.cluster.pod("web");
        pod.map(|pod| pod["status"].clone()).unwrap_or_default()
    }

    fn container(&self, n: usize) -> Value {
        self.status()["containerStatuses"][n].clone()
    }

    fn waiting(&self) -> Value {
        self.container(0)["state"]["waiting"]["reason"].clone()
    }

    fn condition(&self, kind: &str) -> Value {
        let status = self.status();
        let conditions = status["conditions"].as_array().cloned().unwrap_or_default();
        let found = conditions.into_iter().find(|c| c["type"] == kind);
        found.unwrap_or_default()["status"].clone()
    }

    /// Let time pass until `done`, or fail after a day.
    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..864_000 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "it never came to this: {what}\n{:#}\n{:?}\n{:?}",
            self.status(),
            self.engine.log(),
            self.cluster.events()
        );
    }

    async fn until_running(&self) {
        let running = |s: &Self| s.condition("Ready") == "True";
        self.until("the pod is ready", running).await;
    }

    async fn until_gone(&self) {
        let gone = |s: &Self| s.cluster.pod("web").is_none();
        self.until("the pod is gone", gone).await;
        let gone = |s: &Self| s.engine.there() == (0, 0, 0);
        self.until("nothing is left of it", gone).await;
        assert!(self.network.attached.lock().unwrap().is_empty());
        let folder = self.dir.path().join("pods/u-1");
        self.until("its folder is gone", |_| !folder.exists()).await;
    }

    /// End this kubelet, and start another one in its place.
    async fn restart(&mut self) {
        self.pods.close().await;
        self.pods = pods(
            self.dir.path(),
            &self.clock,
            &self.engine,
            &self.images,
            &self.network,
            &self.cluster,
        );
        self.pods.recover().await.unwrap();
    }

    fn has_event(&self, reason: &str) -> bool {
        self.cluster.events().iter().any(|(r, _)| r == reason)
    }

    fn seconds(&self, begin: chrono::DateTime<chrono::Utc>) -> i64 {
        (self.clock.now() - begin).num_seconds()
    }
}

fn one() -> Value {
    json!({"containers": [{"name": "a", "image": "example.org/app:v1"}]})
}

fn with(mut spec: Value, more: Value) -> Value {
    for (key, value) in more.as_object().unwrap() {
        spec[key] = value.clone();
    }
    spec
}

/// A pod with one container that has `more`.
fn with_container(more: Value) -> Value {
    let mut spec = one();
    spec["containers"][0] = with(spec["containers"][0].clone(), more);
    spec
}

#[tokio::test(start_paused = true)]
async fn a_pod_comes_to_run_and_goes_again() {
    let scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    let status = scene.status();
    assert_eq!(status["phase"], "Running");
    assert_eq!(status["podIP"], "10.42.0.2");
    let there = std::fs::read_to_string(scene.dir.path().join("pods/u-1/etc-hosts"));
    assert!(there.unwrap().contains("10.42.0.2\tweb\n"));
    for reason in ["Pulling", "Pulled", "Created", "Started"] {
        assert!(scene.has_event(reason), "{reason}");
    }
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
    assert_eq!(scene.engine.count("stop a 30"), 1);
    let log = scene.engine.log();
    let order = [
        "sandbox",
        "create a",
        "start a",
        "stop a 30",
        "remove a",
        "remove sandbox",
    ];
    assert_eq!(log, order);
}

#[tokio::test(start_paused = true)]
async fn a_container_that_ends_is_started_again_with_pauses() {
    let scene = Scene::new();
    scene
        .engine
        .lives("a", &[(1, 1), (1, 1), (1, 1), (1, 1), (100_000, 0)]);
    let begin = scene.clock.now();
    let pod = scene.give(one()).await;
    let looping = |s: &Scene| s.waiting() == "CrashLoopBackOff";
    scene.until("the first pause", looping).await;
    assert_eq!(scene.container(0)["restartCount"], 1);
    let last = |s: &Scene| s.container(0)["restartCount"] == 4;
    scene.until("the fourth start", last).await;
    // Four seconds of life, and pauses of 0, 10, 20 and 40 seconds.
    let seconds = scene.seconds(begin);
    assert!((74..76).contains(&seconds), "{seconds}");
    scene.until_running().await;
    assert!(scene.has_event("BackOff"));
    // The one before the last is kept, and no more.
    assert_eq!(scene.engine.there().0, 2);
    let last = &scene.container(0)["lastState"]["terminated"];
    assert_eq!(last["exitCode"], 1);
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_wrong_image_is_tried_again_with_pauses() {
    let scene = Scene::new();
    let name = "example.org/app:v1".to_string();
    scene.images.broken.lock().unwrap().insert(name.clone());
    let pod = scene.give(one()).await;
    let failed = |s: &Scene| s.waiting() == "ErrImagePull";
    scene.until("the first try", failed).await;
    let message = &scene.container(0)["state"]["waiting"]["message"];
    assert!(message.as_str().unwrap().contains("there is no such image"));
    let paused = |s: &Scene| s.waiting() == "ImagePullBackOff";
    scene.until("the pause", paused).await;
    assert_eq!(scene.status()["phase"], "Pending");
    let begin = scene.clock.now();
    tokio::time::sleep(Duration::from_secs(100)).await;
    let tries = |s: &Scene| {
        s.cluster
            .events()
            .iter()
            .filter(|(r, _)| r == "Pulling")
            .count()
    };
    // At 0, 10, 30 and 70 seconds.
    assert_eq!(tries(&scene), 4);
    scene.images.broken.lock().unwrap().clear();
    scene.until_running().await;
    assert!(scene.seconds(begin) < 160);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn an_image_that_may_not_be_pulled_has_to_be_there() {
    let scene = Scene::new();
    let pod = with_container(json!({"imagePullPolicy": "Never"}));
    let pod = scene.give(pod).await;
    let failed = |s: &Scene| s.waiting() == "ErrImageNeverPull";
    scene.until("the reason", failed).await;
    scene
        .images
        .pulled
        .lock()
        .unwrap()
        .push("example.org/app:v1".into());
    scene.until_running().await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn the_password_comes_from_the_pull_secret() {
    let scene = Scene::new();
    let file = json!({"auths": {"example.org": {"username": "anna", "password": "word"}}});
    let kind = "kubernetes.io/dockerconfigjson";
    let file = file.to_string();
    scene
        .cluster
        .secret("pull", kind, &[(".dockerconfigjson", file.as_bytes())]);
    // One that is missing is no reason not to try.
    let secrets = json!({"imagePullSecrets": [{"name": "missing"}, {"name": "pull"}]});
    let pod = scene.give(with(one(), secrets)).await;
    scene.until_running().await;
    assert_eq!(scene.images.credentials.lock().unwrap().len(), 1);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn what_a_container_needs_and_is_not_there_is_waited_for() {
    let scene = Scene::new();
    let from = json!({"envFrom": [{"configMapRef": {"name": "settings"}}]});
    let pod = scene.give(with_container(from)).await;
    let waits = |s: &Scene| s.waiting() == "CreateContainerConfigError";
    scene.until("the reason", waits).await;
    let message = scene.container(0)["state"]["waiting"]["message"].clone();
    assert_eq!(message, "configmap \"settings\" not found");
    scene
        .cluster
        .config_map("settings", json!({"MODE": "fast"}));
    scene.until_running().await;
    let request = scene.engine.requests().pop().unwrap();
    assert_eq!(request.spec.env["MODE"], "fast");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_pod_can_be_deleted_in_the_middle_of_its_start() {
    let scene = Scene::new();
    let name = "example.org/app:v1".to_string();
    scene.images.endless.lock().unwrap().insert(name);
    let pod = scene.give(one()).await;
    let pulls = |s: &Scene| s.has_event("Pulling");
    scene.until("the pull begins", pulls).await;
    let begin = scene.clock.now();
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
    assert!(scene.seconds(begin) < 5);
    assert_eq!(scene.engine.count("create a"), 0);
}

#[tokio::test(start_paused = true)]
async fn the_grace_period_begins_with_the_hook() {
    let scene = Scene::new();
    let hook = json!({"lifecycle": {"preStop": {"exec": {"command": ["say", "goodbye"]}}}});
    let pod = scene.give(with_container(hook)).await;
    scene.until_running().await;
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
    let log = scene.engine.log();
    let at = |line: &str| log.iter().position(|l| l == line).unwrap();
    assert!(at("exec say goodbye") < at("stop a 30"));
}

#[tokio::test(start_paused = true)]
async fn a_long_hook_leaves_little_of_the_grace_period() {
    let scene = Scene::new();
    let hook = json!({"lifecycle": {"preStop": {"sleep": {"seconds": 100}}}});
    let pod = scene.give(with_container(hook)).await;
    scene.until_running().await;
    let begin = scene.clock.now();
    scene.delete(&pod, 10).await;
    scene.until_gone().await;
    // Everybody gets at least two seconds.
    assert_eq!(
        scene.engine.count("stop a 2"),
        1,
        "{:?}",
        scene.engine.log()
    );
    assert!(scene.seconds(begin) <= 13);
}

#[tokio::test(start_paused = true)]
async fn a_second_deletion_can_be_faster() {
    let scene = Scene::new();
    scene.engine.deaf("a");
    let pod = scene.give(one()).await;
    scene.until_running().await;
    let begin = scene.clock.now();
    scene.delete(&pod, 3600).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(scene.engine.running(), ["a"]);
    scene.delete(&pod, 3).await;
    scene.until_gone().await;
    assert!(scene.seconds(begin) < 15);
}

#[tokio::test(start_paused = true)]
async fn a_pod_that_is_gone_from_the_cluster_ends_here_too() {
    let scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    use cave_kubelet::node::cluster::Cluster;
    scene
        .cluster
        .delete_pod("shop", "web", "u-1")
        .await
        .unwrap();
    scene.pods.remove(&pod).await;
    scene.until_gone().await;
}

// ── probes and hooks ────────────────────────────────────────────────────────

fn probe(command: &str) -> Value {
    json!({"exec": {"command": [command]}, "periodSeconds": 5, "failureThreshold": 2})
}

#[tokio::test(start_paused = true)]
async fn a_container_that_is_not_alive_is_started_again() {
    let scene = Scene::new();
    let pod = scene
        .give(with_container(json!({"livenessProbe": probe("alive")})))
        .await;
    scene.until_running().await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(scene.container(0)["restartCount"], 0);
    scene.engine.command("alive", 1);
    let again = |s: &Scene| s.container(0)["restartCount"] == 1;
    scene.until("it is started again", again).await;
    assert_eq!(scene.engine.count("stop a 30"), 1);
    assert!(scene.has_event("Unhealthy") && scene.has_event("Killing"));
    scene.engine.command("alive", 0);
    scene.until_running().await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_container_is_ready_when_it_says_so() {
    let scene = Scene::new();
    scene.engine.command("ready", 1);
    let pod = scene
        .give(with_container(json!({"readinessProbe": probe("ready")})))
        .await;
    let runs = |s: &Scene| s.container(0)["started"] == true;
    scene.until("it runs", runs).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(scene.condition("Ready"), "False");
    assert_eq!(scene.container(0)["restartCount"], 0);
    scene.engine.command("ready", 0);
    scene.until_running().await;
    scene.engine.command("ready", 1);
    let unready = |s: &Scene| s.condition("Ready") == "False";
    scene.until("it is not ready any more", unready).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn the_other_probes_wait_for_the_start() {
    let scene = Scene::new();
    scene.engine.command("started", 1);
    let mut startup = probe("started");
    startup["failureThreshold"] = json!(10);
    let probes = json!({"startupProbe": startup, "livenessProbe": probe("alive")});
    let pod = scene.give(with_container(probes)).await;
    let tried = |s: &Scene| s.engine.count("exec started") == 3;
    scene.until("three tries", tried).await;
    assert_eq!(scene.engine.count("exec alive"), 0);
    let status = scene.container(0);
    assert_eq!(
        (&status["started"], &status["ready"]),
        (&json!(false), &json!(false))
    );
    scene.engine.command("started", 0);
    scene.until_running().await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(scene.engine.count("exec started"), 4);
    assert!(scene.engine.count("exec alive") > 1);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_fails_ends_the_container() {
    let scene = Scene::new();
    scene.engine.command("hello", 1);
    let hook = json!({"lifecycle": {"postStart": {"exec": {"command": ["hello"]}}}});
    let pod = scene.give(with_container(hook)).await;
    let failed = |s: &Scene| s.has_event("FailedPostStartHook");
    scene.until("the hook fails", failed).await;
    let again = |s: &Scene| s.container(0)["restartCount"] == 1;
    scene.until("it is tried again", again).await;
    scene.engine.command("hello", 0);
    scene.until_running().await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

// ── the end of a pod ────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_pod_that_is_done_gives_back_what_it_used() {
    let scene = Scene::new();
    scene.engine.lives("a", &[(3, 0)]);
    let pod = scene
        .give(with(one(), json!({"restartPolicy": "Never"})))
        .await;
    let done = |s: &Scene| s.status()["phase"] == "Succeeded";
    scene.until("it is done", done).await;
    // The container stays for its log and its end.
    let there = |s: &Scene| s.engine.there() == (1, 0, 0);
    scene.until("the rest is gone", there).await;
    tokio::time::sleep(Duration::from_secs(1000)).await;
    let ended = scene.container(0)["state"]["terminated"].clone();
    assert_eq!(
        (&ended["exitCode"], &ended["reason"]),
        (&json!(0), &json!("Completed"))
    );
    assert_eq!(scene.engine.count("start a"), 1);
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_pod_has_its_time_and_no_more() {
    let scene = Scene::new();
    let begin = scene.clock.now();
    let pod = scene
        .give(with(one(), json!({"activeDeadlineSeconds": 30})))
        .await;
    scene.until_running().await;
    let failed = |s: &Scene| s.status()["phase"] == "Failed";
    scene.until("it is ended", failed).await;
    assert!((29..32).contains(&scene.seconds(begin)));
    let status = scene.status();
    assert_eq!(status["reason"], "DeadlineExceeded");
    assert_eq!(scene.engine.running(), Vec::<String>::new());
    let there = |s: &Scene| s.engine.there() == (1, 0, 0);
    scene.until("the rest is gone", there).await;
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn sidecars_end_after_the_others_and_in_the_other_order() {
    let scene = Scene::new();
    let sidecars = json!({"initContainers": [
        {"name": "s1", "image": "example.org/app:v1", "restartPolicy": "Always"},
        {"name": "s2", "image": "example.org/app:v1", "restartPolicy": "Always"}
    ]});
    let pod = scene.give(with(one(), sidecars)).await;
    scene.until_running().await;
    assert_eq!(scene.engine.running(), ["a", "s1", "s2"]);
    scene.delete(&pod, 30).await;
    scene.until_gone().await;
    let log = scene.engine.log();
    let stops: Vec<&str> = log.iter().filter_map(|l| l.strip_prefix("stop ")).collect();
    assert_eq!(stops, ["a 30", "s2 30", "s1 30"]);
}

#[tokio::test(start_paused = true)]
async fn a_program_that_is_not_there_counts_as_an_end() {
    let scene = Scene::new();
    scene.engine.no_program("a");
    let pod = scene
        .give(with(one(), json!({"restartPolicy": "Never"})))
        .await;
    let failed = |s: &Scene| s.status()["phase"] == "Failed";
    scene.until("it failed", failed).await;
    let ended = scene.container(0)["state"]["terminated"].clone();
    assert_eq!(
        (&ended["exitCode"], &ended["reason"]),
        (&json!(128), &json!("StartError"))
    );
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_new_image_takes_the_place_of_the_old_one() {
    let scene = Scene::new();
    let mut pod = scene.give(one()).await;
    scene.until_running().await;
    pod.spec.as_mut().unwrap().containers[0].image = Some("example.org/app:v2".into());
    scene.pods.update(pod.clone()).await;
    let new = |s: &Scene| s.container(0)["image"] == "example.org/app:v2";
    scene.until("the new image runs", new).await;
    scene.until_running().await;
    assert_eq!(scene.engine.running(), ["a"]);
    assert_eq!(scene.container(0)["restartCount"], 1);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

// ── who is let in ───────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_pod_that_does_not_fit_is_refused() {
    for (more, reason) in [
        (json!({"resources": {"requests": {"cpu": "5"}}}), "OutOfcpu"),
        (
            json!({"resources": {"requests": {"memory": "9Gi"}}}),
            "OutOfmemory",
        ),
        (
            json!({"resources": {"limits": {"example.org/gpu": "1"}}}),
            "OutOfexample.org/gpu",
        ),
    ] {
        let scene = Scene::new();
        let pod = scene.give(with_container(more)).await;
        let failed = |s: &Scene| s.status()["phase"] == "Failed";
        scene.until("it is refused", failed).await;
        assert_eq!(scene.status()["reason"], reason);
        assert_eq!(scene.engine.log(), Vec::<String>::new());
        scene.delete(&pod, 1).await;
        scene.until_gone().await;
    }
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_kept_is_refused_and_not_left_out() {
    let sysctl = json!({"securityContext": {"sysctls": [
        {"name": "kernel.msgmax", "value": "65536"}]}});
    let scene = Scene::new();
    let pod = scene.give(with(one(), sysctl)).await;
    let failed = |s: &Scene| s.status()["phase"] == "Failed";
    scene.until("it is refused", failed).await;
    assert_eq!(scene.status()["reason"], "SysctlForbidden");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;

    let scene = Scene::new();
    let pod = scene.give(with(one(), json!({"hostUsers": false}))).await;
    let said = |s: &Scene| s.has_event("FailedCreatePodSandBox");
    scene.until("it says so", said).await;
    assert_eq!(scene.engine.log(), Vec::<String>::new());
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn names_that_would_lead_elsewhere_are_refused() {
    let a = json!({"name": "a", "image": "example.org/app:v1"});
    for spec in [
        json!({"containers": [{"name": "../../x", "image": "example.org/app:v1"}]}),
        json!({"containers": [a], "initContainers": [{"name": "/x", "image": "i"}]}),
        json!({"containers": [a], "volumes": [{"name": "..", "emptyDir": {}}]}),
        json!({"containers": [a, a]}),
        json!({"containers": []}),
    ] {
        let scene = Scene::new();
        let pod = scene.give(spec).await;
        let failed = |s: &Scene| s.status()["phase"] == "Failed";
        scene.until("it is refused", failed).await;
        assert_eq!(scene.status()["reason"], "InvalidPod");
        assert_eq!(scene.engine.log(), Vec::<String>::new());
        scene.delete(&pod, 1).await;
        scene.until_gone().await;
    }
    // The name of the pod itself becomes the name of a folder.
    let scene = Scene::new();
    let mut pod = scene.give(one()).await;
    scene.until_running().await;
    pod.metadata.uid = Some("u-2".into());
    pod.metadata.namespace = Some("../shop".into());
    scene.pods.update(pod).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(scene.engine.running(), ["a"]);
}

#[tokio::test(start_paused = true)]
async fn a_pod_without_an_address_waits_for_one() {
    let scene = Scene::new();
    *scene.network.failures.lock().unwrap() = 3;
    let ports = json!({"ports": [{"containerPort": 80, "hostPort": 8080}]});
    let pod = scene.give(with_container(ports)).await;
    let said = |s: &Scene| s.has_event("FailedCreatePodSandBox");
    scene.until("it says so", said).await;
    scene.until_running().await;
    // Nothing is left of the tries before.
    assert_eq!(scene.engine.there(), (1, 1, 1));
    let attached = scene.network.attached.lock().unwrap().clone();
    assert_eq!(attached.len(), 1);
    assert_eq!(
        (
            attached[0].ports[0].host_port,
            attached[0].ports[0].container_port
        ),
        (8080, 80)
    );
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

// ── another kubelet in the same place ───────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn after_a_restart_nothing_is_started_twice() {
    let mut scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    let before = scene.status();
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    scene.pods.synced(std::slice::from_ref(&pod)).await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(scene.engine.count("start a"), 1);
    assert_eq!(scene.engine.count("sandbox"), 1);
    assert_eq!(
        scene.status()["containerStatuses"],
        before["containerStatuses"]
    );
    assert_eq!(scene.status()["podIP"], "10.42.0.2");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn what_ended_meanwhile_is_handled_as_if_it_was_seen() {
    let mut scene = Scene::new();
    scene.engine.lives("a", &[(1, 1), (1, 1), (1, 1)]);
    let pod = scene.give(one()).await;
    let looping = |s: &Scene| s.container(0)["restartCount"] == 2;
    scene.until("the third start", looping).await;
    scene.pods.close().await;
    scene.engine.end("a", 5);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let begin = scene.clock.now();
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    let paused = |s: &Scene| s.waiting() == "CrashLoopBackOff";
    scene.until("the pause goes on", paused).await;
    assert_eq!(scene.container(0)["lastState"]["terminated"]["exitCode"], 5);
    let again = |s: &Scene| s.container(0)["restartCount"] == 3;
    scene.until("the fourth start", again).await;
    // The pause is the third one, of twenty seconds.
    assert!(
        (18..21).contains(&scene.seconds(begin)),
        "{}",
        scene.seconds(begin)
    );
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_pod_that_was_done_stays_done() {
    let mut scene = Scene::new();
    scene.engine.lives("a", &[(1, 0)]);
    let pod = scene
        .give(with(one(), json!({"restartPolicy": "OnFailure"})))
        .await;
    let done = |s: &Scene| s.status()["phase"] == "Succeeded" && s.engine.there() == (1, 0, 0);
    scene.until("it is done", done).await;
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(scene.engine.count("start a"), 1);
    assert_eq!(scene.status()["phase"], "Succeeded");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn what_belongs_to_no_pod_any_more_is_removed() {
    let mut scene = Scene::new();
    scene.give(one()).await;
    scene.until_running().await;
    scene.pods.close().await;
    use cave_kubelet::node::cluster::Cluster;
    scene
        .cluster
        .delete_pod("shop", "web", "u-1")
        .await
        .unwrap();
    scene.restart().await;
    // As long as nobody knows what there should be, it goes on.
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(scene.engine.running(), ["a"]);
    scene.pods.synced(&[]).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn after_the_computer_was_started_again_the_pod_is_made_again() {
    let mut scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    scene.pods.close().await;
    scene.engine.restart_computer();
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    let again = |s: &Scene| s.container(0)["restartCount"] == 1;
    scene.until("it runs again", again).await;
    scene.until_running().await;
    assert_eq!(scene.engine.count("sandbox"), 2);
    assert_eq!(scene.engine.there().1, 1);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_container_in_a_sandbox_that_is_lost_does_not_run_beside_its_next() {
    let mut scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    scene.pods.close().await;
    scene.engine.lose_sandboxes();
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    let again = |s: &Scene| s.container(0)["restartCount"] == 1;
    scene.until("it runs again", again).await;
    scene.until_running().await;
    assert_eq!(scene.engine.running(), ["a"]);
    assert_eq!(scene.engine.there().1, 1);
    let log = scene.engine.log();
    let at = |line: &str| log.iter().position(|l| l == line).unwrap();
    assert!(at("stop a 2") < at("remove sandbox"), "{log:?}");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn the_pods_go_on_while_the_cluster_is_away() {
    let mut scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    scene.cluster.set_away(true);
    scene.engine.end("a", 1);
    let runs = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("it is started again", runs).await;
    // Also for a kubelet that begins meanwhile.
    scene.restart().await;
    scene.engine.end("a", 1);
    let runs = |s: &Scene| s.engine.count("start a") == 3;
    scene.until("it is started again", runs).await;
    assert_eq!(scene.container(0)["restartCount"], 0);
    scene.cluster.set_away(false);
    let known = |s: &Scene| s.container(0)["restartCount"] == 2;
    scene.until("the cluster hears of it", known).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_disk_that_is_too_full_ends_the_pod() {
    let scene = Scene::new();
    let volume = json!({"volumes": [{"name": "v", "emptyDir": {"sizeLimit": "1Mi"}}]});
    let mount = json!({"volumeMounts": [{"name": "v", "mountPath": "/v"}]});
    let pod = scene.give(with(with_container(mount), volume)).await;
    scene.until_running().await;
    let place = scene.dir.path().join("pods/u-1/volumes/v");
    std::fs::write(place.join("large"), vec![1; 3 << 20]).unwrap();
    let failed = |s: &Scene| s.status()["phase"] == "Failed";
    scene.until("it is ended", failed).await;
    assert_eq!(scene.status()["reason"], "Evicted");
    assert_eq!(scene.condition("DisruptionTarget"), "True");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

// ── what takes long, and what does not answer ───────────────────────────────

#[test]
fn a_deadline_that_passes_during_a_step_is_no_hurry() {
    // Should the worker not wait for anything any more, nothing else runs in
    // its thread, so somebody outside has the watch.
    let (done, seen) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut builder = tokio::runtime::Builder::new_current_thread();
        let runtime = builder.enable_all().start_paused(true).build().unwrap();
        runtime.block_on(async {
            let scene = Scene::new();
            scene.engine.slow(Duration::from_secs(60));
            let pod = with(one(), json!({"activeDeadlineSeconds": 30}));
            let pod = scene.give(pod).await;
            let failed = |s: &Scene| s.status()["phase"] == "Failed";
            scene.until("it is ended", failed).await;
            assert_eq!(scene.status()["reason"], "DeadlineExceeded");
            assert_eq!(scene.engine.count("start a"), 0);
            scene.delete(&pod, 1).await;
            scene.until_gone().await;
        });
        done.send(()).unwrap();
    });
    let long = Duration::from_secs(20);
    seen.recv_timeout(long).expect("the worker does not wait");
}

#[tokio::test(start_paused = true)]
async fn the_hook_before_a_new_start_has_a_limit_too() {
    let scene = Scene::new();
    scene.engine.command("alive", 1);
    let pod = scene
        .give(with(
            with_container(json!({
                "livenessProbe": probe("alive"),
                "lifecycle": {"preStop": {"sleep": {"seconds": 7200}}}
            })),
            json!({"terminationGracePeriodSeconds": 10}),
        ))
        .await;
    let begin = scene.clock.now();
    let again = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("it is started again", again).await;
    // Two probes, five seconds apart, ten for the hook and two for the end.
    assert!(scene.seconds(begin) < 40, "{}", scene.seconds(begin));
    assert!(scene.has_event("FailedPreStopHook"));
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

/// Somebody else writes that the pod has failed.
fn failed(mut pod: Pod) -> Pod {
    let status = json!({"phase": "Failed", "reason": "NodeLost"});
    pod.status = serde_json::from_value(status).unwrap();
    pod
}

#[tokio::test(start_paused = true)]
async fn a_pod_that_others_call_failed_does_not_run_on() {
    // While the kubelet is away, and while it is there.
    for is_away in [true, false] {
        let mut scene = Scene::new();
        let pod = scene.give(one()).await;
        scene.until_running().await;
        let pod = failed(pod);
        if is_away {
            scene.pods.close().await;
            scene.cluster.put_pod(&pod);
            scene.restart().await;
            scene.pods.update(pod.clone()).await;
        } else {
            scene.cluster.put_pod(&pod);
            scene.pods.update(pod.clone()).await;
        }
        let ended = |s: &Scene| s.engine.running().is_empty();
        scene.until("it is stopped", ended).await;
        let there = |s: &Scene| s.engine.there() == (1, 0, 0);
        scene.until("the rest is given back", there).await;
        assert_eq!(scene.engine.count("stop a 30"), 1);
        assert_eq!(scene.engine.count("start a"), 1);
        assert_eq!(scene.status()["phase"], "Failed");
        assert_eq!(scene.status()["reason"], "NodeLost");
        scene.delete(&pod, 1).await;
        scene.until_gone().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_pod_has_not_failed_while_its_container_is_made() {
    let scene = Scene::new();
    scene.engine.slow(Duration::from_secs(60));
    let pod = scene.give(one()).await;
    let made = |s: &Scene| s.engine.count("create a") == 1;
    scene.until("it is being made", made).await;
    scene.delete(&pod, 30).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(scene.status()["phase"], "Pending");
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn the_files_of_a_container_go_with_it() {
    let scene = Scene::new();
    scene.engine.lives("a", &[(1, 1); 20]);
    let pod = scene.give(one()).await;
    let often = |s: &Scene| s.engine.count("start a") == 8;
    scene.until("the eighth start", often).await;
    let two = |s: &Scene| s.engine.attempts("a") == [6, 7];
    scene.until("two are kept", two).await;
    let names = |folder: std::path::PathBuf| {
        let all = std::fs::read_dir(folder).unwrap();
        let mut all: Vec<String> = all
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    };
    let logs = scene.dir.path().join("logs/shop_web_u-1/a");
    assert_eq!(names(logs), ["6.log", "6.log.1", "7.log", "7.log.1"]);
    let messages = scene.dir.path().join("pods/u-1/containers/a");
    assert_eq!(names(messages), ["6.message", "7.message"]);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn the_files_of_one_that_never_ran_can_be_those_of_another() {
    use cave_kubelet::node::runtime::Runtime;
    let mut scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    // One with the same number that could not be removed before.
    let request = scene.engine.requests().pop().unwrap();
    let image = fake::image("example.org/app:v1");
    scene.engine.create(request, &image).await.unwrap();
    assert_eq!(scene.engine.attempts("a"), [0, 0]);
    let log = scene.dir.path().join("logs/shop_web_u-1/a/0.log");
    std::fs::write(&log, "what it said").unwrap();
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    let one = |s: &Scene| s.engine.attempts("a") == [0];
    scene.until("the other is gone", one).await;
    assert_eq!(scene.engine.running(), ["a"]);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "what it said");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn an_end_is_heard_though_the_engine_was_silent() {
    let scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    scene.engine.mute(true);
    scene.engine.end("a", 7);
    tokio::time::sleep(Duration::from_secs(5)).await;
    scene.engine.mute(false);
    let again = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("it is started again", again).await;
    scene.until_running().await;
    let last = &scene.container(0)["lastState"]["terminated"];
    assert_eq!(last["exitCode"], 7);
    // It is stopped also if the engine is silent just then.
    scene.engine.mute(true);
    scene.delete(&pod, 1).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    scene.engine.mute(false);
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_container_that_somebody_took_away_has_ended() {
    let scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    scene.engine.take("a");
    let again = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("it is started again", again).await;
    scene.engine.take("a");
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_probe_that_could_not_ask_says_nothing_about_the_container() {
    let scene = Scene::new();
    let probes = json!({"livenessProbe": probe("alive"), "readinessProbe": probe("ready")});
    let pod = scene.give(with_container(probes)).await;
    scene.until_running().await;
    scene.engine.no_commands(true);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(scene.container(0)["restartCount"], 0);
    assert_eq!(scene.condition("Ready"), "True");
    assert!(scene.has_event("Unhealthy"));
    scene.engine.no_commands(false);
    scene.engine.command("alive", 1);
    let again = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("it is started again", again).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn containers_before_a_missing_program_are_removed() {
    let scene = Scene::new();
    scene.engine.lives("a", &[(1, 1), (1, 1)]);
    let pod = scene.give(one()).await;
    let twice = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("the second start", twice).await;
    scene.engine.no_program("a");
    let missing = |s: &Scene| s.engine.count("create a") == 5;
    scene.until("three starts without a program", missing).await;
    let none = |s: &Scene| s.engine.attempts("a").is_empty();
    scene.until("the others are gone", none).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_clock_that_is_put_right_makes_no_pause_longer() {
    let hours = chrono::Duration::hours(-3);
    // After an end, after a pull that failed and with something missing.
    for what in ["end", "image", "settings", "network"] {
        let scene = Scene::new();
        let mut spec = one();
        let broken = "example.org/app:v1".to_string();
        match what {
            "end" => scene.engine.lives("a", &[(1, 1), (1, 1)]),
            "image" => {
                scene.images.broken.lock().unwrap().insert(broken);
            }
            "settings" => {
                spec = with_container(json!({"envFrom": [{"configMapRef": {"name": "s"}}]}));
            }
            _ => *scene.network.failures.lock().unwrap() = 1,
        }
        let pod = scene.give(spec).await;
        let waits = move |s: &Scene| match what {
            "end" => s.waiting() == "CrashLoopBackOff",
            "image" => s.waiting() == "ErrImagePull",
            "settings" => s.waiting() == "CreateContainerConfigError",
            _ => s.has_event("FailedCreatePodSandBox"),
        };
        scene.until("it waits", waits).await;
        scene.clock.put(hours);
        scene.images.broken.lock().unwrap().clear();
        scene.cluster.config_map("s", json!({}));
        let begin = tokio::time::Instant::now();
        scene.until_running().await;
        let time = begin.elapsed().as_secs();
        assert!(time <= 25, "{what}: {time} s");
        scene.delete(&pod, 1).await;
        scene.until_gone().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_kubelet_that_begins_with_another_clock_waits_no_longer() {
    let mut scene = Scene::new();
    scene.engine.lives("a", &[(1, 1), (1, 1)]);
    let pod = scene
        .give(with_container(json!({"livenessProbe": probe("alive")})))
        .await;
    let waits = |s: &Scene| s.waiting() == "CrashLoopBackOff";
    scene.until("it waits", waits).await;
    scene.pods.close().await;
    scene.clock.put(chrono::Duration::hours(-3));
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    let begin = tokio::time::Instant::now();
    scene.until_running().await;
    assert!(begin.elapsed().as_secs() <= 12, "{:?}", begin.elapsed());
    // One that ran before is asked how it is all the same.
    scene.pods.close().await;
    scene.clock.put(chrono::Duration::hours(-3));
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    scene.engine.command("alive", 1);
    let begin = tokio::time::Instant::now();
    let stopped = |s: &Scene| s.engine.count("stop a 30") == 1;
    scene.until("it is stopped", stopped).await;
    assert!(begin.elapsed().as_secs() <= 60, "{:?}", begin.elapsed());
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_long_hook_does_not_keep_the_images() {
    let scene = Scene::new();
    scene.engine.endless("hello");
    let hook = json!({"lifecycle": {"postStart": {"exec": {"command": ["hello"]}}}});
    let pod = scene.give(with_container(hook)).await;
    let runs = |s: &Scene| s.engine.count("exec hello") == 1;
    scene.until("the hook runs", runs).await;
    scene.pods.collect_images(95, 100).await.unwrap();
    assert_eq!(*scene.images.cleaned.lock().unwrap(), 1);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_sandbox_that_could_not_be_given_back_is_tried_again() {
    let scene = Scene::new();
    *scene.network.failures.lock().unwrap() = 1;
    *scene.network.stuck.lock().unwrap() = 3;
    let pod = scene.give(one()).await;
    scene.until_running().await;
    let one = |s: &Scene| s.engine.there() == (1, 1, 1);
    scene.until("the first sandbox is gone", one).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;

    // The pod does not end before all of its sandboxes are gone.
    let scene = Scene::new();
    *scene.network.failures.lock().unwrap() = 1;
    *scene.network.stuck.lock().unwrap() = 12;
    let pod = scene.give(self::one()).await;
    scene.until_running().await;
    scene.delete(&pod, 1).await;
    let gone = |s: &Scene| s.cluster.pod("web").is_none();
    scene.until("the pod is gone", gone).await;
    assert_eq!(scene.engine.there().1, 0);
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn an_update_is_looked_at_like_a_new_pod() {
    let scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    let mut changed = pod.clone();
    let containers = &mut changed.spec.as_mut().unwrap().containers;
    containers.push(serde_json::from_value(json!({"name": "../../../b", "image": "i"})).unwrap());
    scene.pods.update(changed.clone()).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    // The pod stays as it was.
    assert_eq!(scene.engine.running(), ["a"]);
    assert_eq!(scene.engine.count("start a"), 1);
    let last = scene.status()["containerStatuses"].clone();
    assert_eq!(last.as_array().unwrap().len(), 1);
    // That it is to go is heard all the same.
    scene.delete(&changed, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_pod_of_which_containers_were_found_is_looked_at_too() {
    let mut scene = Scene::new();
    let pod = scene.give(one()).await;
    scene.until_running().await;
    scene.pods.close().await;
    std::fs::remove_file(scene.dir.path().join("pods/u-1/pod.json")).unwrap();
    scene.restart().await;
    let mut changed = pod.clone();
    changed.spec.as_mut().unwrap().containers[0].name = "../../../b".into();
    scene.pods.update(changed.clone()).await;
    let failed = |s: &Scene| s.status()["phase"] == "Failed";
    scene.until("it is refused", failed).await;
    assert_eq!(scene.status()["reason"], "InvalidPod");
    assert_eq!(scene.engine.running(), Vec::<String>::new());
    scene.delete(&changed, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn a_container_that_is_made_when_the_end_begins_goes_too() {
    let scene = Scene::new();
    scene.engine.slow(Duration::from_secs(6));
    let pod = scene
        .give(with(one(), json!({"activeDeadlineSeconds": 3})))
        .await;
    let failed = |s: &Scene| s.status()["phase"] == "Failed";
    scene.until("it is ended", failed).await;
    let nothing = |s: &Scene| s.engine.there() == (0, 0, 0);
    scene.until("nothing of it is left", nothing).await;
    assert_eq!(scene.engine.count("start a"), 0);
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn the_grace_period_does_not_go_by_the_clock() {
    // While one container is stopped, and at the end of the pod.
    let hours = chrono::Duration::hours(-3);
    let hook = json!({"preStop": {"sleep": {"seconds": 4}}});
    let grace = json!({"terminationGracePeriodSeconds": 10});
    let scene = Scene::new();
    let more = json!({"livenessProbe": probe("alive"), "lifecycle": hook});
    let pod = scene.give(with(with_container(more), grace.clone())).await;
    scene.until_running().await;
    scene.engine.command("alive", 1);
    let killing = |s: &Scene| s.has_event("Killing");
    scene.until("the hook runs", killing).await;
    scene.clock.put(hours);
    let begin = tokio::time::Instant::now();
    let again = |s: &Scene| s.engine.count("start a") == 2;
    scene.until("it is started again", again).await;
    assert_eq!(
        scene.engine.count("stop a 6"),
        1,
        "{:?}",
        scene.engine.log()
    );
    assert!(begin.elapsed().as_secs() < 30, "{:?}", begin.elapsed());
    scene.delete(&pod, 1).await;
    scene.until_gone().await;

    let scene = Scene::new();
    let sidecar = json!({"initContainers": [
        {"name": "s", "image": "example.org/app:v1", "restartPolicy": "Always"}
    ]});
    let pod = with(with_container(json!({"lifecycle": hook})), sidecar);
    let pod = scene.give(with(pod, grace)).await;
    scene.until_running().await;
    scene.delete(&pod, 10).await;
    scene.until("the hook runs", killing).await;
    scene.clock.put(hours);
    scene.until_gone().await;
    assert_eq!(
        scene.engine.count("stop s 6"),
        1,
        "{:?}",
        scene.engine.log()
    );
}

#[tokio::test(start_paused = true)]
async fn sandboxes_do_not_pile_up_while_the_network_is_away() {
    let scene = Scene::new();
    *scene.network.failures.lock().unwrap() = u32::MAX;
    *scene.network.stuck.lock().unwrap() = u32::MAX;
    let pod = scene.give(one()).await;
    tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    assert_eq!(scene.engine.there().1, 3);
    // It is tried again as soon as there is room.
    *scene.network.failures.lock().unwrap() = 0;
    *scene.network.stuck.lock().unwrap() = 0;
    scene.until_running().await;
    let one = |s: &Scene| s.engine.there().1 == 1;
    scene.until("only its own is left", one).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn every_sandbox_of_a_pod_that_is_over_is_given_back() {
    use cave_kubelet::node::runtime::Runtime;
    let mut scene = Scene::new();
    scene.engine.lives("a", &[(1, 0)]);
    let pod = scene
        .give(with(one(), json!({"restartPolicy": "Never"})))
        .await;
    let done = |s: &Scene| s.status()["phase"] == "Succeeded" && s.engine.there() == (1, 0, 0);
    scene.until("it is done", done).await;
    // Two that an earlier kubelet could not give back.
    for _ in 0..2 {
        let labels = [("io.kubernetes.pod.uid".to_string(), "u-1".to_string())];
        let request = cave_cri::pod_sandbox::SandboxRequest {
            labels: labels.into(),
            ..Default::default()
        };
        scene.engine.create_sandbox(request).await.unwrap();
    }
    scene.restart().await;
    scene.pods.update(pod.clone()).await;
    let gone = |s: &Scene| s.engine.there().1 == 0;
    scene.until("both are given back", gone).await;
    scene.delete(&pod, 1).await;
    scene.until_gone().await;
}

#[tokio::test(start_paused = true)]
async fn of_two_pods_with_one_name_the_newer_one_is_shown() {
    let scene = Scene::new();
    scene.engine.deaf("a");
    let old = scene.give(one()).await;
    scene.until_running().await;
    assert!(scene.pods.view("shop", "other").is_none());
    assert!(scene.pods.view("other", "web").is_none());
    let grace = 100;
    scene.delete(&old, grace).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut new = old.clone();
    new.metadata.uid = Some("u-2".into());
    scene.pods.update(new).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(scene.pods.views().len(), 2);
    let shown = scene.pods.view("shop", "web").unwrap();
    assert_eq!(shown.pod.metadata.uid.as_deref(), Some("u-2"));
}
