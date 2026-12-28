// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cave-runtime --run-pods` on an empty data folder is a cluster of one node:
//! what somebody applies with `kubectl` runs.
//!
//! These tests need root, an OCI runtime, `nft`, `ip` and `kubectl`
//! (`CAVE_TEST_KUBECTL` names one that is not in the `PATH`). Without them, or
//! where the apiserver lacks something, a line says what is left out. Each has
//! a network of its own, so nothing of that of the computer is touched.

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "../../../../compute/cave-kubelet/tests/common/image.rs"]
mod image;
#[path = "../../../../compute/cave-cri/tests/common/layer.rs"]
mod layer;
#[path = "../../../../compute/cave-kubelet/tests/common/needs.rs"]
mod needs;
#[path = "../../../../compute/cave-cri/tests/common/registry.rs"]
mod registry;

use registry::TestRegistry;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(90);

// ── the program in the pods ─────────────────────────────────────────────────

/// This very file is also what runs in the pods: a server that answers with
/// the name of its pod, or somebody who asks one again and again.
#[test]
fn in_a_pod() {
    let Ok(role) = std::env::var("CAVE_TEST_IN_A_POD") else {
        return;
    };
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    let name = name.trim();
    match role.split_once(' ') {
        None => {
            let listener = TcpListener::bind("0.0.0.0:80").unwrap();
            for stream in listener.incoming() {
                let _ = stream.and_then(|mut stream| stream.write_all(name.as_bytes()));
            }
        }
        // `ask <address>`
        Some((_, address)) => loop {
            let answer = ask(address).unwrap_or_else(|e| format!("no answer: {e}"));
            println!("{address} says {answer}");
            std::thread::sleep(Duration::from_millis(200));
        },
    }
}

fn ask(address: &str) -> std::io::Result<String> {
    use std::net::ToSocketAddrs;
    let patience = Duration::from_secs(2);
    let mut last = std::io::ErrorKind::NotFound.into();
    for place in address.to_socket_addrs()? {
        let mut text = String::new();
        let asked = TcpStream::connect_timeout(&place, patience).and_then(|mut stream| {
            stream.set_read_timeout(Some(patience))?;
            stream.read_to_string(&mut text)
        });
        match asked {
            Ok(_) => return Ok(text),
            Err(e) => last = e,
        }
    }
    Err(last)
}

// ── a computer for the test ─────────────────────────────────────────────────

/// Runs the test `name` again as a process with a network of its own. Returns
/// whether this is that process.
fn alone(name: &str) -> bool {
    const INSIDE: &str = "CAVE_TEST_ALONE";
    if std::env::var_os(INSIDE).is_some() {
        shell(
            "ip link set lo up && ip link add up0 type veth peer name up1 \
             && ip addr add 192.0.2.10/24 dev up0 && ip link set up0 up \
             && ip link set up1 up && ip route add default via 192.0.2.1",
        );
        return true;
    }
    if !needs::root(name) {
        return false;
    }
    for program in ["nft", "ip", "bridge", "unshare"] {
        if !is_there(program) {
            needs::left_out(name, &format!("there is no program {program}"));
            return false;
        }
    }
    if let Err(why) = cave_cri::oci_runtime::find() {
        needs::left_out(name, &why.to_string());
        return false;
    }
    if kubectl_program().is_none() {
        needs::left_out(name, "there is no kubectl");
        return false;
    }
    // They share the cgroups of the computer, so they take turns.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let status = Command::new("unshare")
        .arg("--net")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(INSIDE, "1")
        .status();
    assert!(status.unwrap().success());
    false
}

fn is_there(program: &str) -> bool {
    let line = format!("command -v {program}");
    let found = Command::new("sh").args(["-c", &line]).output();
    found.is_ok_and(|output| output.status.success())
}

