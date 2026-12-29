// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The same manifests for a server with the scheduler and the controllers of
//! Kubernetes 1.38 and for one with ours, each with its own rights. The
//! objects that result have to be the same, names, times and uids aside.
//!
//! The test plays the kubelets. It needs `CAVE_K8S_BIN` (see
//! `tests/common/real.rs` of cave-scheduler) and is left out without it.

#[path = "../../cave-scheduler/tests/common/mod.rs"]
mod common;

use cave_controller_manager::run::{CONTROLLERS, ControllerManagerConfig, run_as};
use cave_scheduler::run::SchedulerConfig;
use common::real::{RealServer, programs_for};
use common::within;
use k8s_openapi::api::core::v1::{Namespace, Node, Pod};
use kube::api::{
    Api, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams, PropagationPolicy,
};
use kube::core::ApiResource;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const NS: &str = "shop";

fn resource(kind: &str) -> ApiResource {
    let (group, version, plural) = match kind {
        "Deployment" => ("apps", "v1", "deployments"),
        "ReplicaSet" => ("apps", "v1", "replicasets"),
        "DaemonSet" => ("apps", "v1", "daemonsets"),
        "StatefulSet" => ("apps", "v1", "statefulsets"),
        "ControllerRevision" => ("apps", "v1", "controllerrevisions"),
        "Job" => ("batch", "v1", "jobs"),
        "CronJob" => ("batch", "v1", "cronjobs"),
        "EndpointSlice" => ("discovery.k8s.io", "v1", "endpointslices"),
        "PodDisruptionBudget" => ("policy", "v1", "poddisruptionbudgets"),
        "Pod" => ("", "v1", "pods"),
        "Service" => ("", "v1", "services"),
        "ResourceQuota" => ("", "v1", "resourcequotas"),
        "ConfigMap" => ("", "v1", "configmaps"),
        "ServiceAccount" => ("", "v1", "serviceaccounts"),
        "Event" => ("", "v1", "events"),
        k => panic!("what is a {k}"),
    };
    ApiResource {
        group: group.into(),
        version: version.into(),
        api_version: if group.is_empty() {
            version.into()
        } else {
            format!("{group}/{version}")
        },
        kind: kind.into(),
        plural: plural.into(),
    }
}

fn api(c: &kube::Client, kind: &str) -> Api<DynamicObject> {
    Api::namespaced_with(c.clone(), NS, &resource(kind))
}

struct Cluster {
    server: RealServer,
    client: kube::Client,
    stop: CancellationToken,
}

impl Drop for Cluster {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Cluster {
    async fn start(bin: std::path::PathBuf, ours: bool) -> Self {
        let mut server = RealServer::start(bin).await;
        let stop = CancellationToken::new();
        if ours {
            // Each controller is its own ServiceAccount, with what the
            // bootstrap policy gives to that and no more.
            let mut clients = BTreeMap::new();
            for name in CONTROLLERS {
                clients.insert(name, server.client_of_account(name).await);
            }
            let config = ControllerManagerConfig {
                root_ca: Some(std::fs::read_to_string(server.path("server.crt")).unwrap()),
                ..Default::default()
            };
            let kcm = run_as(
                server.client_of("kcm"),
                move |name| clients[name].clone(),
                config,
                stop.clone(),
            );
            tokio::spawn(kcm);
            let s = cave_scheduler::run::run(
                server.client_of("sched"),
                SchedulerConfig::default(),
                stop.clone(),
            );
            tokio::spawn(s);
        } else {
            server.spawn_upstream();
        }
        let client = server.client();
        let nodes: Api<Node> = Api::all(client.clone());
        for i in 0..3 {
            let name = format!("node-{i}");
            let disk = if i == 0 { "fast" } else { "slow" };
            let n: Node = common::from(json!({"metadata": {"name": name, "labels": {
                "kubernetes.io/hostname": name, "kubernetes.io/os": "linux", "disk": disk}}}));
            nodes.create(&PostParams::default(), &n).await.unwrap();
        }
        let me = Cluster {
            server,
            client: client.clone(),
            stop: stop.clone(),
        };
        me.heartbeat().await;
        tokio::spawn(kubelets(client, stop));
        me
    }

    async fn heartbeat(&self) {
        heartbeat(&self.client).await
    }

