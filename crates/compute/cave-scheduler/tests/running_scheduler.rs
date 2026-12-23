// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The scheduler as it runs, against an apiserver in memory.

mod common;

use cave_scheduler::run::{run, Scheduler, SchedulerConfig};
use common::fake::FakeServer;
use common::{eventually, within};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn node(name: &str, cpu: &str, extra: Value) -> Value {
    let mut n = json!({
        "metadata": {"name": name, "labels": {"kubernetes.io/hostname": name}},
        "status": {
            "allocatable": {"cpu": cpu, "memory": "8Gi", "pods": "110"},
            "capacity": {"cpu": cpu, "memory": "8Gi", "pods": "110"},
            "conditions": [{"type": "Ready", "status": "True"}],
        },
    });
    merge(&mut n, extra);
    n
}

fn pod(name: &str, cpu: &str, extra: Value) -> Value {
    let mut p = json!({
        "metadata": {"name": name, "labels": {"app": name}},
        "spec": {
            "schedulerName": "default-scheduler",
            "containers": [{"name": "c", "image": "example.com/c:1",
                "resources": {"requests": {"cpu": cpu, "memory": "64Mi"}}}],
        },
    });
    merge(&mut p, extra);
    p
}

fn merge(a: &mut Value, b: Value) {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge(a.entry(k).or_insert(Value::Null), v);
            }
        }
        (a, b) => *a = b,
    }
}

struct Running {
    server: FakeServer,
    stop: CancellationToken,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn start() -> Running {
    let server = FakeServer::start().await;
    let stop = CancellationToken::new();
    let config = SchedulerConfig {
        leader: None,
        ..Default::default()
    };
    tokio::spawn(run(server.client(), config, stop.clone()));
    Running { server, stop }
}

impl Running {
    fn node_of(&self, name: &str) -> Option<String> {
        let p = self.server.get("pods", "default", name)?;
        p["spec"]["nodeName"].as_str().map(Into::into)
    }

    async fn lands(&self, name: &str) -> String {
        eventually(&format!("{name} gets a node"), || async {
            self.node_of(name).is_some()
        })
        .await;
        self.node_of(name).unwrap()
    }

    fn condition(&self, name: &str) -> (String, String, String) {
        let p = self.server.get("pods", "default", name).unwrap_or_default();
        let c = p["status"]["conditions"]
            .as_array()
            .and_then(|c| c.iter().find(|c| c["type"] == "PodScheduled").cloned())
            .unwrap_or_default();
        let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
        (s("status"), s("reason"), s("message"))
    }