fn shell(line: &str) -> String {
    let output = Command::new("sh").args(["-c", line]).output().unwrap();
    assert!(output.status.success(), "{line}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn kubectl_program() -> Option<PathBuf> {
    let named = std::env::var_os("CAVE_TEST_KUBECTL").map(PathBuf::from);
    named.or_else(|| is_there("kubectl").then(|| "kubectl".into()))
}

struct World {
    dir: tempfile::TempDir,
    server: Option<Child>,
    image: String,
    _registry: TestRegistry,
}

impl World {
    async fn new() -> Self {
        let registry = TestRegistry::start().await;
        let program = std::env::current_exe().unwrap();
        let more = json!({
            "Entrypoint": ["/bin/pod", "--exact", "in_a_pod", "--nocapture"],
            "Cmd": [], "Env": ["PATH=/bin", "CAVE_TEST_IN_A_POD=serve"]
        });
        let image = image::serve_also(&registry, "pod", more, &[("pod", &program)]);
        let mut world = Self {
            dir: tempfile::tempdir().unwrap(),
            server: None,
            image,
            _registry: registry,
        };
        world.start();
        world
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cave-runtime"));
        command
            .arg("--data-dir")
            .arg(self.data())
            .args(["--node-name", "one"])
            .env("HOME", self.dir.path())
            .stdin(Stdio::null());
        clean(&mut command);
        command.env("CAVE_ROOT_DIR", self.dir.path().join("engine"));
        command.env("RUST_LOG", "info");
        command
    }

    fn start(&mut self) {
        let log = File::options()
            .create(true)
            .append(true)
            .open(self.dir.path().join("log"));
        let log = log.unwrap();
        let mut command = self.command();
        let command = command.args(["--port", "0", "--run-pods"]);
        let child = command.stdout(log.try_clone().unwrap()).stderr(log).spawn();
        self.server = Some(child.unwrap());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    /// Ends the server as systemd does it.
    fn stop(&mut self) {
        let mut server = self.server.take().unwrap();
        shell(&format!("kill -TERM {}", server.id()));
        let begin = Instant::now();
        while server.try_wait().unwrap().is_none() {
            assert!(begin.elapsed() < LONG, "it does not end\n{}", self.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `kubectl` as the administrator. The error is what it wrote.
    fn kubectl(&self, args: &[&str], input: &str) -> Result<String, String> {
        let kubeconfig = self.data().join("kubeconfig/admin.kubeconfig");
        let mut child = Command::new(kubectl_program().unwrap())
            .arg("--kubeconfig")
            .arg(kubeconfig)
            .args(["--request-timeout", "10s"])
            .args(args)
            .env("HOME", self.dir.path())
            .env("NO_PROXY", "*")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).ok();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
        match output.status.success() {
            true => Ok(text(output.stdout)),
            false => Err(text(output.stderr)),
        }
    }

    fn apply(&self, objects: &[Value]) {
        let all: Vec<String> = objects.iter().map(Value::to_string).collect();
        let done = self.kubectl(&["apply", "-f", "-"], &all.join("\n---\n"));
        done.unwrap_or_else(|why| panic!("{why}\n{}", self.log()));
    }

    /// `cavectl apply` on port 8080, with the token of this computer. Whether
    /// there is a `cavectl`: it is built with the workspace.
    fn cavectl_applies(&self, object: &Value) -> bool {
        let program = Path::new(env!("CARGO_BIN_EXE_cave-runtime")).with_file_name("cavectl");
        if !program.is_file() {
            return false;
        }
        let log = self.log();
        let line = log.lines().rfind(|l| l.contains("CAVE Runtime listening"));
        let line: Value = serde_json::from_str(line.unwrap()).unwrap();
        let address = line["fields"]["address"].as_str().unwrap();
        let file = self.dir.path().join("object.json");
        std::fs::write(&file, object.to_string()).unwrap();
        let mut command = Command::new(program);
        clean(&mut command);
        command
            .args(["--server", &format!("http://{address}"), "apply", "-f"])
            .arg(file)
            .env("CAVE_DATA_DIR", self.data());
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        true
    }

    fn json(&self, what: &str) -> Value {
        let args: Vec<&str> = ["get"].into_iter().chain(what.split(' ')).collect();
        let text = self.kubectl(&[&args[..], &["-o", "json"]].concat(), "");
        text.map_or(Value::Null, |text| serde_json::from_str(&text).unwrap())
    }

    fn until<T>(&self, what: &str, look: impl Fn(&Self) -> Option<T>) -> T {
        let begin = Instant::now();
        loop {
            if let Some(found) = look(self) {
                return found;
            }
            let ended = self
                .server
                .as_ref()
                .is_some_and(|server| !Path::new(&format!("/proc/{}/exe", server.id())).exists());
            if ended || begin.elapsed() > LONG {
                let show = |what| match self.kubectl(&["get", what, "-A", "-o", "wide"], "") {
                    Ok(text) | Err(text) => text,
                };
                let there = show("deployments,replicasets,pods,nodes");
                panic!("never: {what}\n{there}\n{}\n{}", show("events"), self.log());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The node says that it can run pods, or this apiserver cannot know one.
    fn until_ready(&self, test: &str) -> bool {
        let api = |s: &Self| match s.kubectl(&["get", "nodes"], "") {
            Ok(_) => Some(None),
            Err(why) if why.contains("refused") || why.contains("no such file") => None,
            Err(why) => Some(Some(why)),
        };
        if let Some(why) = self.until("the apiserver answers", api) {
            let why = why.lines().last().unwrap_or_default().to_string();
            needs::left_out(
                test,
                &format!("the apiserver does not speak to kubectl: {why}"),
            );
            return false;
        }
        let ready = self.until("the node is ready", |s| {
            let node = s.json("node one");
            let conditions = node["status"]["conditions"].as_array()?.clone();
            let is = |kind: &str, status: &str| {
                let mut all = conditions.iter();
                all.any(|c| c["type"] == kind && c["status"] == status)
            };
            let is_ready = is("Ready", "True") && is("NetworkUnavailable", "False");
            is_ready.then(|| conditions.clone())
        });
        // Nothing is given to a node whose disk or memory is almost used up.
        let full = ready.iter().find(|condition| {
            let kind = condition["type"].as_str().unwrap_or_default();
            kind.ends_with("Pressure") && condition["status"] == "True"
        });
        if let Some(full) = full {
            needs::left_out(test, &format!("this computer has {}", full["type"]));
        }
        full.is_none()
    }

    /// The names of the pods with the label `app=<app>` that are ready.
    fn ready(&self, app: &str) -> Vec<String> {
        let pods = self.json(&format!("pods -l app={app}"));
        let pods = pods["items"].as_array().cloned().unwrap_or_default();
        let ready = pods.iter().filter(|pod| {
            let conditions = pod["status"]["conditions"].as_array();
            let mut all = conditions.into_iter().flatten();
            pod["metadata"]["deletionTimestamp"].is_null()
                && all.any(|c| c["type"] == "Ready" && c["status"] == "True")
        });
        let names = ready.map(|pod| pod["metadata"]["name"].as_str().unwrap().to_string());
        names.collect()
    }

    fn until_ready_pods(&self, app: &str, count: usize) -> Vec<String> {
        self.until(&format!("{count} pods of {app}"), |s| {
            Some(s.ready(app)).filter(|names| names.len() == count)
        })
    }

    /// What a pod wrote last. Its log is a file on this computer.
    fn last_line(&self, pod: &str) -> String {
        let logs = self.data().join("kubelet/logs");
        let folders = std::fs::read_dir(logs).into_iter().flatten().flatten();
        let start = format!("default_{pod}_");
        let of_pod = |f: &std::fs::DirEntry| f.file_name().to_string_lossy().starts_with(&start);
        let text = folders
            .filter(of_pod)
            .find_map(|folder| std::fs::read_to_string(folder.path().join("a/0.log")).ok());
        let text = text.unwrap_or_default();
        text.lines().last().unwrap_or_default().to_string()
    }

    fn pod(&self, name: &str, more: Value) -> Value {
        let mut container = json!({"name": "a", "image": self.image});
        for (key, value) in more.as_object().unwrap() {
            container[key] = value.clone();
        }
        json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "labels": {"app": name}},
            "spec": {
                "nodeName": "one", "terminationGracePeriodSeconds": 1,
                "containers": [container]
            }
        })
    }

    /// Nothing of a pod is left on this computer.
    fn until_nothing_is_left(&self) {
        self.until("no pod is left", |s| {
            let pods = s.json("pods -A");
            pods["items"].as_array()?.is_empty().then_some(())
        });
        let is_empty = |folder: PathBuf| {
            std::fs::read_dir(folder).map_or(true, |mut entries| entries.next().is_none())
        };
        let engine = self.dir.path().join("engine");
        self.until("its folders are gone", |_| {
            let gone = is_empty(self.data().join("kubelet/pods"))
                && is_empty(self.data().join("kubelet/logs"))
                && is_empty(engine.join("containers"))
                && is_empty(engine.join("run/sandboxes"));
            gone.then_some(())
        });
        let here = self.dir.path().to_str().unwrap();
        self.until("no process is left", |_| {
            (!processes(here)
                .iter()
                .any(|line| line.contains("container-monitor")))
            .then_some(())
        });
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let left: Vec<&str> = mounts.lines().filter(|line| line.contains(here)).collect();
        assert!(left.is_empty(), "{left:#?}");
        let links = shell("ip -o link");
        assert!(!links.contains("cave0p"), "{links}");
    }
}

/// Nothing in the environment of the tests says anything about the server.
fn clean(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy().to_uppercase();
        if text.starts_with("CAVE_") || text.ends_with("_PROXY") || text == "RUST_LOG" {
            command.env_remove(name);
        }
    }
}

/// The command lines with `text` in them.
fn processes(text: &str) -> Vec<String> {
    let all = std::fs::read_dir("/proc").unwrap().flatten();
    let lines = all.filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok());
    let lines = lines.map(|line| String::from_utf8_lossy(&line).replace('\0', " "));
    lines.filter(|line| line.contains(text)).collect()
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            server.kill().ok();
            server.wait().ok();
        }
        // Only a test that failed leaves something for this.
        let done = self
            .command()
            .args(["node", "clean-up", "--with-pods"])
            .output();
        if !std::thread::panicking() {
            let done = done.unwrap();
            assert!(done.status.success(), "{done:?}");
            let tables = shell("nft list tables");
            assert!(!tables.contains("cave"), "{tables}");
            assert!(!shell("ip -o link").contains("cave0"));
        }
    }
}

