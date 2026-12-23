// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The same nodes and pods, one after the other, for kube-scheduler 1.36 and
//! for ours: every pod has to get the same node, or the same reasons why
//! there is none. The nodes differ in size, so that there are no ties, which
//! both resolve by chance.
//!
//! Needs `CAVE_K8S_BIN` (see `common/real.rs`) and is left out without it.

mod common;

use cave_scheduler::run::{run, SchedulerConfig};
use common::real::{programs_for, RealServer};
use common::{from, within};
use k8s_openapi::api::core::v1::{Namespace, Node, Pod, Service};
use kube::api::{Api, ListParams, Patch, PatchParams, PostParams};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const NS: &str = "shop";

/// Name, cpu, memory in Gi, zone, more.
fn nodes() -> Vec<Value> {
    let image = json!([{"names": ["example.com/large:1"], "sizeBytes": 900_000_000u64}]);
    [
        ("a1", "4", 16, "a", json!({})),
        ("a2", "8", 13, "a", json!({"status": {"images": image}})),
        ("b1", "6", 30, "b", json!({"metadata": {"labels": {"disk": "fast", "cores": "6"}}})),
        ("b2", "3", 7, "b", json!({"spec": {"taints": [{"key": "soft", "effect": "PreferNoSchedule"}]}})),
        ("c1", "16", 60, "c", json!({"spec": {"taints": [{"key": "gpu", "value": "yes", "effect": "NoSchedule"}]},
            "status": {"allocatable": {"example.com/gpu": "2"}, "capacity": {"example.com/gpu": "2"}}})),
        ("c2", "5", 11, "c", json!({"spec": {"unschedulable": true}})),
    ]
    .into_iter()
    .map(|(name, cpu, gi, zone, more)| {
        let list = json!({"cpu": cpu, "memory": format!("{gi}Gi"), "pods": "20"});
        let mut n = json!({"metadata": {"name": name, "labels": {"kubernetes.io/hostname": name,
            "topology.kubernetes.io/zone": zone}}, "status": {"allocatable": list, "capacity": list}});
        merge(&mut n, more);
        n
    })
    .collect()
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

fn pod(name: &str, cpu: &str, mem: &str, more: Value) -> Value {
    let mut p = json!({"metadata": {"name": name, "labels": {"app": name.split('-').next()}}, "spec": {
        "containers": [{"name": "c", "image": "example.com/c:1",
            "resources": {"requests": {"cpu": cpu, "memory": mem}}}]}});
    merge(&mut p, more);
    p
}

fn pods() -> Vec<Value> {
    let term = |app: &str, key: &str| json!({"topologyKey": key, "labelSelector": {"matchLabels": {"app": app}}});
    let (host, zone) = ("kubernetes.io/hostname", "topology.kubernetes.io/zone");
    let affinity =
        |kind: &str, how: &str, terms: Value| json!({"spec": {"affinity": {kind: {how: terms}}}});
    let hard = "requiredDuringSchedulingIgnoredDuringExecution";
    let soft = "preferredDuringSchedulingIgnoredDuringExecution";
    let spread = |app: &str, key: &str, skew: i32, how: &str| {
        json!({"spec": {"topologySpreadConstraints": [{"maxSkew": skew, "topologyKey": key,
            "whenUnsatisfiable": how, "labelSelector": {"matchLabels": {"app": app}}}]}})
    };
    let mut all = vec![
        pod("plain-1", "500m", "2Gi", json!({})),
        pod("plain-2", "1", "512Mi", json!({})),
        pod("plain-3", "250m", "4Gi", json!({})),
        json!({"metadata": {"name": "nothing", "labels": {"app": "nothing"}}, "spec": {
            "containers": [{"name": "c", "image": "example.com/c:1"}]}}),
        pod(
            "image",
            "100m",
            "128Mi",
            json!({"spec": {"containers": [{"name": "c",
            "image": "example.com/large:1", "resources": {"requests": {"cpu": "100m"}}}]}}),
        ),
        pod(
            "selected",
            "1",
            "1Gi",
            json!({"spec": {"nodeSelector": {"disk": "fast"}}}),
        ),
        pod(
            "cores",
            "1",
            "1Gi",
            affinity(
                "nodeAffinity",
                hard,
                json!({"nodeSelectorTerms": [
            {"matchExpressions": [{"key": "cores", "operator": "Gt", "values": ["4"]}]}]}),
            ),
        ),
        pod(
            "likes",
            "200m",
            "1Gi",
            affinity(
                "nodeAffinity",
                soft,
                json!([
            {"weight": 80, "preference": {"matchExpressions": [{"key": zone, "operator": "In", "values": ["a"]}]}},
            {"weight": 20, "preference": {"matchExpressions": [{"key": "disk", "operator": "Exists"}]}}]),
            ),
        ),
        pod(
            "gpu",
            "1",
            "1Gi",
            json!({"spec": {
            "tolerations": [{"key": "gpu", "operator": "Equal", "value": "yes", "effect": "NoSchedule"}],
            "containers": [{"name": "c", "image": "x", "resources": {
                "requests": {"example.com/gpu": "2"}, "limits": {"example.com/gpu": "2"}}}]}}),
        ),
        pod(
            "gpu-2",
            "1",
            "1Gi",
            json!({"spec": {"tolerations": [{"operator": "Exists"}],
            "containers": [{"name": "c", "image": "x", "resources": {
                "requests": {"example.com/gpu": "1"}, "limits": {"example.com/gpu": "1"}}}]}}),
        ),
        pod("huge", "100", "1Gi", json!({})),
        pod(
            "db-1",
            "500m",
            "2Gi",
            affinity("podAntiAffinity", hard, json!([term("db", zone)])),
        ),
        pod(
            "db-2",
            "500m",
            "2Gi",
            affinity("podAntiAffinity", hard, json!([term("db", zone)])),
        ),
        pod(
            "db-3",
            "500m",
            "2Gi",
            affinity("podAntiAffinity", hard, json!([term("db", zone)])),
        ),
        pod(
            "near",
            "100m",
            "256Mi",
            affinity("podAffinity", hard, json!([term("db", host)])),
        ),
        pod(
            "lonely",
            "100m",
            "256Mi",
            affinity("podAffinity", hard, json!([term("nobody", host)])),
        ),
        pod(
            "self",
            "100m",
            "256Mi",
            affinity("podAffinity", hard, json!([term("self", zone)])),
        ),
        pod(
            "beside",
            "100m",
            "256Mi",
            affinity(
                "podAffinity",
                soft,
                json!([
            {"weight": 100, "podAffinityTerm": term("self", host)}]),
            ),
        ),
        pod(
            "apart",
            "100m",
            "256Mi",
            affinity(
                "podAntiAffinity",
                soft,
                json!([
            {"weight": 60, "podAffinityTerm": term("self", zone)},
            {"weight": 10, "podAffinityTerm": term("plain", host)}]),
            ),
        ),
    ];
    for i in 1..=4 {
        all.push(pod(
            &format!("even-{i}"),
            "100m",
            "300Mi",
            spread("even", zone, 1, "DoNotSchedule"),
        ));
    }
    for i in 1..=3 {
        all.push(pod(
            &format!("loose-{i}"),
            "100m",
            "300Mi",
            spread("loose", host, 1, "ScheduleAnyway"),
        ));
    }
    // Those of a Service are spread without being asked to.
    for i in 1..=4 {
        all.push(pod(&format!("served-{i}"), "300m", "700Mi", json!({})));
    }
    for i in 1..=5 {
        all.push(pod(
            &format!("port-{i}"),
            "10m",
            "16Mi",
            json!({"spec": {"containers": [{"name": "c",
            "image": "x", "ports": [{"containerPort": 80, "hostPort": 8080}]}]}}),
        ));
    }
    all.extend([
        pod(
            "init",
            "100m",
            "64Mi",
            json!({"spec": {"initContainers": [
            {"name": "i", "image": "x", "resources": {"requests": {"cpu": "2", "memory": "5Gi"}}},
            {"name": "s", "image": "x", "restartPolicy": "Always",
             "resources": {"requests": {"cpu": "200m", "memory": "100Mi"}}}]}}),
        ),
        pod(
            "claim",
            "100m",
            "64Mi",
            json!({"spec": {"volumes": [
            {"name": "v", "persistentVolumeClaim": {"claimName": "none"}}]}}),
        ),
        pod(
            "gated",
            "100m",
            "64Mi",
            json!({"spec": {"schedulingGates": [{"name": "example.com/wait"}]}}),
        ),
        pod(
            "named",
            "100m",
            "64Mi",
            affinity(
                "nodeAffinity",
                hard,
                json!({"nodeSelectorTerms": [
            {"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["b2"]}]}]}),
            ),
        ),
        pod(
            "named-full",
            "50",
            "64Mi",
            affinity(
                "nodeAffinity",
                hard,
                json!({"nodeSelectorTerms": [
            {"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["b2"]}]}]}),
            ),
        ),
        // Now it gets tight, and then somebody more important comes.
        pod("fill-1", "2", "1Gi", json!({})),
        pod("fill-2", "3", "1Gi", json!({})),
        pod("fill-3", "2500m", "1Gi", json!({})),
        pod("fill-4", "2500m", "1Gi", json!({})),
        pod(
            "never",
            "5",
            "1Gi",
            json!({"spec": {"priorityClassName": "polite"}}),
        ),
        pod(
            "chief",
            "4",
            "1Gi",
            json!({"spec": {"priorityClassName": "chief"}}),
        ),
    ]);
    all
}

struct Side {
    server: RealServer,
    client: kube::Client,
}

impl Side {
    async fn prepare(&self) {
        let pp = PostParams::default();
        let ns: Namespace = from(json!({"metadata": {"name": NS}}));
        Api::all(self.client.clone())
            .create(&pp, &ns)
            .await
            .unwrap();
        for n in nodes() {
            let nodes: Api<Node> = Api::all(self.client.clone());
            let name = n["metadata"]["name"].as_str().unwrap();
            nodes.create(&pp, &from(n.clone())).await.unwrap();
            // The apiserver marks a new node as not ready.
            let spec = json!({"spec": {"taints": n["spec"]["taints"]}, "status": n["status"]});
            nodes
                .patch(name, &PatchParams::default(), &Patch::Merge(&spec))
                .await
                .unwrap();
            nodes
                .patch_status(name, &PatchParams::default(), &Patch::Merge(&spec))
                .await
                .unwrap();
        }
        use k8s_openapi::api::scheduling::v1::PriorityClass;
        let classes: Api<PriorityClass> = Api::all(self.client.clone());
        for (name, value, policy) in [
            ("chief", 1000, "PreemptLowerPriority"),
            ("polite", 500, "Never"),
        ] {
            let c = json!({"metadata": {"name": name}, "value": value, "preemptionPolicy": policy});
            classes.create(&pp, &from(c)).await.unwrap();
        }
        let s: Service = from(json!({"metadata": {"name": "served"},
            "spec": {"selector": {"app": "served"}, "ports": [{"port": 80}]}}));
        Api::namespaced(self.client.clone(), NS)
            .create(&pp, &s)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    fn pods(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), NS)
    }

    /// The node of the pod, or why it has none.
    async fn answer(&self, i: usize, p: &Value) -> String {
        let name = p["metadata"]["name"].as_str().unwrap();
        self.pods()
            .create(&PostParams::default(), &from(p.clone()))
            .await
            .unwrap();
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let p = self.pods().get(name).await.unwrap();
            if let Some(n) = p.spec.as_ref().and_then(|s| s.node_name.clone()) {
                // Its kubelet starts it: who runs longer counts more later on.
                let start = format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60);
                let status = json!({"status": {"phase": "Running", "startTime": start}});
                self.pods()
                    .patch_status(name, &PatchParams::default(), &Patch::Merge(status))
                    .await
                    .unwrap();
                return format!("on {n}");
            }
            let s = p.status.unwrap_or_default();
            let c = s
                .conditions
                .iter()
                .flatten()
                .find(|c| c.type_ == "PodScheduled")
                .cloned();
            if let Some(c) = c.filter(|c| c.message.is_some()) {
                let kept = s
                    .nominated_node_name
                    .map(|n| format!(" kept: {n}"))
                    .unwrap_or_default();
                return format!(
                    "{} {}{kept}",
                    c.reason.unwrap_or_default(),
                    c.message.unwrap()
                );
            }
            assert!(tokio::time::Instant::now() < end, "no answer for {name}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn somebody_goes(&self) -> Vec<String> {
        within(Duration::from_secs(10), "somebody goes", || async {
            !self.going().await.is_empty()
        })
        .await;
        // They are asked one after the other.
        loop {
            let some = self.going().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            if self.going().await == some {
                return some;
            }
        }
    }

    /// The pods that are asked to go.
    async fn going(&self) -> Vec<String> {
        let all = self
            .pods()
            .list(&ListParams::default())
            .await
            .unwrap()
            .items;
        let mut n: Vec<String> = all
            .into_iter()
            .filter(|p| p.metadata.deletion_timestamp.is_some())
            .filter_map(|p| p.metadata.name)
            .collect();
        n.sort();
        n
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_node_for_every_pod() {
    let Some(bin) = programs_for("the_same_node_for_every_pod") else {
        return;
    };
    let (mut a, b) = tokio::join!(RealServer::start(bin.clone()), RealServer::start(bin));
    let conf = a.path("sched.conf");
    a.spawn(
        "kube-scheduler",
        &[
            "--kubeconfig",
            &conf,
            "--leader-elect=false",
            "--secure-port",
            "0",
        ],
    );
    let stop = CancellationToken::new();
    let _end = stop.clone().drop_guard();
    // With the rights of `system:kube-scheduler`, no more.
    tokio::spawn(run(b.client_of("sched"), SchedulerConfig::default(), stop));
    let a = Side {
        client: a.client(),
        server: a,
    };
    let b = Side {
        client: b.client(),
        server: b,
    };
    tokio::join!(a.prepare(), b.prepare());
    let mut wrong = 0;
    let all = pods();
    for (i, p) in all.iter().enumerate() {
        let (theirs, ours) = tokio::join!(a.answer(i, p), b.answer(i, p));
        let name = p["metadata"]["name"].as_str().unwrap();
        // When a pod is turned down before any node is looked at, upstream
        // adds the "not found" of a plugin that has nothing to say about it.
        let theirs = theirs
            .strip_suffix(". not found")
            .map(|t| format!("{t}."))
            .unwrap_or(theirs);
        if theirs == ours {
            println!("SAME {name}: {ours}");
        } else {
            wrong += 1;
            println!("DIFF {name}\n  Kubernetes: {theirs}\n  ours:       {ours}");
        }
    }
    let (theirs, ours) = tokio::join!(a.somebody_goes(), b.somebody_goes());
    println!("asked to go: {theirs:?} and {ours:?}");
    let events = b.server.log("kube-apiserver").matches("forbidden").count();
    assert_eq!(theirs, ours);
    assert_eq!(wrong, 0, "of {} pods", all.len());
    assert_eq!(events, 0);
}