    async fn apply(&self) {
        let ns: Namespace = common::from(json!({"metadata": {"name": NS}}));
        Api::all(self.client.clone())
            .create(&PostParams::default(), &ns)
            .await
            .unwrap();
        // The quota only lets in what comes after the first count, and that goes for
        // what the controllers make as well.
        for doc in include_str!("manifests/all.objects").split("\n---\n") {
            let v: Value = kube_yaml(doc);
            let kind = v["kind"].as_str().unwrap().to_string();
            let o: DynamicObject = serde_json::from_value(v).unwrap();
            within(
                Duration::from_secs(20),
                "the object is accepted",
                || async {
                    match api(&self.client, &kind)
                        .create(&PostParams::default(), &o)
                        .await
                    {
                        Ok(_) => true,
                        Err(kube::Error::Api(e)) if e.code == 403 => false,
                        Err(e) => panic!("{kind} {:?}: {e}", o.metadata.name),
                    }
                },
            )
            .await;
            if kind == "ResourceQuota" {
                let name = o.metadata.name.as_deref().unwrap();
                within(Duration::from_secs(20), "the quota has counted", || async {
                    let quota = api(&self.client, &kind).get(name).await.unwrap();
                    quota.data["status"]["used"].is_object()
                })
                .await;
            }
        }
    }

    async fn patch(&self, kind: &str, name: &str, p: Value) {
        api(&self.client, kind)
            .patch(name, &PatchParams::default(), &Patch::Merge(p))
            .await
            .unwrap();
    }

    /// What the warnings say, for whoever looks for the reason of a difference.
    async fn print_warnings(&self, who: &str) {
        let events = api(&self.client, "Event");
        for e in events.list(&ListParams::default()).await.unwrap().items {
            let d = &e.data;
            if d["type"] == "Warning" {
                println!("WARNING {who} {}: {}", d["reason"], d["message"]);
            }
        }
    }

    /// Every object of the namespace, with everything taken out that differs
    /// from one run to the next.
    async fn state(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        // Names of pods and hashes appear in other objects and in messages.
        let mut drawn: Vec<(String, String)> = Vec::new();
        for p in api(&self.client, "Pod")
            .list(&ListParams::default())
            .await
            .unwrap()
            .items
        {
            if let (Some(n), Some(g)) = (p.metadata.name, p.metadata.generate_name) {
                if n.starts_with(&g) && n.len() == g.len() + 5 {
                    drawn.push((n, format!("{g}X")));
                }
            }
        }
        for r in api(&self.client, "ReplicaSet")
            .list(&ListParams::default())
            .await
            .unwrap()
            .items
        {
            let hash = r
                .metadata
                .labels
                .and_then(|l| l.get("pod-template-hash").cloned());
            drawn.extend(hash.map(|h| (h, "HASH".to_string())));
        }
        for kind in KINDS {
            let list = api(&self.client, kind)
                .list(&ListParams::default())
                .await
                .unwrap();
            let mut all: Vec<String> = list
                .items
                .iter()
                .map(|o| {
                    let mut v = serde_json::to_value(o).unwrap();
                    plain(kind, &mut v);
                    let mut text = serde_json::to_string(&v).unwrap();
                    for (from, to) in &drawn {
                        text = text.replace(from, to);
                    }
                    text
                })
                .collect();
            all.sort();
            out.insert(kind.to_string(), all);
        }
        // Which events there are, not how often.
        let list = api(&self.client, "Event")
            .list(&ListParams::default())
            .await
            .unwrap();
        // Two that write the same object at the same moment are a matter of time,
        // and whoever comes too late tries it again.
        let too_late = |e: &&DynamicObject| {
            let message = e.data["message"].as_str().unwrap_or("");
            message.contains("the object has been modified")
        };
        let mut events: Vec<String> = list
            .items
            .iter()
            .filter(|e| !too_late(e))
            .map(|e| {
                let d = &e.data;
                let s = |v: &Value| v.as_str().unwrap_or("").to_string();
                let from = if d["reportingComponent"].is_string() && d["reportingComponent"] != "" {
                    s(&d["reportingComponent"])
                } else {
                    s(&d["source"]["component"])
                };
                format!(
                    "{} {} {} by {from}",
                    s(&d["type"]),
                    s(&d["involvedObject"]["kind"]),
                    s(&d["reason"])
                )
            })
            .collect();
        // kube-apiserver says this about a Service that it meets while it is
        // still taking stock of the addresses.
        events.retain(|e| !e.ends_with(" by ipallocator-repair-controller"));
        events.sort();
        events.dedup();
        out.insert("Event".into(), events);
        out
    }
}

type State = BTreeMap<String, Vec<String>>;

/// So much there is of these at the least when the controllers have begun.
const LEAST: [(&str, usize); 4] = [
    ("Pod", 15),
    ("ReplicaSet", 3),
    ("EndpointSlice", 3),
    ("ConfigMap", 1),
];

fn has_begun(s: &State) -> bool {
    LEAST.iter().all(|(kind, least)| s[*kind].len() >= *least)
}

/// Waits until both sides have begun and nothing changes any more, for five
/// seconds that lie within one minute, so that the CronJobs have started as
/// often.
async fn settled(a: &Cluster, b: &Cluster) -> (State, State) {
    let mut last = tokio::join!(a.state(), b.state());
    let mut since = chrono::Utc::now();
    for _ in 0..240 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let new = tokio::join!(a.state(), b.state());
        let now = chrono::Utc::now();
        let (is_same, has_begun) = (new == last, has_begun(&new.0) && has_begun(&new.1));
        if !is_same || !has_begun || now.timestamp() / 60 != since.timestamp() / 60 {
            since = now;
        }
        last = new;
        if (now - since).num_seconds() >= 5 {
            return last;
        }
    }
    for (who, cluster, state) in [("Kubernetes", a, &last.0), ("ours", b, &last.1)] {
        assert!(
            has_begun(state),
            "{who} has made too little to say anything{}",
            cluster.server.last_words()
        );
    }
    last
}