// ── the tests ───────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_pod_for_this_node_runs_and_outlives_the_server() {
    let test = "a_pod_for_this_node_runs_and_outlives_the_server";
    if !alone(test) {
        return;
    }
    // A computer can get its address later than this.
    let address = "192.0.2.10/24 dev up0";
    shell(&format!("ip addr del {address}"));
    let mut world = World::new().await;
    if !world.until_ready(test) {
        return;
    }
    let addresses = |s: &World| s.json("node one")["status"]["addresses"].to_string();
    assert!(!addresses(&world).contains("InternalIP"));
    shell(&format!(
        "ip addr add {address} && ip route add default via 192.0.2.1"
    ));
    world.until("the node has its address", |s| {
        addresses(s).contains("192.0.2.10").then_some(())
    });
    let kubelet = |ip: &str| std::net::TcpStream::connect((ip, 10250)).is_ok();
    world.until("the port of the kubelet", |_| {
        kubelet("192.0.2.10").then_some(())
    });
    assert!(!kubelet("127.0.0.1"));
    let port = json!({"ports": [{"containerPort": 80, "hostPort": 8088}]});
    world.apply(&[world.pod("web", port)]);
    world.until_ready_pods("web", 1);
    let address = |s: &World| {
        let pod = s.json("pod web");
        pod["status"]["podIP"].as_str().map(|ip| format!("{ip}:80"))
    };
    let address = world.until("its address", address);
    assert!(address.starts_with("10.42.0."), "{address}");
    assert_eq!(ask(&address).unwrap(), "web");
    assert_eq!(ask("192.0.2.10:8088").unwrap(), "web");
    let node = world.json("node one");
    assert_eq!(node["spec"]["podCIDR"], "10.42.0.0/24");

    // It goes on while the server is away, and the next one finds it.
    let id = |s: &World| s.json("pod web")["status"]["containerStatuses"][0]["containerID"].clone();
    let before = id(&world);
    world.stop();
    assert_eq!(ask(&address).unwrap(), "web");
    // Nothing is taken away from under a pod.
    let refused = world.command().args(["node", "clean-up"]).output().unwrap();
    assert!(!refused.status.success());
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(why.contains("1 pods with 1 containers"), "{why}");
    assert_eq!(ask(&address).unwrap(), "web");
    world.start();
    assert!(world.until_ready(test));
    assert_eq!(id(&world), before);
    assert_eq!(ask(&address).unwrap(), "web");
    world.kubectl(&["delete", "pod", "web"], "").unwrap();
    world.until_nothing_is_left();
    world.stop();
}

