// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A thousand pods on fifty nodes that exist only as objects: how long the
//! scheduler and the controllers take, and with how many requests.

#[path = "../../cave-scheduler/tests/common/mod.rs"]
mod common;

use cave_controller_manager::run::{ControllerManagerConfig, role_bindings};
use cave_scheduler::client::gate::{WriteGate, gated};
use cave_scheduler::run::SchedulerConfig;
use common::fake::FakeServer;
use common::from;
use common::real::{RealServer, programs_for};
use futures::StreamExt;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Node, Pod};
use kube::Client;
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams, PostParams};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const PODS: usize = 1000;
const NODES: usize = 50;

async fn measure(what: &str, admin: Client, kcm: Client, sched: Client) {
    let nodes: Api<Node> = Api::all(admin.clone());
    for i in 0..NODES {
        let name = format!("n{i}");
        let list = json!({"cpu": "8", "memory": "32Gi", "pods": "110"});
        let n = json!({"metadata": {"name": name, "labels": {"kubernetes.io/hostname": name}},
            "status": {"allocatable": list, "capacity": list,
                "conditions": [{"type": "Ready", "status": "True"}]}});
        nodes
            .create(&PostParams::default(), &from(n.clone()))
            .await
            .unwrap();
        nodes
            .patch_status(&name, &PatchParams::default(), &Patch::Merge(&n))
            .await
            .unwrap();
    }
    let stop = CancellationToken::new();
    let _end = stop.clone().drop_guard();
    let (g1, g2) = (WriteGate::open(), WriteGate::open());
    let c = ControllerManagerConfig {
        leader: None,
        // The nodes report once and never again. On a slow computer they would
        // count as silent, and their pods as not ready.
        node_grace: Duration::from_secs(600),
        ..Default::default()
    };
    tokio::spawn(cave_controller_manager::run::run(
        gated(kcm, g1.clone()),
        c,
        stop.clone(),
    ));
    let c = SchedulerConfig {
        leader: None,
        ..Default::default()
    };
    tokio::spawn(cave_scheduler::run::run(
        gated(sched, g2.clone()),
        c,
        stop.clone(),
    ));
    tokio::time::sleep(Duration::from_secs(2)).await;

    let api: Api<Deployment> = Api::namespaced(admin.clone(), "default");
    let pods: Api<Pod> = Api::namespaced(admin.clone(), "default");
    let labels = json!({"app": "many"});
    let d = json!({"metadata": {"name": "many"}, "spec": {"replicas": PODS,
        "selector": {"matchLabels": labels}, "template": {"metadata": {"labels": labels}, "spec": {
            "terminationGracePeriodSeconds": 0,
            "containers": [{"name": "c", "image": "example.com/c:1",
                "resources": {"requests": {"cpu": "100m", "memory": "64Mi"}}}]}}}});
    let start = Instant::now();
    api.create(&PostParams::default(), &from(d)).await.unwrap();
    let limit = Duration::from_secs(120);
    let mut placed = None;
    let mut running = std::collections::HashSet::new();
    loop {
        let all = pods.list(&ListParams::default()).await.unwrap().items;
        let on: Vec<&Pod> = all
            .iter()
            .filter(|p| p.spec.as_ref().unwrap().node_name.is_some())
            .collect();
        if on.len() == PODS && placed.is_none() {
            placed = Some(start.elapsed());
            let mut per: BTreeMap<&str, usize> = BTreeMap::new();
            for p in &on {
                *per.entry(p.spec.as_ref().unwrap().node_name.as_deref().unwrap())
                    .or_default() += 1;
            }
            let (least, most) = (per.values().min().unwrap(), per.values().max().unwrap());
            assert!(
                per.len() == NODES && most - least <= 4,
                "from {least} to {most} on a node"
            );
        }
        // The kubelets.
        let new: Vec<String> = on
            .iter()
            .filter_map(|p| p.metadata.name.clone())
            .filter(|n| !running.contains(n))
            .collect();
        futures::stream::iter(new.clone())
            .for_each_concurrent(32, |n| {
                let pods = pods.clone();
                async move {
                    let s = json!({"status": {"phase": "Running", "conditions": [
                        {"type": "Ready", "status": "True", "lastTransitionTime": "2026-01-01T00:00:00Z"}]}});
                    pods.patch_status(&n, &PatchParams::default(), &Patch::Strategic(s)).await.unwrap();
                }
            })
            .await;
        running.extend(new);
        let s = api.get("many").await.unwrap().status.unwrap_or_default();
        if s.available_replicas == Some(PODS as i32) {
            break;
        }
        assert!(
            start.elapsed() < limit,
            "{} of {PODS} have a node",
            on.len()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ready = start.elapsed();
    let up = (g1.counts(), g2.counts());

    let start = Instant::now();
    api.delete("many", &DeleteParams::default()).await.unwrap();
    while !pods
        .list(&ListParams::default())
        .await
        .unwrap()
        .items
        .is_empty()
    {
        assert!(start.elapsed() < limit);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!(
        "MEASURE {what}: {PODS} pods on {NODES} nodes: placed after {:.1?}, all available after {ready:.1?}, \
         gone after {:.1?}",
        placed.unwrap(),
        start.elapsed()
    );
    for (who, c) in [("controllers", &up.0), ("scheduler", &up.1)] {
        let sum: u64 = c.values().sum();
        let mut top: Vec<_> = c.iter().filter(|(_, n)| **n > 5).collect();
        top.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let top: Vec<String> = top.iter().map(|(k, n)| format!("{k} {n}")).collect();
        println!(
            "MEASURE   {who}: {sum} requests until all were available: {}",
            top.join(", ")
        );
    }
    assert_eq!(up.0["POST pods"], PODS as u64, "no pod was created twice");
    assert_eq!(
        up.1["POST pods/binding"], PODS as u64,
        "no pod was bound twice"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thousand_pods_on_the_server_in_memory() {
    let s = FakeServer::start().await;
    measure("in memory", s.client(), s.client(), s.client()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thousand_pods_on_the_apiserver_of_kubernetes() {
    let Some(bin) = programs_for("a_thousand_pods_on_the_apiserver_of_kubernetes") else {
        return;
    };
    let s = RealServer::start(bin).await;
    for b in role_bindings("system:kube-controller-manager") {
        let api = Api::all(s.client());
        common::eventually("the roles are there", || async {
            api.create(&PostParams::default(), &b).await.is_ok()
        })
        .await;
    }
    measure(
        "kube-apiserver 1.38",
        s.client(),
        s.client_of("kcm"),
        s.client_of("sched"),
    )
    .await;
}