const KINDS: [&str; 13] = [
    "Deployment",
    "ReplicaSet",
    "DaemonSet",
    "StatefulSet",
    "ControllerRevision",
    "Job",
    "CronJob",
    "EndpointSlice",
    "PodDisruptionBudget",
    "Pod",
    "ResourceQuota",
    "ConfigMap",
    "ServiceAccount",
];

fn kube_yaml(doc: &str) -> Value {
    serde_yaml::from_str(doc).unwrap()
}

/// Takes out names that are drawn, times, uids and what they appear in.
fn plain(kind: &str, v: &mut Value) {
    // How often something was written differs from run to run; that the
    // controller has seen the last version does not.
    let generation = v["metadata"]["generation"].take();
    let seen = v["status"]["observedGeneration"].clone();
    if kind != "Pod" && !seen.is_null() {
        v["status"]["observedGeneration"] = json!(seen == generation);
        for c in v["status"]["conditions"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if !c["observedGeneration"].is_null() {
                c["observedGeneration"] = json!(c["observedGeneration"] == generation);
            }
        }
    }
    let m = &v["metadata"];
    let generated = m["generateName"].as_str().map(str::to_string);
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let name = s(&m["name"]);
    let mut swap: Vec<(String, String)> = Vec::new();
    for l in ["pod-template-hash", "controller-revision-hash"] {
        for at in [
            &m["labels"][l],
            &v["spec"]["template"]["metadata"]["labels"][l],
        ] {
            if let Some(h) = at.as_str() {
                let last = h.rsplit('-').next().unwrap().to_string();
                swap.push((last, "HASH".into()));
            }
        }
    }
    if kind == "ControllerRevision" {
        swap.push((name.rsplit('-').next().unwrap().to_string(), "HASH".into()));
    }
    for r in ["currentRevision", "updateRevision"] {
        if let Some(h) = v["status"][r].as_str() {
            swap.push((h.rsplit('-').next().unwrap().to_string(), "HASH".into()));
        }
    }
    if let Some(o) = m["ownerReferences"][0]["name"].as_str() {
        if m["ownerReferences"][0]["kind"] == "ReplicaSet" {
            swap.push((o.rsplit('-').next().unwrap().to_string(), "HASH".into()));
        }
        // The name of a Job of a CronJob ends in its time.
        let tail = o.rsplit('-').next().unwrap();
        if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
            swap.push((tail.to_string(), "TIME".into()));
        }
    }
    let tail = name.rsplit('-').next().unwrap();
    if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
        swap.push((tail.to_string(), "TIME".into()));
    }
    // Pods with a number have a prefix too, but their name is not drawn.
    if let Some(g) = generated.filter(|g| name.len() == g.len() + 5) {
        // Before the hash in it is replaced.
        swap.insert(0, (name, format!("{g}X")));
    }
    walk(v, &swap);
    if kind == "Pod" || kind == "EndpointSlice" {
        // Which node and which address a pod got is drawn too.
        let text = v.to_string();
        let mut text = text;
        for i in 0..3 {
            text = text.replace(&format!("node-{i}"), "node-N");
        }
        *v = serde_json::from_str(&text).unwrap();
    }
    if let Some(e) = v["endpoints"].as_array_mut() {
        e.sort_by_key(|e| e.to_string());
    }
    if kind == "ConfigMap" {
        for d in v["data"].as_object_mut().into_iter().flatten() {
            *d.1 = json!("PEM");
        }
    }
}