/// The kinds that the controllers, the scheduler, the names and the services
/// read before they begin.
const KINDS: [&str; 5] = [
    "/apis/discovery.k8s.io/v1/endpointslices",
    "/apis/coordination.k8s.io/v1/leases",
    "/apis/policy/v1/poddisruptionbudgets",
    "/apis/storage.k8s.io/v1/csinodes",
    "/api/v1/replicationcontrollers",
];

#[tokio::test(flavor = "multi_thread")]
async fn what_somebody_applies_runs() {
    let test = "what_somebody_applies_runs";
    if !alone(test) {
        return;
    }
    let mut world = World::new().await;
    if !world.until_ready(test) {
        return;
    }
    let unknown = |kind: &&str| world.kubectl(&["get", "--raw", kind], "").is_err();
    let missing: Vec<&str> = KINDS.into_iter().filter(|kind| unknown(kind)).collect();
    if !missing.is_empty() {
        let why = format!("the apiserver has no {}", missing.join(", "));
        return needs::left_out(test, &why);
    }
    // What belongs to something that is not there goes.
    world.apply(&[json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "left-over", "ownerReferences": [{
            "apiVersion": "apps/v1", "kind": "Deployment", "name": "gone",
            "uid": "00000000-0000-4000-8000-000000000001"
        }]}
    })]);
    world.until("nothing without its owner", |s| {
        s.json("configmap left-over").is_null().then_some(())
    });

    let deployment = json!({
        "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"},
        "spec": {
            "replicas": 2, "selector": {"matchLabels": {"app": "web"}},
            "template": {
                "metadata": {"labels": {"app": "web"}},
                "spec": {
                    "terminationGracePeriodSeconds": 1,
                    "containers": [{"name": "a", "image": world.image}]
                }
            }
        }
    });
    let service = json!({
        "apiVersion": "v1", "kind": "Service", "metadata": {"name": "web"},
        "spec": {"selector": {"app": "web"}, "ports": [{"port": 8000, "targetPort": 80}]}
    });
    match world.cavectl_applies(&service) {
        true => world.apply(&[deployment]),
        false => {
            needs::left_out(test, "cavectl apply, there is no cavectl beside the server");
            world.apply(&[deployment, service]);
        }
    }
    let first = world.until_ready_pods("web", 2);

    // From another pod, by the address of the service and by its name.
    let address = world.until("the address of the service", |s| {
        let service = s.json("service web");
        service["spec"]["clusterIP"]
            .as_str()
            .map(|ip| format!("{ip}:8000"))
    });
    for (name, target) in [("by-address", &*address), ("by-name", "web:8000")] {
        let ask =
            json!({"env": [{"name": "CAVE_TEST_IN_A_POD", "value": format!("ask {target}")}]});
        world.apply(&[world.pod(name, ask)]);
    }
    let answers = |s: &World, names: &[String]| {
        let lines = ["by-address", "by-name"].map(|pod| s.last_line(pod));
        let good = |line: &String| names.iter().any(|name| line.ends_with(name.as_str()));
        lines.iter().all(good).then_some(())
    };
    world.until("both have an answer", |s| answers(s, &first));

    // One that is deleted comes back, and the service leads to those there are.
    world.kubectl(&["delete", "pod", &first[0]], "").unwrap();
    let second = world.until("another one", |s| {
        let names = s.ready("web");
        (names.len() == 2 && !names.contains(&first[0])).then_some(names)
    });
    world.until("both have an answer again", |s| answers(s, &second));

    world
        .kubectl(&["scale", "deployment", "web", "--replicas", "4"], "")
        .unwrap();
    let four = world.until_ready_pods("web", 4);

    // Another version takes the place of this one, pod by pod.
    let version = json!([{"name": "VERSION", "value": "2"}]);
    let patch = json!([
        {"op": "replace", "path": "/spec/replicas", "value": 2},
        {"op": "add", "path": "/spec/template/spec/containers/0/env", "value": version}
    ]);
    let patch = [
        "patch",
        "deployment",
        "web",
        "--type",
        "json",
        "-p",
        &patch.to_string(),
    ];
    world.kubectl(&patch, "").unwrap();
    let two = world.until("the new version alone", |s| {
        let names = s.ready("web");
        let all = s.json("pods -l app=web");
        let is_new = !names.iter().any(|name| four.contains(name));
        (names.len() == 2 && is_new && all["items"].as_array()?.len() == 2).then_some(names)
    });
    world.until("both have an answer of the new ones", |s| answers(s, &two));

    // Another server finds all of it, and starts nothing twice.
    world.stop();
    world.start();
    assert!(world.until_ready(test));
    world.until("all parts are ready", |s| {
        let last = s.log().rfind("CAVE Runtime listening")?;
        (!s.log()[last..].contains("\"level\":\"ERROR\"")).then_some(())
    });
    let same = |mut names: Vec<String>| {
        names.sort();
        names
    };
    assert_eq!(same(world.until_ready_pods("web", 2)), same(two.clone()));
    world.until("both have an answer still", |s| answers(s, &two));

    // A policy closes the pods, and opens them for one again.
    let policy = |from: Value| {
        json!({
            "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": "web"},
            "spec": {"podSelector": {"matchLabels": {"app": "web"}}, "ingress": [{"from": [
                {"podSelector": {"matchLabels": from}}
            ]}]}
        })
    };
    world.apply(&[policy(json!({"app": "by-name"}))]);
    world.until("only one has an answer", |s| {
        let (closed, open) = (s.last_line("by-address"), s.last_line("by-name"));
        let is_open = two.iter().any(|name| open.ends_with(name.as_str()));
        (closed.contains("no answer") && is_open).then_some(())
    });
    world
        .kubectl(&["delete", "networkpolicy", "web"], "")
        .unwrap();
    world.until("both have an answer without it", |s| answers(s, &two));

    world
        .kubectl(&["delete", "deployment,service", "web"], "")
        .unwrap();
    // Every part may do what it has to.
    let log = world.log();
    let refused: Vec<&str> = log.lines().filter(|l| l.contains("orbidden")).collect();
    assert!(refused.is_empty(), "{refused:#?}");
    world
        .kubectl(&["delete", "pod", "by-address", "by-name"], "")
        .unwrap();
    world.until_nothing_is_left();
    world.stop();
}

/// Without what pods need, the server is what it is without the option.
#[test]
fn a_computer_without_the_programs_has_a_server_all_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let nothing = dir.path().join("nothing");
    std::fs::create_dir(&nothing).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cave-runtime"));
    command
        .args(["--port", "0", "--run-pods", "--data-dir"])
        .arg(dir.path().join("data"))
        .env("HOME", dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    clean(&mut command);
    command
        .env("PATH", &nothing)
        .env("CAVE_OCI_RUNTIME", nothing.join("runc"));
    let mut child = command.spawn().unwrap();
    let mut lines = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
    let mut warning = None;
    let listens = lines.by_ref().any(|line| {
        let line = line.unwrap();
        if line.contains("no pods run on this computer") {
            warning = Some(line.clone());
        }
        line.contains("CAVE Runtime listening")
    });
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(listens && !Path::new(&dir.path().join("data/cluster.json")).exists());
    let warning = warning.expect("a line says what is missing");
    assert!(
        warning.contains("runc") || warning.contains("root"),
        "{warning}"
    );
}
