// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Pods that really run: a kube-apiserver, the kubelet as a program of its
//! own, an OCI runtime and a registry of the test.
//!
//! These tests need root, an OCI runtime and the programs that
//! `common/apiserver.rs` names. Without them each says in one line that it
//! is left out. Every test has a node with folders and a cgroup of its own,
//! and checks at its end that no process, mount, cgroup or folder of a pod is
//! left.

#![cfg(target_os = "linux")]

#[path = "common/apiserver.rs"]
mod apiserver;
#[path = "common/image.rs"]
mod image;
#[path = "../../cave-cri/tests/common/layer.rs"]
#[allow(dead_code)]
mod layer;
#[path = "common/needs.rs"]
mod needs;
#[path = "../../cave-cri/tests/common/registry.rs"]
#[allow(dead_code)]
mod registry;

use apiserver::ApiServer;
use k8s_openapi::api::core::v1::{ConfigMap, Event, Namespace, Node, Pod, Secret, ServiceAccount};
use kube::api::{Api, DeleteParams, DynamicObject, ListParams, LogParams, Patch, PatchParams};
use kube::api::{ApiResource, PostParams};
use registry::TestRegistry;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(60);

fn is_ready(pod: &Value) -> bool {
    condition(pod, "Ready")["status"] == "True"
}

struct World {
    server: Arc<ApiServer>,
    registry: TestRegistry,
    image: String,
    client: kube::Client,
    /// Also the name of the node and the namespace of its pods.
    name: String,
    dir: tempfile::TempDir,
    kubelet: Option<Child>,
    port: u16,
    env: Vec<(String, String)>,
}

impl World {
    async fn new(test: &str) -> Option<Self> {
        if !needs::root(test) {
            return None;
        }
        let server = ApiServer::shared(test).await?;
        Self::with(test, server).await
    }

    async fn with(test: &str, server: Arc<ApiServer>) -> Option<Self> {
        if let Err(why) = cave_cri::oci_runtime::find() {
            needs::left_out(test, &why.to_string());
            return None;
        }
        let registry = TestRegistry::start().await;
        let image = image::serve(&registry, "shell");
        let client = server.client("admin").await;
        let name = format!("n-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let namespaces: Api<Namespace> = Api::all(client.clone());
        let namespace = json!({"metadata": {"name": name}});
        let namespace = serde_json::from_value(namespace).unwrap();
        let params = PostParams::default();
        namespaces.create(&params, &namespace).await.unwrap();
        // No controller runs here that would make these.
        let accounts: Api<ServiceAccount> = Api::namespaced(client.clone(), &name);
        let account = json!({"metadata": {"name": "default"}});
        let account = serde_json::from_value(account).unwrap();
        accounts.create(&params, &account).await.unwrap();
        let maps: Api<ConfigMap> = Api::namespaced(client.clone(), &name);
        let ca = std::fs::read_to_string(server.file("ca.crt")).unwrap();
        let map = json!({"metadata": {"name": "kube-root-ca.crt"}, "data": {"ca.crt": ca}});
        let map = serde_json::from_value(map).unwrap();
        maps.create(&params, &map).await.unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut world = Self {
            port: listener.local_addr().unwrap().port(),
            server,
            registry,
            image,
            client,
            name,
            dir: tempfile::tempdir().unwrap(),
            kubelet: None,
            env: vec![],
        };
        drop(listener);
        world.start();
        world.until_ready().await;
        Some(world)
    }

    fn start(&mut self) {
        let mut log = std::fs::File::options();
        let log = log.create(true).append(true);
        let log = log.open(self.dir.path().join("kubelet.log")).unwrap();
        let kubelet = Command::new(env!("CARGO_BIN_EXE_cave-kubelet"))
            .arg("--kubeconfig")
            .arg(self.server.node(&self.name))
            .args(["--name", &self.name, "--root"])
            .arg(self.dir.path().join("k"))
            .args(["--cgroup-root", &self.cgroup(), "--node-ip", "127.0.0.1"])
            .args(["--listen", &format!("127.0.0.1:{}", self.port)])
            .arg("--client-ca")
            .arg(self.server.file("ca.crt"))
            .args(["--sync-seconds", "1"])
            .envs(self.env.iter().cloned())
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.kubelet = Some(kubelet);
    }

    /// `kill -9`
    fn kill(&mut self) {
        let mut kubelet = self.kubelet.take().unwrap();
        kubelet.kill().unwrap();
        kubelet.wait().unwrap();
    }

    fn cgroup(&self) -> String {
        format!("/cave-kubelet-test/{}", self.name)
    }

    fn pods(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.name)
    }

    fn raw_pods(&self) -> Api<DynamicObject> {
        let pod = ApiResource::erase::<Pod>(&());
        Api::namespaced_with(self.client.clone(), &self.name, &pod)
    }

    async fn node(&self) -> Value {
        let nodes: Api<Node> = Api::all(self.client.clone());
        let node = nodes.get_opt(&self.name).await.unwrap();
        serde_json::to_value(node).unwrap()
    }