const TIMES: [&str; 14] = [
    "creationTimestamp",
    "deletionTimestamp",
    "lastTransitionTime",
    "lastUpdateTime",
    "startTime",
    "completionTime",
    "lastProbeTime",
    "lastScheduleTime",
    "lastSuccessfulTime",
    "uid",
    "resourceVersion",
    "startedAt",
    "finishedAt",
    "lastHeartbeatTime",
];

fn walk(v: &mut Value, swap: &[(String, String)]) {
    match v {
        Value::Object(m) => {
            m.remove("managedFields");
            // There or not, as the last change happened to be the end of a pod
            // or not; `running_controllers` looks at it.
            if let Some(notes) = m.get_mut("annotations").and_then(|a| a.as_object_mut()) {
                notes.remove("endpoints.kubernetes.io/last-change-trigger-time");
                if notes.is_empty() {
                    m.remove("annotations");
                }
            }
            for (k, v) in m.iter_mut() {
                if TIMES.contains(&k.as_str())
                    || k.ends_with("controller-uid")
                    || k.ends_with("cronjob-scheduled-timestamp")
                    || k == "podIP"
                    || k == "ip"
                {
                    *v = json!("*");
                } else if k == "addresses" {
                    *v = json!(["*"]);
                } else if k == "conditions" {
                    walk(v, swap);
                    if let Some(all) = v.as_array_mut() {
                        all.sort_by_key(|c| c["type"].to_string());
                    }
                } else {
                    walk(v, swap);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| walk(v, swap)),
        Value::String(s) => {
            for (from, to) in swap.iter().filter(|(f, _)| f.len() >= 4) {
                *s = s.replace(from, to);
            }
        }
        _ => {}
    }
}

async fn heartbeat(client: &kube::Client) {
    use k8s_openapi::api::coordination::v1::Lease;
    let nodes: Api<Node> = Api::all(client.clone());
    let leases: Api<Lease> = Api::namespaced(client.clone(), "kube-node-lease");
    for i in 0..3 {
        let name = format!("node-{i}");
        let now = k8s_openapi::jiff::Timestamp::now();
        let status = json!({"status": {
            "allocatable": {"cpu": "8", "memory": "16Gi", "pods": "110"},
            "capacity": {"cpu": "8", "memory": "16Gi", "pods": "110"},
            "conditions": [{"type": "Ready", "status": "True", "reason": "KubeletReady",
                "lastHeartbeatTime": now.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
                "lastTransitionTime": "2026-01-01T00:00:00Z"}]}});
        let _ = nodes
            .patch_status(&name, &PatchParams::default(), &Patch::Strategic(status))
            .await;
        let lease = json!({"apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
            "metadata": {"name": name}, "spec": {"holderIdentity": name, "leaseDurationSeconds": 40,
                "renewTime": now.strftime("%Y-%m-%dT%H:%M:%S.000000Z").to_string()}});
        let _ = leases
            .patch(
                &name,
                &PatchParams::apply("kubelets").force(),
                &Patch::Apply(lease),
            )
            .await;
    }
}

/// Starts the pods that have a node, ends those that end by themselves and
/// lets those go that are asked to.
async fn kubelets(client: kube::Client, stop: CancellationToken) {
    let pods: Api<Pod> = Api::all(client.clone());
    let mut ip = 1u32;
    let mut beat = tokio::time::Instant::now();
    while !stop.is_cancelled() {
        if beat.elapsed() > Duration::from_secs(8) {
            heartbeat(&client).await;
            beat = tokio::time::Instant::now();
        }
        let list = pods
            .list(&ListParams::default())
            .await
            .map(|l| l.items)
            .unwrap_or_default();
        for p in list {
            let (Some(name), Some(ns)) = (&p.metadata.name, &p.metadata.namespace) else {
                continue;
            };
            let api: Api<Pod> = Api::namespaced(client.clone(), ns);
            let node = p.spec.as_ref().and_then(|s| s.node_name.clone());
            let phase = p
                .status
                .as_ref()
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            let ends = p
                .metadata
                .labels
                .as_ref()
                .and_then(|l| l.get("ends").cloned())
                .unwrap_or_default();
            let ended = phase == "Succeeded" || phase == "Failed";
            if p.metadata.deletion_timestamp.is_some() {
                if p.metadata.deletion_grace_period_seconds != Some(0) {
                    let _ = api
                        .delete(name, &DeleteParams::default().grace_period(0))
                        .await;
                }
                continue;
            }
            if node.is_none()
                || ended
                || (phase == "Running" && (ends.is_empty() || ends == "never"))
            {
                continue;
            }
            let now = k8s_openapi::jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string();
            let ready = |yes: bool| {
                json!([{"type": "Ready", "status": if yes { "True" } else { "False" },
                "lastTransitionTime": now}])
            };
            let containers = &p.spec.as_ref().unwrap().containers;
            let status = if phase == "Running" {
                let code = match ends.as_str() {
                    "well" => 0,
                    _ if name.starts_with("judged") => 42,
                    _ => 1,
                };
                json!({"phase": if code == 0 { "Succeeded" } else { "Failed" }, "conditions": ready(false),
                    "containerStatuses": containers.iter().map(|c| json!({"name": c.name, "ready": false,
                        "restartCount": 0, "image": c.image, "imageID": "", "state": {"terminated": {
                            "exitCode": code, "startedAt": now, "finishedAt": now}}})).collect::<Vec<_>>()})
            } else {
                ip += 1;
                let ip = format!("10.1.{}.{}", ip / 250, ip % 250 + 1);
                json!({"phase": "Running", "startTime": now, "podIP": ip, "podIPs": [{"ip": ip}],
                    "conditions": ready(true),
                    "containerStatuses": containers.iter().map(|c| json!({"name": c.name, "ready": true,
                        "restartCount": 0, "image": c.image, "imageID": "", "state": {"running": {
                            "startedAt": now}}})).collect::<Vec<_>>()})
            };
            let r = api
                .patch_status(
                    name,
                    &PatchParams::default(),
                    &Patch::Strategic(json!({"status": status})),
                )
                .await;
            if let Err(e) = r {
                println!("kubelet, {name}: {e}");
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Every difference of the two, printed; the number of them.
fn compare(
    step: &str,
    theirs: &BTreeMap<String, Vec<String>>,
    ours: &BTreeMap<String, Vec<String>>,
) -> usize {
    let mut n = 0;
    let sizes: Vec<String> = theirs
        .iter()
        .map(|(k, a)| format!("{k} {}/{}", a.len(), ours[k].len()))
        .collect();
    println!("MEASURE {step}: {}", sizes.join(", "));
    if let Ok(dir) = std::env::var("CAVE_K8S_DUMP") {
        for (who, s) in [("theirs", theirs), ("ours", ours)] {
            std::fs::write(
                format!("{dir}/{step}-{who}.json"),
                serde_json::to_string_pretty(s).unwrap(),
            )
            .unwrap();
        }
    }
    for (kind, a) in theirs {
        let b = &ours[kind];
        let (mut only_a, mut only_b) = (Vec::new(), b.clone());
        for x in a {
            match only_b.iter().position(|y| y == x) {
                Some(i) => {
                    only_b.remove(i);
                }
                None => only_a.push(x.clone()),
            }
        }
        n += only_a.len().max(only_b.len());
        for (i, x) in only_a.iter().enumerate() {
            let name = |s: &str| {
                let v: Value = serde_json::from_str(s).unwrap_or_default();
                v["metadata"]["name"].as_str().unwrap_or("").to_string()
            };
            let near = only_b.iter().find(|y| name(y) == name(x)).or(only_b.get(i));
            println!("DIFF {step} {kind}");
            match near {
                Some(y) if kind != "Event" => {
                    let (x, y): (Value, Value) = (
                        serde_json::from_str(x).unwrap(),
                        serde_json::from_str(y).unwrap(),
                    );
                    println!("DIFF   {}", x["metadata"]["name"]);
                    differences("", &x, &y);
                }
                _ => println!("DIFF   only Kubernetes has {}", &x[..x.len().min(1500)]),
            }
        }
        if only_b.len() > only_a.len() || kind == "Event" {
            for y in &only_b {
                println!(
                    "DIFF {step} {kind} only ours has {}",
                    &y[..y.len().min(1500)]
                );
            }
        }
    }
    n
}

fn differences(at: &str, a: &Value, b: &Value) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                let null = Value::Null;
                differences(
                    &format!("{at}.{k}"),
                    x.get(k).unwrap_or(&null),
                    y.get(k).unwrap_or(&null),
                );
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (a, b)) in x.iter().zip(y).enumerate() {
                differences(&format!("{at}[{i}]"), a, b);
            }
        }
        _ if a != b => println!("DIFF   {at}: Kubernetes {a}, ours {b}"),
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_objects_as_kubernetes() {
    let Some(bin) = programs_for("the_same_objects_as_kubernetes") else {
        return;
    };
    let (theirs, ours) = tokio::join!(
        Cluster::start(bin.clone(), false),
        Cluster::start(bin, true)
    );
    let mut n = 0;
    // Both make their CronJobs in the same minute. One that is there when a
    // minute begins starts once more than one that is made just after that.
    let second = chrono::Utc::now().timestamp() as u64 % 60;
    if second > 40 {
        tokio::time::sleep(Duration::from_secs(61 - second)).await;
    }
    tokio::join!(theirs.apply(), ours.apply());
    let (a, b) = settled(&theirs, &ours).await;
    n += compare("applied", &a, &b);

    let image = |i: &str| json!({"spec": {"template": {"spec": {"containers": [{"name": "c", "image": i}]}}}});
    for c in [&theirs, &ours] {
        c.patch(
            "Deployment",
            "web",
            json!({"spec": {"replicas": 6, "template": {"metadata": {"annotations": {"v": "2"}}}}}),
        )
        .await;
        c.patch("Deployment", "whole", image("example.com/whole:2"))
            .await;
        c.patch("Deployment", "held", json!({"spec": {"paused": false}}))
            .await;
        c.patch("DaemonSet", "agent", image("example.com/agent:2"))
            .await;
        c.patch("DaemonSet", "manual", image("example.com/manual:2"))
            .await;
        c.patch("StatefulSet", "db", image("example.com/db:2"))
            .await;
        c.patch("StatefulSet", "queue", image("example.com/queue:2"))
            .await;
        c.patch("Job", "asleep", json!({"spec": {"suspend": false}}))
            .await;
    }
    let (a, b) = settled(&theirs, &ours).await;
    n += compare("changed", &a, &b);

    for c in [&theirs, &ours] {
        c.patch("Deployment", "whole", image("example.com/whole:1"))
            .await;
        c.patch("StatefulSet", "db", json!({"spec": {"replicas": 1}}))
            .await;
        for (kind, name, p) in [
            ("Deployment", "web", PropagationPolicy::Foreground),
            ("Deployment", "held", PropagationPolicy::Orphan),
            ("DaemonSet", "agent", PropagationPolicy::Background),
            ("Job", "once", PropagationPolicy::Background),
            ("CronJob", "minutely", PropagationPolicy::Background),
        ] {
            let dp = DeleteParams {
                propagation_policy: Some(p),
                ..Default::default()
            };
            api(&c.client, kind).delete(name, &dp).await.unwrap();
        }
    }
    let (a, b) = settled(&theirs, &ours).await;
    n += compare("deleted", &a, &b);
    if n > 0 {
        theirs.print_warnings("of Kubernetes").await;
        ours.print_warnings("of ours").await;
    }

    for c in [&theirs, &ours] {
        let all: Api<Namespace> = Api::all(c.client.clone());
        all.delete(NS, &DeleteParams::default()).await.unwrap();
        within(Duration::from_secs(60), "the namespace goes", || async {
            all.get_opt(NS).await.is_ok_and(|n| n.is_none())
        })
        .await;
    }
    assert_eq!(n, 0, "objects that differ, see above");
}