    async fn waits_with(&self, name: &str, message: &str) {
        within(Duration::from_secs(10), message, || async {
            let c = self.condition(name);
            if !c.2.is_empty() && c.2 != message {
                println!("now: {}", c.2);
            }
            c == ("False".into(), "Unschedulable".into(), message.into())
        })
        .await;
    }
}

#[tokio::test]
async fn a_pod_gets_a_node_a_condition_and_an_event() {
    let r = start().await;
    r.server.create("nodes", node("n1", "4", json!({})));
    r.server.create("pods", pod("a", "1", json!({})));
    assert_eq!(r.lands("a").await, "n1");
    assert_eq!(r.condition("a").0, "True");
    eventually("the event", || async {
        r.server.list("events").iter().any(|e| {
            e["reason"] == "Scheduled"
                && e["note"] == "Successfully assigned default/a to n1"
                && e["reportingController"] == "default-scheduler"
        })
    })
    .await;
    // Pods of other schedulers are not ours.
    r.server.create(
        "pods",
        pod("other", "1", json!({"spec": {"schedulerName": "x"}})),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.node_of("other"), None);
}

#[tokio::test]
async fn the_reasons_are_counted_and_a_change_that_helps_brings_the_pod_back() {
    let r = start().await;
    r.server.create("nodes", node("n1", "1", json!({})));
    r.server.create(
        "nodes",
        node(
            "n2",
            "4",
            json!({"spec": {"taints": [
        {"key": "gpu", "value": "yes", "effect": "NoSchedule"}]}}),
        ),
    );
    r.server.create(
        "nodes",
        node("n3", "4", json!({"spec": {"unschedulable": true}})),
    );
    r.server.create("pods", pod("a", "2", json!({})));
    r.waits_with("a", "0/3 nodes are available: 1 Insufficient cpu, 1 node(s) had untolerated taint(s), \
        1 node(s) were unschedulable. no new claims to deallocate, preemption: 0/3 nodes are available: \
        3 Preemption is not helpful for scheduling.")
        .await;
    eventually("the event", || async {
        r.server
            .list("events")
            .iter()
            .any(|e| e["reason"] == "FailedScheduling" && e["type"] == "Warning")
    })
    .await;
    // A label does not help, so nothing is tried.
    r.server.forget_seen();
    r.server.edit("nodes", "", "n1", |n| {
        n["metadata"]["labels"]["x"] = json!("y")
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.server.count("PATCH", "pods"), 0);
    // Taking the mark away does.
    r.server.edit("nodes", "", "n3", |n| {
        n["spec"]["unschedulable"] = json!(false)
    });
    assert_eq!(r.lands("a").await, "n3");
}

#[tokio::test]
async fn no_node_at_all() {
    let r = start().await;
    r.server.create("pods", pod("a", "1", json!({})));
    r.waits_with("a", "no nodes available to schedule pods")
        .await;
    r.server.create("nodes", node("n1", "4", json!({})));
    r.lands("a").await;
}

#[tokio::test]
async fn the_own_bindings_count_before_the_watch_brings_them() {
    let r = start().await;
    for i in 0..10 {
        r.server
            .create("nodes", node(&format!("n{i}"), "2", json!({})));
    }
    for i in 0..40 {
        r.server
            .create("pods", pod(&format!("p{i}"), "500m", json!({})));
    }
    for i in 0..40 {
        r.lands(&format!("p{i}")).await;
    }
    let mut per: BTreeMap<String, usize> = BTreeMap::new();
    for i in 0..40 {
        *per.entry(r.node_of(&format!("p{i}")).unwrap()).or_default() += 1;
    }
    assert!(
        per.values().all(|n| *n == 4),
        "each node is full and none too full: {per:?}"
    );
}

#[tokio::test]
async fn who_has_the_higher_priority_goes_first() {
    let r = start().await;
    for i in 0..4 {
        r.server.create(
            "pods",
            pod(
                &format!("low{i}"),
                "1",
                json!({"spec": {"priority": 1, "preemptionPolicy": "Never"}}),
            ),
        );
    }
    for i in 0..2 {
        r.server.create(
            "pods",
            pod(
                &format!("high{i}"),
                "1",
                json!({"spec": {"priority": 100, "preemptionPolicy": "Never"}}),
            ),
        );
    }
    tokio::time::sleep(Duration::from_millis(1200)).await;
    r.server.create("nodes", node("n1", "2", json!({})));
    r.lands("high0").await;
    r.lands("high1").await;
    assert!((0..4).all(|i| r.node_of(&format!("low{i}")).is_none()));
}

#[tokio::test]
async fn affinity_spread_ports_and_gates() {
    let r = start().await;
    let zone = |z: &str| json!({"metadata": {"labels": {"topology.kubernetes.io/zone": z}}});
    for (n, z) in [("a1", "a"), ("a2", "a"), ("b1", "b")] {
        r.server.create("nodes", node(n, "8", zone(z)));
    }
    let affinity = |kind: &str, key: &str| {
        json!({"spec": {"affinity": {kind: {"requiredDuringSchedulingIgnoredDuringExecution": [
            {"topologyKey": key, "labelSelector": {"matchLabels": {"app": "db"}}}]}}}})
    };
    r.server.create(
        "pods",
        pod(
            "db",
            "1",
            json!({"spec": {"nodeSelector": {"topology.kubernetes.io/zone": "b"}}}),
        ),
    );
    assert_eq!(r.lands("db").await, "b1");
    r.server.create(
        "pods",
        pod(
            "near",
            "1",
            affinity("podAffinity", "topology.kubernetes.io/zone"),
        ),
    );
    assert_eq!(r.lands("near").await, "b1");
    r.server.create(
        "pods",
        pod(
            "far",
            "1",
            affinity("podAntiAffinity", "topology.kubernetes.io/zone"),
        ),
    );
    assert!(r.lands("far").await.starts_with('a'));

    // An existing pod that wants nobody of a kind near it is respected too.
    let mut lonely = affinity("podAntiAffinity", "kubernetes.io/hostname");
    lonely["spec"]["affinity"]["podAntiAffinity"]
        ["requiredDuringSchedulingIgnoredDuringExecution"][0]["labelSelector"] =
        json!({"matchLabels": {"app": "noise"}});
    lonely["spec"]["nodeSelector"] = json!({"kubernetes.io/hostname": "a1"});
    r.server.create("pods", pod("lonely", "1", lonely));
    r.lands("lonely").await;
    r.server.create(
        "pods",
        pod(
            "noise",
            "1",
            json!({"spec": {"nodeSelector": {"kubernetes.io/hostname": "a1"}}}),
        ),
    );
    r.waits_with("noise", "0/3 nodes are available: 1 node(s) didn't satisfy existing pods anti-affinity rules, \
        2 node(s) didn't match Pod's node affinity/selector. no new claims to deallocate, preemption: \
        0/3 nodes are available: 1 No preemption victims found for incoming pod, 2 Preemption is not helpful for scheduling.")
        .await;

    let spread = json!({"metadata": {"labels": {"app": "s"}}, "spec": {"topologySpreadConstraints": [
        {"maxSkew": 1, "topologyKey": "topology.kubernetes.io/zone", "whenUnsatisfiable": "DoNotSchedule",
         "labelSelector": {"matchLabels": {"app": "s"}}}]}});
    let mut zones = BTreeMap::new();
    for i in 0..4 {
        r.server
            .create("pods", pod(&format!("s{i}"), "100m", spread.clone()));
        *zones
            .entry(r.lands(&format!("s{i}")).await[..1].to_string())
            .or_insert(0) += 1;
    }
    assert_eq!(zones, [("a".to_string(), 2), ("b".to_string(), 2)].into());

    let port = json!({"spec": {"containers": [{"name": "c", "ports": [{"containerPort": 80, "hostPort": 80}]}]}});
    let mut nodes: Vec<String> = Vec::new();
    for i in 0..3 {
        r.server
            .create("pods", pod(&format!("port{i}"), "1", port.clone()));
        nodes.push(r.lands(&format!("port{i}")).await);
    }
    nodes.sort();
    assert_eq!(nodes, ["a1", "a2", "b1"]);
    r.server.create("pods", pod("port3", "1", port));
    r.waits_with("port3", "0/3 nodes are available: 3 node(s) didn't have free ports for the requested pod ports. \
        no new claims to deallocate, preemption: 0/3 nodes are available: 3 No preemption victims found for incoming pod.").await;
    r.server.delete("pods", "default", "port1", None);
    let gone = r.server.get("pods", "default", "port1");
    assert!(gone.is_some(), "it has its grace period");
    r.server.edit("pods", "default", "port1", |p| {
        p["metadata"]["deletionGracePeriodSeconds"] = json!(0)
    });
    r.lands("port3").await;

    r.server.create(
        "pods",
        pod(
            "gated",
            "1",
            json!({"spec": {"schedulingGates": [{"name": "example.com/wait"}]}}),
        ),
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(r.node_of("gated"), None);
    r.server.edit("pods", "default", "gated", |p| {
        p["spec"]["schedulingGates"] = json!([])
    });
    r.lands("gated").await;
}

#[tokio::test]
async fn volumes_that_are_bound_say_where_the_pod_may_run() {
    let r = start().await;
    for n in ["n1", "n2"] {
        r.server.create("nodes", node(n, "8", json!({})));
    }
    let claim = json!({"spec": {"volumes": [{"name": "v", "persistentVolumeClaim": {"claimName": "data"}}]}});
    r.server.create("pods", pod("a", "1", claim.clone()));
    r.waits_with(
        "a",
        "0/2 nodes are available: persistentvolumeclaim \"data\" not found.",
    )
    .await;
    r.server.create("persistentvolumeclaims", json!({"metadata": {"name": "data"},
        "spec": {"accessModes": ["ReadWriteOnce"], "storageClassName": "", "resources": {"requests": {"storage": "1Gi"}}}}));
    r.waits_with(
        "a",
        "0/2 nodes are available: pod has unbound immediate PersistentVolumeClaims.",
    )
    .await;
    r.server.create(
        "persistentvolumes",
        json!({"metadata": {"name": "pv1"}, "spec": {
        "capacity": {"storage": "1Gi"}, "accessModes": ["ReadWriteOnce"],
        "nodeAffinity": {"required": {"nodeSelectorTerms": [{"matchExpressions": [
            {"key": "kubernetes.io/hostname", "operator": "In", "values": ["n2"]}]}]}}}}),
    );
    r.server
        .edit("persistentvolumeclaims", "default", "data", |c| {
            c["spec"]["volumeName"] = json!("pv1");
            c["metadata"]["annotations"] = json!({"pv.kubernetes.io/bind-completed": "yes"});
            c["status"] = json!({"phase": "Bound"});
        });
    assert_eq!(r.lands("a").await, "n2");
}

#[tokio::test]
async fn a_claim_that_waits_for_its_pod_is_given_the_node() {
    let r = start().await;
    r.server.create("nodes", node("n1", "8", json!({})));
    r.server.create(
        "storageclasses",
        json!({"metadata": {"name": "late"}, "provisioner": "example.com/disk",
        "volumeBindingMode": "WaitForFirstConsumer"}),
    );
    r.server.create("persistentvolumeclaims", json!({"metadata": {"name": "data"},
        "spec": {"accessModes": ["ReadWriteOnce"], "storageClassName": "late", "resources": {"requests": {"storage": "1Gi"}}}}));
    r.server.create(
        "pods",
        pod(
            "a",
            "1",
            json!({"spec": {"volumes": [
        {"name": "v", "persistentVolumeClaim": {"claimName": "data"}}]}}),
        ),
    );
    eventually("the node is written on the claim", || async {
        let c = r
            .server
            .get("persistentvolumeclaims", "default", "data")
            .unwrap();
        c["metadata"]["annotations"]["volume.kubernetes.io/selected-node"] == "n1"
    })
    .await;
    assert_eq!(r.node_of("a"), None, "the pod waits for its volume");
    r.server.create(
        "persistentvolumes",
        json!({"metadata": {"name": "pv1"}, "spec": {"capacity": {"storage": "1Gi"}}}),
    );
    r.server
        .edit("persistentvolumeclaims", "default", "data", |c| {
            c["spec"]["volumeName"] = json!("pv1");
            c["metadata"]["annotations"]["pv.kubernetes.io/bind-completed"] = json!("yes");
        });
    assert_eq!(r.lands("a").await, "n1");
}

#[tokio::test]
async fn a_pod_of_higher_priority_takes_the_place_of_a_lower_one() {
    let r = start().await;
    r.server.create("nodes", node("n1", "2", json!({})));
    r.server.create("nodes", node("n2", "2", json!({})));
    r.server
        .create("pods", pod("cheap", "2", json!({"spec": {"priority": 1}})));
    let n = r.lands("cheap").await;
    r.server
        .create("pods", pod("dear", "2", json!({"spec": {"priority": 5}})));
    r.lands("dear").await;
    r.server
        .create("pods", pod("big", "2", json!({"spec": {"priority": 10}})));
    eventually("the lower one is asked to go", || async {
        let p = r.server.get("pods", "default", "cheap").unwrap();
        !p["metadata"]["deletionTimestamp"].is_null()
            && p["status"]["conditions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["type"] == "DisruptionTarget" && c["reason"] == "PreemptionByScheduler")
    })
    .await;
    eventually("the node is noted", || async {
        r.server.get("pods", "default", "big").unwrap()["status"]["nominatedNodeName"] == json!(n)
    })
    .await;
    // The place is kept: a small one of lower priority does not slip in.
    r.server
        .create("pods", pod("small", "1", json!({"spec": {"priority": 0}})));
    r.server.edit("pods", "default", "cheap", |p| {
        p["metadata"]["deletionGracePeriodSeconds"] = json!(0)
    });
    assert_eq!(r.lands("big").await, n);
    assert_eq!(r.node_of("small"), None);
    let dear = r.server.get("pods", "default", "dear").unwrap();
    assert!(dear["metadata"]["deletionTimestamp"].is_null());
}

#[tokio::test]
async fn a_binding_that_is_refused_is_tried_again() {
    let r = start().await;
    let left = std::sync::Mutex::new(3);
    r.server.fail_when(move |s| {
        let mut n = left.lock().unwrap();
        (s.subresource == "binding" && *n > 0).then(|| {
            *n -= 1;
            [409, 429, 500][*n]
        })
    });
    r.server.create("nodes", node("n1", "1", json!({})));
    r.server.create("pods", pod("a", "1", json!({})));
    r.lands("a").await;
}

#[tokio::test]
async fn two_at_once_and_the_leader_goes() {
    let server = FakeServer::start().await;
    let config = || {
        let mut c = SchedulerConfig::default();
        let l = c.leader.as_mut().unwrap();
        l.lease_duration = Duration::from_secs(3);
        l.renew_deadline = Duration::from_secs(2);
        l.retry_period = Duration::from_millis(300);
        c
    };
    let (s1, s2) = (CancellationToken::new(), CancellationToken::new());
    let one = tokio::spawn(run(server.client_as("one"), config(), s1.clone()));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let two = tokio::spawn(run(server.client_as("two"), config(), s2.clone()));
    server.create("nodes", node("n1", "50", json!({})));
    for i in 0..20 {
        server.create("pods", pod(&format!("p{i}"), "1", json!({})));
        if i == 10 {
            // Ended without a word, as a process that is killed.
            one.abort();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    eventually("all have a node", || async {
        server
            .list("pods")
            .iter()
            .all(|p| !p["spec"]["nodeName"].is_null())
    })
    .await;
    let binds: Vec<_> = server
        .seen()
        .into_iter()
        .filter(|s| s.subresource == "binding")
        .collect();
    assert_eq!(binds.len(), 20, "no pod was bound twice");
    let first_two = binds.iter().position(|b| b.caller == "two").unwrap();
    assert!(binds[first_two..].iter().all(|b| b.caller == "two"));
    s2.cancel();
    two.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_pod_that_waits_for_its_volumes_holds_up_no_other() {
    let server = FakeServer::start().await;
    let stop = CancellationToken::new();
    let config = SchedulerConfig {
        leader: None,
        writes: 1,
        ..Default::default()
    };
    let running = tokio::spawn(run(server.client(), config, stop.clone()));
    let r = Running { server, stop };
    r.server.create("nodes", node("n1", "8", json!({})));
    r.server.create(
        "storageclasses",
        json!({"metadata": {"name": "late"}, "provisioner": "example.com/disk",
        "volumeBindingMode": "WaitForFirstConsumer"}),
    );
    r.server.create("persistentvolumeclaims", json!({"metadata": {"name": "data"},
        "spec": {"accessModes": ["ReadWriteOnce"], "storageClassName": "late", "resources": {"requests": {"storage": "1Gi"}}}}));
    r.server.create(
        "pods",
        pod(
            "waits",
            "1",
            json!({"spec": {"volumes": [
        {"name": "v", "persistentVolumeClaim": {"claimName": "data"}}]}}),
        ),
    );
    let claim = || {
        r.server
            .get("persistentvolumeclaims", "default", "data")
            .unwrap()
    };
    eventually("the node is written on the claim", || async {
        claim()["metadata"]["annotations"]["volume.kubernetes.io/selected-node"] == "n1"
    })
    .await;
    r.server.create("pods", pod("other", "1", json!({})));
    r.server.create("pods", pod("large", "100", json!({})));
    within(Duration::from_secs(5), "the others", || async {
        r.node_of("other").is_some() && r.condition("large").0 == "False"
    })
    .await;
    assert_eq!(r.node_of("waits"), None);

    // Nothing waits on after the end.
    r.stop.cancel();
    running.await.unwrap().unwrap();
    let left = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    let before = left();
    within(Duration::from_secs(5), "the wait ends", || async {
        println!("{} of {before}", left());
        left() <= 2
    })
    .await;
}

/// What the scheduler thinks of a node, without a server.
#[test]
fn scores_as_upstream_counts_them() {
    let s = Scheduler::offline();
    s.see_node(common::from(node("n1", "4", json!({}))));
    s.see_node(common::from(node("n2", "4", json!({}))));
    let mut on = pod("x", "2", json!({}));
    on["metadata"]["uid"] = json!("x");
    on["spec"]["nodeName"] = json!("n1");
    s.see_pod(common::from(on));
    let scores = s.scores(&common::from(pod("a", "1", json!({}))));
    // cpu 3 of 4 and memory 128Mi of 8Gi are used: (25 + 98) / 2 = 61;
    // balance before 1 - 0.246, after 1 - 0.367: 50 + (50 + 63 - 75) / 2 = 69.
    assert_eq!(scores["n1"]["NodeResourcesFit"], 61);
    assert_eq!(scores["n1"]["NodeResourcesBalancedAllocation"], 69);
    assert_eq!(scores["n2"]["NodeResourcesFit"], 87);
    assert_eq!(scores["n2"]["TaintToleration"], 300);
}

#[test]
fn a_pod_without_containers_has_scores_too() {
    let s = Scheduler::offline();
    let image = json!({"status": {"images": [{"names": ["example.com/c:1"], "sizeBytes": 900_000_000u64}]}});
    s.see_node(common::from(node("n1", "4", image)));
    let mut p = pod("a", "1", json!({}));
    p["spec"]["containers"] = json!([]);
    assert_eq!(s.scores(&common::from(p))["n1"]["ImageLocality"], 0);
}