    async fn until_ready(&self) {
        let begin = Instant::now();
        loop {
            let node = self.node().await;
            if condition(&node, "Ready")["status"] == "True" {
                return;
            }
            assert!(begin.elapsed() < LONG, "{node:#}\n{}", self.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("kubelet.log")).unwrap_or_default()
    }

    /// Create a pod for this node. `$IMAGE` stands for the image.
    async fn create(&self, name: &str, spec: Value) {
        let mut spec = spec;
        spec["nodeName"] = json!(self.name);
        // Tests do not wait for half a minute.
        if spec.get("terminationGracePeriodSeconds").is_none() {
            spec["terminationGracePeriodSeconds"] = json!(1);
        }
        let text = spec.to_string().replace("$IMAGE", &self.image);
        let spec: Value = serde_json::from_str(&text).unwrap();
        let pod = json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "labels": {"app": name}}, "spec": spec
        });
        let pod = serde_json::from_value(pod).unwrap();
        let params = PostParams::default();
        self.raw_pods().create(&params, &pod).await.unwrap();
    }

    async fn get(&self, name: &str) -> Value {
        let pod = self.raw_pods().get_opt(name).await.unwrap();
        serde_json::to_value(pod).unwrap()
    }

    async fn until(&self, name: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        self.until_end(name, what, Instant::now() + LONG, done)
            .await
    }

    async fn until_end(
        &self,
        name: &str,
        what: &str,
        end: Instant,
        done: impl Fn(&Value) -> bool,
    ) -> Value {
        loop {
            let pod = self.get(name).await;
            if done(&pod) {
                return pod;
            }
            if Instant::now() > end {
                let events: Api<Event> = Api::namespaced(self.client.clone(), &self.name);
                let events = events.list(&ListParams::default()).await.unwrap();
                let events = events.items.into_iter().map(|e| (e.reason, e.message));
                let events: Vec<_> = events.collect();
                let status = &pod["status"];
                panic!(
                    "{name}: never {what}: {status:#}\n{events:#?}\n{}",
                    self.log()
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn until_running(&self, name: &str) -> Value {
        self.until(name, "ready", is_ready).await
    }

    async fn until_phase(&self, name: &str, phase: &str) -> Value {
        self.until(name, phase, |pod| pod["status"]["phase"] == phase)
            .await
    }

    async fn delete(&self, name: &str) {
        self.pods()
            .delete(name, &DeleteParams::default())
            .await
            .unwrap();
        self.until(name, "gone", Value::is_null).await;
    }

    /// The log as the apiserver gets it from the kubelet.
    async fn logs(&self, name: &str, params: LogParams) -> Result<String, kube::Error> {
        self.pods().logs(name, &params).await
    }

    async fn output(&self, name: &str, container: &str) -> String {
        let params = LogParams {
            container: Some(container.into()),
            ..Default::default()
        };
        self.logs(name, params).await.unwrap()
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("k")
    }

    /// What is left on this computer.
    fn left(&self) -> Vec<String> {
        let dir = self.dir.path().to_str().unwrap();
        let mut left = Vec::new();
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let mounts = mounts.lines().filter(|line| line.contains(dir));
        left.extend(mounts.map(|mount| format!("mount {mount}")));
        let own = self
            .kubelet
            .as_ref()
            .map(|kubelet| kubelet.id().to_string());
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let line = String::from_utf8_lossy(&line).replace('\0', " ");
            if line.contains(dir) && entry.file_name().to_str() != own.as_deref() {
                left.push(format!("process {line}"));
            }
        }
        for tree in cgroup_trees() {
            let root = tree.join(self.cgroup().trim_start_matches('/'));
            for class in ["", "burstable", "besteffort"] {
                for entry in std::fs::read_dir(root.join(class))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let name = entry.file_name().into_string().unwrap();
                    if name.starts_with("pod") {
                        left.push(format!("cgroup {}", entry.path().display()));
                    }
                }
            }
        }
        for folder in ["pods", "logs", "containers/containers", "run/sandboxes"] {
            let entries = std::fs::read_dir(self.state().join(folder));
            let entries = entries.into_iter().flatten().flatten();
            left.extend(entries.map(|entry| format!("folder {}", entry.path().display())));
        }
        left
    }

    /// Delete all pods and see that nothing of them is left.
    async fn end(mut self) {
        let params = (DeleteParams::default(), ListParams::default());
        self.pods()
            .delete_collection(&params.0, &params.1)
            .await
            .unwrap();
        let begin = Instant::now();
        loop {
            let pods = self.pods().list(&ListParams::default()).await.unwrap();
            let left = self.left();
            if pods.items.is_empty() && left.is_empty() {
                break;
            }
            let names: Vec<_> = pods.items.iter().map(|pod| &pod.metadata.name).collect();
            let log = || self.log();
            assert!(begin.elapsed() < LONG, "{names:?} {left:#?}\n{}", log());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.kill();
        for tree in cgroup_trees() {
            let root = tree.join(self.cgroup().trim_start_matches('/'));
            for folder in [root.join("burstable"), root.join("besteffort"), root] {
                std::fs::remove_dir(folder).ok();
            }
            std::fs::remove_dir(tree.join("cave-kubelet-test")).ok();
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // After a test that failed: end what runs, as far as it goes.
        let Some(mut kubelet) = self.kubelet.take() else {
            return;
        };
        kubelet.kill().ok();
        kubelet.wait().ok();
        let dir = self.dir.path().to_str().unwrap().to_string();
        Command::new("pkill").args(["-9", "-f", &dir]).status().ok();
        for tree in cgroup_trees() {
            let root = tree.join(self.cgroup().trim_start_matches('/'));
            let found = Command::new("find")
                .arg(root)
                .args(["-name", "cgroup.procs"])
                .output();
            let found = String::from_utf8(found.unwrap().stdout).unwrap();
            for file in found.lines() {
                for pid in std::fs::read_to_string(file).unwrap_or_default().lines() {
                    Command::new("kill").args(["-9", pid]).status().ok();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
        cave_kubelet::node::mounts::unmount_all(self.dir.path()).ok();
    }
}

fn cgroup_trees() -> Vec<PathBuf> {
    let root = Path::new("/sys/fs/cgroup");
    if root.join("cgroup.procs").exists() {
        return vec![root.into()];
    }
    let trees = std::fs::read_dir(root).unwrap().flatten();
    trees.map(|tree| tree.path()).collect()
}

fn condition(object: &Value, kind: &str) -> Value {
    let conditions = object["status"]["conditions"].as_array();
    let found = conditions.into_iter().flatten().find(|c| c["type"] == kind);
    found.cloned().unwrap_or_default()
}

fn container(pod: &Value, n: usize) -> &Value {
    &pod["status"]["containerStatuses"][n]
}

fn script(name: &str, script: &str) -> Value {
    json!({"name": name, "image": "$IMAGE", "args": [script]})
}

fn one(text: &str) -> Value {
    json!({"containers": [script("a", text)]})
}

fn with(mut spec: Value, more: Value) -> Value {
    for (key, value) in more.as_object().unwrap() {
        spec[key] = value.clone();
    }
    spec
}

// ── a whole pod ─────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_pod_with_everything_runs_and_goes() {
    let Some(world) = World::new("a_pod_with_everything").await else {
        return;
    };
    let params = PostParams::default();
    let maps: Api<ConfigMap> = Api::namespaced(world.client.clone(), &world.name);
    let map = json!({"metadata": {"name": "settings"}, "data": {"mode": "fast", "other": "x"}});
    let map = serde_json::from_value(map).unwrap();
    maps.create(&params, &map).await.unwrap();
    let secrets: Api<Secret> = Api::namespaced(world.client.clone(), &world.name);
    let secret = json!({"metadata": {"name": "login"}, "stringData": {"user": "anna"}});
    let secret = serde_json::from_value(secret).unwrap();
    secrets.create(&params, &secret).await.unwrap();
    // The apiserver makes a volume for the token itself.
    let mounts = json!([
        {"name": "work", "mountPath": "/work"},
        {"name": "settings", "mountPath": "/settings"},
        {"name": "settings", "mountPath": "/one", "subPath": "mode"},
        {"name": "login", "mountPath": "/login"}
    ]);
    let text = "cat /work/first; cat /settings/mode; echo; cat /one; echo; cat /login/user; echo; \
                echo $MODE $NAME; echo $(id -u):$(id -g):$(id -G); uname -n; ls /var/run/secrets/kubernetes.io/serviceaccount; \
                touch /settings/x 2>/dev/null || echo readonly; sleep 100000";
    let mut a = with(
        script("a", text),
        json!({
            "volumeMounts": mounts,
            "env": [
                {"name": "MODE", "valueFrom": {"configMapKeyRef": {"name": "settings", "key": "mode"}}},
                {"name": "NAME", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}}
            ],
            "resources": {"requests": {"cpu": "10m", "memory": "32Mi"},
                          "limits": {"cpu": "500m", "memory": "64Mi"}},
            "lifecycle": {
                "postStart": {"exec": {"command": ["sh", "-c", "echo hook > /work/hook"]}},
                "preStop": {"exec": {"command": ["sh", "-c", "echo bye > /work/bye"]}}
            },
            "readinessProbe": {"exec": {"command": ["cat", "/work/hook"]}, "periodSeconds": 1}
        }),
    );
    a["command"] = json!(["/bin/sh", "-c"]);
    let b = with(script("b", "sleep 100000"), json!({"volumeMounts": mounts}));
    world
        .create("web", json!({
            "hostname": "db",
            "subdomain": "data",
            "securityContext": {"runAsUser": 1234, "fsGroup": 4321},
            "initContainers": [
                with(script("first", "echo first > /work/first"), json!({"volumeMounts": mounts})),
                with(script("side", "echo side; sleep 100000"), json!({"restartPolicy": "Always"}))
            ],
            "containers": [a, b],
            "volumes": [
                {"name": "work", "emptyDir": {}},
                {"name": "settings", "configMap": {"name": "settings"}},
                {"name": "login", "secret": {"secretName": "login"}}
            ]
        }))
        .await;
    let pod = world.until_running("web").await;
    let status = &pod["status"];
    assert_eq!(status["phase"], "Running");
    assert_eq!(status["qosClass"], "Burstable");
    assert_eq!(status["hostIP"], "127.0.0.1");
    let first = &status["initContainerStatuses"][0]["state"]["terminated"];
    assert_eq!(first["reason"], "Completed");
    let id = container(&pod, 0)["imageID"].as_str().unwrap().to_string();
    assert!(id.contains("/library/shell@sha256:"), "{id}");

    let output = world.output("web", "a").await;
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines[..4], ["first", "fast", "fast", "anna"]);
    assert_eq!(lines[4], "fast web");
    assert_eq!(lines[5], "1234:0:0 4321");
    assert_eq!(lines[6..10], ["db", "ca.crt", "namespace", "token"]);
    assert!(output.contains("readonly"), "{output}");
    assert_eq!(world.output("web", "side").await, "side\n");

    // The limits are there in the cgroup of the pod's class.
    let uid = pod["metadata"]["uid"].as_str().unwrap();
    let cgroup = format!("{}/burstable/pod{uid}", world.cgroup());
    let there = cgroup_trees()
        .iter()
        .any(|tree| tree.join(cgroup.trim_start_matches('/')).exists());
    assert!(there, "{cgroup}");

    // A change of the config map gets there without a restart.
    let patch = json!({"data": {"mode": "slow"}});
    let params = PatchParams::default();
    maps.patch("settings", &params, &Patch::Merge(&patch))
        .await
        .unwrap();
    let place = world
        .state()
        .join("pods")
        .join(uid)
        .join("volumes/settings/mode");
    let begin = Instant::now();
    while std::fs::read_to_string(&place).unwrap() != "slow" {
        assert!(begin.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    world.delete("web").await;
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_containers_of_a_pod_share() {
    let Some(world) = World::new("what_the_containers_of_a_pod_share").await else {
        return;
    };
    let text = "readlink /proc/self/ns/net /proc/self/ns/ipc /proc/self/ns/uts; cat /etc/hosts; \
                sleep 100000";
    let pod = json!({"containers": [script("a", text), script("b", text)]});
    let more = json!({
        "shareProcessNamespace": true,
        "hostAliases": [{"ip": "192.0.2.7", "hostnames": ["one.example"]}],
        "securityContext": {"sysctls": [{"name": "net.ipv4.ip_unprivileged_port_start",
                                          "value": "0"}]}
    });
    world.create("shares", with(pod, more)).await;
    world
        .create("host", with(one(text), json!({"hostNetwork": true})))
        .await;
    world.until_running("shares").await;
    let pod = world.until_running("host").await;
    assert_eq!(pod["status"]["podIP"], "127.0.0.1");
    let (a, b) = (
        world.output("shares", "a").await,
        world.output("shares", "b").await,
    );
    assert_eq!(a, b);
    assert!(a.contains("192.0.2.7\tone.example"), "{a}");
    let host = world.output("host", "a").await;
    let here = std::fs::read_link("/proc/self/ns/net").unwrap();
    assert_eq!(host.lines().next().unwrap(), here.to_str().unwrap());
    assert_ne!(a.lines().next(), host.lines().next());
    world.end().await;
}

// ── what goes wrong ─────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn what_goes_wrong_is_said_with_its_reason() {
    let Some(world) = World::new("what_goes_wrong_is_said").await else {
        return;
    };
    let never = json!({"restartPolicy": "Never"});
    let missing = format!("{}/library/missing:v1", world.registry.address);
    let wrong = json!({"containers": [{"name": "a", "image": missing}]});
    world.create("wrong-image", wrong).await;
    world.create("crashes", one("echo no; exit 3")).await;
    // The shell keeps what it reads; not every `tail` does.
    let text = "x=$(head -c 200000000 /dev/zero | tr '\\0' x); sleep 100000";
    let limit = json!({"resources": {"limits": {"memory": "24Mi"}}});
    let memory = with(script("a", text), limit);
    let memory = json!({"containers": [memory]});
    world.create("memory", with(memory, never.clone())).await;
    let program = json!({"containers": [
        {"name": "a", "image": "$IMAGE", "command": ["/no/such/program"]}]});
    world.create("program", with(program, never.clone())).await;
    let config = with(
        script("a", "true"),
        json!({"envFrom": [{"secretRef": {"name": "no"}}]}),
    );
    world
        .create("config", json!({"containers": [config]}))
        .await;
    let root = with(
        one("true"),
        json!({"securityContext": {"runAsNonRoot": true}}),
    );
    world.create("root", root).await;
    let words = with(
        script("a", "echo the end; exit 1"),
        json!({
        "terminationMessagePolicy": "FallbackToLogsOnError"}),
    );
    world
        .create("words", with(json!({"containers": [words]}), never.clone()))
        .await;
    let file = one("echo written > /dev/termination-log; echo log");
    world.create("file", with(file, never)).await;

    let waits = |reason: &'static str| {
        move |pod: &Value| container(pod, 0)["state"]["waiting"]["reason"] == reason
    };
    world
        .until("wrong-image", "ImagePullBackOff", waits("ImagePullBackOff"))
        .await;
    let pod = world
        .until("crashes", "CrashLoopBackOff", waits("CrashLoopBackOff"))
        .await;
    assert_eq!(container(&pod, 0)["lastState"]["terminated"]["exitCode"], 3);
    let previous = LogParams {
        previous: true,
        ..Default::default()
    };
    assert_eq!(
        world.logs("crashes", previous.clone()).await.unwrap(),
        "no\n"
    );
    let pod = world.until_phase("memory", "Failed").await;
    let ended = &container(&pod, 0)["state"]["terminated"];
    assert_eq!(
        (&ended["reason"], &ended["exitCode"]),
        (&json!("OOMKilled"), &json!(137))
    );
    let pod = world.until_phase("program", "Failed").await;
    let ended = &container(&pod, 0)["state"]["terminated"];
    assert_eq!(
        (&ended["reason"], &ended["exitCode"]),
        (&json!("StartError"), &json!(128))
    );
    let config = waits("CreateContainerConfigError");
    world
        .until("config", "CreateContainerConfigError", config)
        .await;
    world
        .until("root", "CreateContainerConfigError", config)
        .await;
    let pod = world.until_phase("words", "Failed").await;
    assert_eq!(
        container(&pod, 0)["state"]["terminated"]["message"],
        "the end\n"
    );
    let pod = world.until_phase("file", "Succeeded").await;
    assert_eq!(
        container(&pod, 0)["state"]["terminated"]["message"],
        "written\n"
    );
    let why = world.logs("file", previous).await.unwrap_err().to_string();
    assert!(why.contains("previous terminated container"), "{why}");
    let events: Api<Event> = Api::namespaced(world.client.clone(), &world.name);
    // An event is written after the state it speaks of.
    let begin = Instant::now();
    loop {
        let events = events.list(&ListParams::default()).await.unwrap().items;
        let reasons: Vec<String> = events.into_iter().filter_map(|e| e.reason).collect();
        let is_there = |reason: &&str| reasons.iter().any(|r| r == reason);
        if ["Pulled", "Started", "Failed", "BackOff"]
            .iter()
            .all(is_there)
        {
            break;
        }
        assert!(begin.elapsed() < LONG, "{reasons:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_that_fails_its_probe_is_started_again() {
    let Some(world) = World::new("a_container_that_fails_its_probe").await else {
        return;
    };
    let probe = json!({"livenessProbe": {
        "exec": {"command": ["cat", "/tmp/alive"]}, "periodSeconds": 1, "failureThreshold": 2}});
    let text = "touch /tmp/alive; sleep 2; chmod 0 /tmp/alive; mkdir /tmp/x; exec sleep 100000";
    let mut a = with(script("a", text), probe);
    // Root reads everything.
    a["securityContext"] = json!({"runAsUser": 1234});
    world.create("probed", json!({"containers": [a]})).await;
    let again = |pod: &Value| container(pod, 0)["restartCount"].as_i64() >= Some(1);
    let pod = world.until("probed", "started again", again).await;
    // `sleep` as the first process does not hear SIGTERM.
    let ended = &container(&pod, 0)["lastState"]["terminated"];
    assert_eq!(ended["exitCode"], 137, "{pod:#}");
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pod_has_its_time_and_keeps_its_end() {
    let Some(world) = World::new("a_pod_has_its_time").await else {
        return;
    };
    // The time counts from the start of the pod, with the pull of its image. How
    // long that takes is not the matter here, so another pod gets it before.
    world.create("before", one("sleep 100000")).await;
    world.until_running("before").await;
    world.delete("before").await;
    let limit = json!({"activeDeadlineSeconds": 30});
    world
        .create("late", with(one("echo here; sleep 100000"), limit))
        .await;
    world.until_running("late").await;
    let pod = world.until_phase("late", "Failed").await;
    assert_eq!(pod["status"]["reason"], "DeadlineExceeded");
    assert_eq!(world.output("late", "a").await, "here\n");
    // What it used is given back, though the pod is still there.
    let begin = Instant::now();
    // Only its dead container stays, with its log.
    let is_container = |left: &String| left.contains("/containers/containers/");
    let is_kept = |left: &String| left.starts_with("folder") || is_container(left);
    while !world.left().iter().all(is_kept) {
        assert!(begin.elapsed() < LONG, "{:#?}", world.left());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    world.end().await;
}

// ── many, and in the middle of everything ───────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_pod_is_deleted_at_any_moment_of_its_start() {
    let Some(world) = World::new("a_pod_is_deleted_at_any_moment").await else {
        return;
    };
    let spec = || {
        let volume = json!({"volumes": [{"name": "v", "emptyDir": {"medium": "Memory"}}],
                            "shareProcessNamespace": true});
        let a = with(
            script("a", "sleep 100000"),
            json!({
            "volumeMounts": [{"name": "v", "mountPath": "/v"}]}),
        );
        with(
            json!({"initContainers": [script("i", "true")], "containers": [a]}),
            volume,
        )
    };
    for n in 0..20 {
        let name = format!("short-{n}");
        world.create(&name, spec()).await;
        tokio::time::sleep(Duration::from_millis(n * 40)).await;
        let params = DeleteParams::default();
        world.pods().delete(&name, &params).await.unwrap();
    }
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hundred_small_pods() {
    let Some(world) = World::new("a_hundred_small_pods").await else {
        return;
    };
    let begin = Instant::now();
    for n in 0..100 {
        let text = format!("echo pod {n}; exec sleep 100000");
        world.create(&format!("small-{n}"), one(&text)).await;
    }
    // Which of them is the last nobody knows, so all have the same end.
    let end = begin + 5 * LONG;
    for n in 0..100 {
        let name = format!("small-{n}");
        world.until_end(&name, "ready", end, is_ready).await;
    }
    println!("a hundred pods run after {:?}", begin.elapsed());
    for n in [0, 42, 99] {
        let output = world.output(&format!("small-{n}"), "a").await;
        assert_eq!(output, format!("pod {n}\n"));
    }
    let begin = Instant::now();
    world.end().await;
    println!("and are gone after {:?}", begin.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kubelet_that_is_killed_is_no_trouble_for_the_pods() {
    let Some(mut world) = World::new("a_kubelet_that_is_killed").await else {
        return;
    };
    let text = "echo begin; sleep 100000";
    for n in 0..5 {
        world.create(&format!("before-{n}"), one(text)).await;
    }
    let done = with(one("sleep 3; exit 0"), json!({"restartPolicy": "Never"}));
    world.create("ends", done).await;
    let mut ids = Vec::new();
    for n in 0..5 {
        let pod = world.until_running(&format!("before-{n}")).await;
        ids.push(container(&pod, 0)["containerID"].clone());
    }
    world.until_running("ends").await;
    // Again and again, while other pods come and go.
    for round in 0..8 {
        for n in 0..3 {
            let volume = json!({"volumes": [{"name": "v", "emptyDir": {"medium": "Memory"}}]});
            let name = format!("during-{round}-{n}");
            world.create(&name, with(one("sleep 100000"), volume)).await;
        }
        if round > 0 {
            for n in 0..2 {
                let name = format!("during-{}-{n}", round - 1);
                let params = DeleteParams::default();
                world.pods().delete(&name, &params).await.unwrap();
            }
        }
        tokio::time::sleep(Duration::from_millis(60 * round)).await;
        world.kill();
        if round == 5 {
            // What ends while nobody looks is seen later.
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        world.start();
    }
    for round in 0..8 {
        world.until_running(&format!("during-{round}-2")).await;
    }
    let pod = world.until_phase("ends", "Succeeded").await;
    assert_eq!(container(&pod, 0)["state"]["terminated"]["exitCode"], 0);
    for (n, id) in ids.iter().enumerate() {
        let pod = world.until_running(&format!("before-{n}")).await;
        let status = container(&pod, 0);
        assert_eq!(
            (&status["containerID"], &status["restartCount"]),
            (id, &json!(0))
        );
        assert_eq!(world.output(&format!("before-{n}"), "a").await, "begin\n");
    }
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pod_that_was_deleted_while_nobody_was_there_goes() {
    let Some(mut world) = World::new("a_pod_that_was_deleted_while_nobody").await else {
        return;
    };
    world.create("forced", one("sleep 100000")).await;
    world.until_running("forced").await;
    world.kill();
    let params = DeleteParams::default().grace_period(0);
    world.pods().delete("forced", &params).await.unwrap();
    world.start();
    world.end().await;
}

// ── logs and numbers ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn logs_are_what_was_written() {
    let Some(world) = World::new("logs_are_what_was_written").await else {
        return;
    };
    // The two outputs are two pipes, so there is time between them.
    let text = "echo one; sleep 0.3; echo two >&2; sleep 0.3; echo three; \
                while [ ! -e /tmp/go ]; do sleep 0.1; done; echo four; exit 0";
    let hook = json!({"readinessProbe": {"exec": {"command": ["cat", "/tmp/ready"]}}});
    let pod = json!({"containers": [with(script("a", text), hook)], "restartPolicy": "Never"});
    world.create("talks", pod).await;
    let written = |pod: &Value| container(pod, 0)["started"] == true;
    world.until("talks", "running", written).await;
    let get = |params: LogParams| world.logs("talks", params);
    let begin = Instant::now();
    while get(LogParams::default()).await.unwrap() != "one\ntwo\nthree\n" {
        assert!(begin.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let params = LogParams {
        tail_lines: Some(1),
        ..Default::default()
    };
    assert_eq!(get(params).await.unwrap(), "three\n");
    let params = LogParams {
        limit_bytes: Some(5),
        ..Default::default()
    };
    assert_eq!(get(params).await.unwrap(), "one\nt");
    let params = LogParams {
        since_seconds: Some(3600),
        timestamps: true,
        ..Default::default()
    };
    let lines = get(params).await.unwrap();
    let first = lines.lines().next().unwrap();
    assert!(
        first.starts_with("20") && first.ends_with("Z one"),
        "{first}"
    );
    // Followed, it ends when the container does.
    let params = LogParams {
        follow: true,
        ..Default::default()
    };
    let follow = get(params);
    let go = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Nobody can run a command yet, so the file is put there from here.
        let pod = world.get("talks").await;
        let id = container(&pod, 0)["containerID"]
            .as_str()
            .unwrap()
            .to_string();
        let id = id.trim_start_matches("cave://").to_string();
        let root = world.state().join("containers/containers").join(id);
        std::fs::write(root.join("merged/tmp/go"), "").unwrap();
    };
    let (all, ()) = tokio::join!(tokio::time::timeout(LONG, follow), go);
    assert_eq!(all.unwrap().unwrap(), "one\ntwo\nthree\nfour\n");
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_port_answers_only_those_who_may() {
    let Some(world) = World::new("the_port_answers_only_those").await else {
        return;
    };
    world.create("web", one("while true; do true; done")).await;
    world.until_running("web").await;
    let url = |path: &str| format!("https://127.0.0.1:{}{path}", world.port);
    let client = |user: Option<&str>| {
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .danger_accept_invalid_certs(true)
            .no_proxy();
        if let Some(user) = user {
            let mut pem = std::fs::read(world.server.file(&format!("{user}.crt"))).unwrap();
            pem.extend(std::fs::read(world.server.file(&format!("{user}.key"))).unwrap());
            builder = builder.identity(reqwest::Identity::from_pem(&pem).unwrap());
        }
        builder.build().unwrap()
    };
    let logs = format!("/containerLogs/{}/web/a", world.name);
    let paths = [
        "/healthz",
        "/pods",
        "/stats/summary",
        &logs,
        "/exec/a/b/c",
        "/nothing",
    ];
    for path in paths {
        let answer = client(None).get(url(path)).send().await.unwrap();
        assert_eq!(answer.status(), 401, "{path}");
        let request = client(None).get(url(path)).bearer_auth("nobody knows this");
        assert_eq!(request.send().await.unwrap().status(), 401, "{path}");
        let answer = client(Some("nobody")).get(url(path)).send().await.unwrap();
        assert_eq!(answer.status(), 403, "{path}");
    }
    let admin = client(Some("admin"));
    let get = |path: &str| admin.get(url(path)).send();
    assert_eq!(get("/healthz").await.unwrap().text().await.unwrap(), "ok");
    let answer = get("/exec/a/b/c").await.unwrap();
    assert_eq!(answer.status(), 501);
    let pods: Value = get("/pods").await.unwrap().json().await.unwrap();
    assert_eq!(pods["items"][0]["metadata"]["name"], "web");
    assert_eq!(pods["items"][0]["status"]["phase"], "Running");
    get("/stats/summary").await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let stats: Value = get("/stats/summary").await.unwrap().json().await.unwrap();
    let pod = &stats["pods"][0];
    assert_eq!(pod["podRef"]["name"], "web");
    // One processor, all the time.
    let cpu = pod["containers"][0]["cpu"]["usageNanoCores"]
        .as_u64()
        .unwrap();
    assert!((100_000_000..1_500_000_000).contains(&cpu), "{cpu}");
    assert!(pod["memory"]["workingSetBytes"].as_u64().unwrap() > 0);
    assert!(stats["node"]["memory"]["availableBytes"].as_u64().unwrap() > 0);

    // A token of a service account that may.
    let accounts: Api<ServiceAccount> = Api::namespaced(world.client.clone(), &world.name);
    let request = json!({"spec": {"audiences": ["https://kubernetes.default.svc"]}});
    let request = serde_json::from_value(request).unwrap();
    let params = PostParams::default();
    let made = accounts
        .create_token_request("default", &params, &request)
        .await;
    let token = made.unwrap().status.unwrap().token.unwrap();
    let request = client(None).get(url("/healthz")).bearer_auth(&token);
    assert_eq!(request.send().await.unwrap().status(), 403);
    use k8s_openapi::api::rbac::v1::ClusterRoleBinding;
    let bindings: Api<ClusterRoleBinding> = Api::all(world.client.clone());
    let binding = json!({
        "metadata": {"name": world.name},
        "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole",
                    "name": "system:kubelet-api-admin"},
        "subjects": [{"kind": "ServiceAccount", "name": "default", "namespace": world.name}]
    });
    let binding = serde_json::from_value(binding).unwrap();
    bindings
        .create(&PostParams::default(), &binding)
        .await
        .unwrap();
    let begin = Instant::now();
    loop {
        let request = client(None).get(url("/healthz")).bearer_auth(&token);
        if request.send().await.unwrap().status() == 200 {
            break;
        }
        assert!(begin.elapsed() < LONG);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    world.end().await;
}

// ── the node ────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn the_node_says_what_it_is_and_how() {
    let Some(mut world) = World::new("the_node_says_what_it_is").await else {
        return;
    };
    let node = world.node().await;
    let status = &node["status"];
    let info = &status["nodeInfo"];
    let version = info["containerRuntimeVersion"].as_str().unwrap();
    assert!(
        version.starts_with("runc://") || version.starts_with("crun://"),
        "{version}"
    );
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    assert_eq!(info["kernelVersion"], kernel.trim());
    assert_eq!(status["capacity"]["pods"], "110");
    let expected = json!({"type": "InternalIP", "address": "127.0.0.1"});
    assert_eq!(status["addresses"][0], expected);
    assert_eq!(
        status["daemonEndpoints"]["kubeletEndpoint"]["Port"],
        world.port
    );
    assert_eq!(node["metadata"]["labels"]["kubernetes.io/os"], "linux");
    assert_eq!(condition(&node, "NetworkUnavailable")["status"], "True");
    use k8s_openapi::api::coordination::v1::Lease;
    let leases: Api<Lease> = Api::namespaced(world.client.clone(), "kube-node-lease");
    let begin = Instant::now();
    let lease = loop {
        if let Some(lease) = leases.get_opt(&world.name).await.unwrap() {
            break lease;
        }
        assert!(begin.elapsed() < LONG, "{}", world.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        lease.spec.unwrap().holder_identity,
        Some(world.name.clone())
    );

    // A condition somebody else wrote stays, and where no container can run
    // the node is not ready.
    let nodes: Api<Node> = Api::all(world.client.clone());
    let conditions = status["conditions"].as_array().unwrap().iter().cloned();
    let other = json!({"type": "example.org/Other", "status": "True"});
    let conditions: Vec<Value> = conditions.chain([other]).collect();
    let patch = json!({"status": {"conditions": conditions}});
    let params = PatchParams::default();
    nodes
        .patch_status(&world.name, &params, &Patch::Merge(&patch))
        .await
        .unwrap();
    world.kill();
    let broken = (
        "CAVE_OCI_RUNTIME".to_string(),
        "/no/such/program".to_string(),
    );
    world.env.push(broken);
    world.start();
    let begin = Instant::now();
    loop {
        let node = world.node().await;
        let ready = condition(&node, "Ready");
        if ready["status"] == "False" {
            let why = ready["message"].as_str().unwrap();
            assert!(why.contains("CAVE_OCI_RUNTIME"), "{why}");
            assert_eq!(condition(&node, "example.org/Other")["status"], "True");
            break;
        }
        assert!(begin.elapsed() < LONG, "{}", world.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    world.kill();
    world.env.clear();
    world.start();
    world.until_ready().await;
    world.end().await;
}

// ── when something is away ──────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn pods_go_on_while_the_apiserver_does_not_answer() {
    let test = "pods_go_on_while_the_apiserver_does_not_answer";
    // The others need theirs.
    if !needs::root(test) {
        return;
    }
    let Some(server) = ApiServer::start(test).await else {
        return;
    };
    let Some(mut world) = World::with(test, Arc::new(server)).await else {
        return;
    };
    let crashes = one("echo again; sleep 2; exit 1");
    world.create("crashes", crashes).await;
    world.until_running("crashes").await;
    world.server.pause(true);
    // It ends and is started again, also by a kubelet that begins meanwhile.
    let logs = world.state().join("logs");
    let count = || {
        let folders = std::fs::read_dir(&logs).unwrap().flatten();
        let files = folders.flat_map(|f| std::fs::read_dir(f.path().join("a")).unwrap());
        // `4.log` is that of the fifth start. The first ones are gone by then.
        let names = files.flatten().map(|file| file.file_name());
        let numbers = names.filter_map(|name| {
            let name = name.to_str()?.strip_suffix(".log")?;
            name.parse::<usize>().ok()
        });
        numbers.max().map_or(0, |last| last + 1)
    };
    let begin = Instant::now();
    while count() < 2 {
        assert!(begin.elapsed() < LONG, "{}", world.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    world.kill();
    world.start();
    let before = count();
    while count() <= before {
        assert!(begin.elapsed() < LONG, "{}", world.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    world.server.pause(false);
    // The apiserver may close the connections it had before it stood still.
    world.client = world.server.client("admin").await;
    let again = |pod: &Value| container(pod, 0)["restartCount"].as_i64() >= Some(2);
    world.until("crashes", "told about", again).await;
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_namespace_that_is_lost_is_made_again() {
    let Some(world) = World::new("a_shared_namespace_that_is_lost").await else {
        return;
    };
    let shared = json!({"shareProcessNamespace": true});
    world
        .create("shares", with(one("sleep 100000"), shared))
        .await;
    world.until_running("shares").await;
    let init = std::fs::read_dir("/proc").unwrap().flatten().find(|entry| {
        let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let line = String::from_utf8_lossy(&line).into_owned();
        line.contains("sandbox-init") && line.contains(world.dir.path().to_str().unwrap())
    });
    let init = init.unwrap().file_name().into_string().unwrap();
    Command::new("kill").args(["-9", &init]).status().unwrap();
    let again = |pod: &Value| container(pod, 0)["restartCount"] == 1;
    world.until("shares", "started again", again).await;
    world.until_running("shares").await;
    world.end().await;
}
