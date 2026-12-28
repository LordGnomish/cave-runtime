// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The object of this node: that it is there, what it has and how it is, and
//! its lease (`pkg/kubelet/kubelet_node_status.go`,
//! `component-helpers/apimachinery/lease/controller.go`).

use super::cluster::{in_time, is_code};
use super::measure::{self, Disk, Memory};
use super::pods::Pods;
use super::status::time;
use chrono::{DateTime, Utc};
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::Node;
use kube::api::{Api, ApiResource, DynamicObject, Patch, PatchParams, PostParams};
use kube::Client;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const LEASES: &str = "kube-node-lease";
/// A status that did not change is written this often.
const REPORT: chrono::Duration = chrono::Duration::minutes(5);
/// As many images are named.
const IMAGES: usize = 50;

/// What the conditions of the node follow from.
#[derive(Debug, Clone)]
pub struct Health {
    /// Why no container can run.
    pub runtime: Result<(), String>,
    /// Why pods have no network.
    pub network: Result<(), String>,
    pub memory: Memory,
    /// The disks of the pods and of the images.
    pub disks: Vec<Disk>,
    /// Processes that are there, and that can be.
    pub processes: (u64, u64),
}

/// The conditions, with the thresholds at which the kubelet begins to evict:
/// 100 MiB of memory, 10 % of a disk, 5 % of its inodes, 10 % of the process
/// numbers.
pub fn conditions(health: &Health, now: DateTime<Utc>) -> Value {
    let make = |kind: &str, is: bool, reason: &str, message: &str| {
        json!({
            "type": kind,
            "status": if is { "True" } else { "False" },
            "reason": reason,
            "message": message,
            "lastHeartbeatTime": time(now),
            "lastTransitionTime": time(now),
        })
    };
    let choose = |kind: &str, is: bool, bad: (&str, &str), good: (&str, &str)| {
        let (reason, message) = if is { bad } else { good };
        make(kind, is, reason, message)
    };
    let memory = health.memory.available < 100 << 20;
    let disk = health.disks.iter().any(|disk| {
        let space = u128::from(disk.available) * 10 < u128::from(disk.size);
        // Some file systems have no fixed number of them.
        space || (disk.inodes > 0 && disk.inodes_free * 20 < disk.inodes)
    });
    let (there, most) = health.processes;
    let processes = most.saturating_sub(there) < most / 10;
    let mut all = vec![
        choose(
            "MemoryPressure",
            memory,
            (
                "KubeletHasInsufficientMemory",
                "kubelet has insufficient memory available",
            ),
            (
                "KubeletHasSufficientMemory",
                "kubelet has sufficient memory available",
            ),
        ),
        choose(
            "DiskPressure",
            disk,
            ("KubeletHasDiskPressure", "kubelet has disk pressure"),
            ("KubeletHasNoDiskPressure", "kubelet has no disk pressure"),
        ),
        choose(
            "PIDPressure",
            processes,
            (
                "KubeletHasInsufficientPID",
                "kubelet has insufficient PID available",
            ),
            (
                "KubeletHasSufficientPID",
                "kubelet has sufficient PID available",
            ),
        ),
    ];
    all.push(match &health.network {
        Ok(()) => make(
            "NetworkUnavailable",
            false,
            "PodNetwork",
            "pods get an address",
        ),
        Err(why) => make("NetworkUnavailable", true, "NoPodNetwork", why),
    });
    all.push(match &health.runtime {
        Ok(()) => make(
            "Ready",
            true,
            "KubeletReady",
            "kubelet is posting ready status",
        ),
        Err(why) => {
            let why = format!("container runtime is down: {why}");
            make("Ready", false, "KubeletNotReady", &why)
        }
    });
    Value::Array(all)
}

/// Keeps the object and the lease of this node.
pub struct NodeObject {
    client: Client,
    pods: Arc<Pods>,
    /// Why the pods of before are not found yet.
    recovering: tokio::sync::watch::Receiver<Option<String>>,
    port: Option<u16>,
}

fn failed(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl NodeObject {
    pub fn new(
        client: Client,
        pods: Arc<Pods>,
        recovering: tokio::sync::watch::Receiver<Option<String>>,
        port: Option<u16>,
    ) -> Self {
        Self {
            client,
            pods,
            recovering,
            port,
        }
    }

    fn name(&self) -> &str {
        &self.pods.shared().parts.config.node_name
    }

    fn nodes(&self) -> Api<DynamicObject> {
        Api::all_with(self.client.clone(), &ApiResource::erase::<Node>(&()))
    }

    async fn health(&self) -> (Health, String) {
        let parts = &self.pods.shared().parts;
        let version = parts.runtime.check().await;
        let recovering = self.recovering.borrow().clone();
        let config = &parts.config;
        let disks = [&config.root, &config.engine.root];
        let health = Health {
            runtime: match (&version, recovering) {
                (Err(why), _) => Err(why.clone()),
                (_, Some(why)) => Err(why),
                _ => Ok(()),
            },
            network: parts.network.check().await,
            memory: measure::memory(),
            disks: disks
                .into_iter()
                .filter_map(|path| measure::disk(path))
                .collect(),
            processes: measure::processes(),
        };
        (health, version.unwrap_or_default())
    }

    async fn status(&self) -> Value {
        let parts = &self.pods.shared().parts;
        let config = &parts.config;
        let (health, version) = self.health().await;
        let mut info = measure::node_info();
        info["containerRuntimeVersion"] = json!(version);
        let amounts = |amounts: &super::compute::Amounts| -> Value {
            let amounts = amounts.iter().map(|(name, amount)| {
                let text = match name.as_str() {
                    "cpu" if amount % 1000 == 0 => (amount / 1000).to_string(),
                    "cpu" => format!("{amount}m"),
                    "memory" | "ephemeral-storage" => format!("{}Ki", amount / 1024),
                    _ => amount.to_string(),
                };
                (name.clone(), json!(text))
            });
            Value::Object(amounts.collect())
        };
        let host = measure::host_name();
        let ips = self.pods.shared().addresses.get();
        let mut addresses: Vec<Value> = ips
            .iter()
            .map(|ip| json!({"type": "InternalIP", "address": ip.to_string()}))
            .collect();
        addresses.push(json!({"type": "Hostname", "address": host}));
        let mut images = parts.images.list();
        images.sort_by_key(|known| std::cmp::Reverse(known.image.size_bytes));
        let images = images.into_iter().take(IMAGES).map(
            |known| json!({"names": [known.image.reference], "sizeBytes": known.image.size_bytes}),
        );
        let conditions = conditions(&health, parts.clock.now());
        self.pods.shared().show_conditions(conditions.clone());
        json!({
            "capacity": amounts(&config.capacity),
            "allocatable": amounts(&config.allocatable()),
            "addresses": addresses,
            "nodeInfo": info,
            "images": images.collect::<Vec<_>>(),
            "conditions": conditions,
            "daemonEndpoints": {"kubeletEndpoint": {"Port": self.port.unwrap_or(0)}},
        })
    }

    fn labels(&self) -> Value {
        let config = &self.pods.shared().parts.config;
        let architecture = measure::architecture();
        let mut labels = json!({
            "kubernetes.io/hostname": config.node_name,
            "kubernetes.io/os": "linux",
            "kubernetes.io/arch": architecture,
            "beta.kubernetes.io/os": "linux",
            "beta.kubernetes.io/arch": architecture,
        });
        for (name, value) in &config.labels {
            labels[name] = json!(value);
        }
        labels
    }

    /// Make the object if there is none, and bring its labels up to date.
    /// What others wrote stays.
    async fn register(&self) -> Result<(), String> {
        let (nodes, name) = (self.nodes(), self.name());
        let labels = self.labels();
        let there = in_time(nodes.get_opt(name)).await?.map_err(failed)?;
        let Some(there) = there else {
            let node = json!({
                "apiVersion": "v1", "kind": "Node",
                "metadata": {"name": name, "labels": labels},
            });
            let node: DynamicObject = serde_json::from_value(node).map_err(failed)?;
            let made = in_time(nodes.create(&PostParams::default(), &node)).await?;
            return match made {
                Err(e) if !is_code(&e, 409) => Err(failed(e)),
                _ => Ok(()),
            };
        };
        let now = there.metadata.labels.unwrap_or_default();
        let wanted = labels.as_object().into_iter().flatten();
        let is_same = |(name, value): (&String, &Value)| now.get(name) == value_text(value);
        if wanted.clone().all(is_same) {
            return Ok(());
        }
        let patch = json!({"metadata": {"labels": labels}});
        let params = PatchParams::default();
        let done = in_time(nodes.patch(name, &params, &Patch::Merge(&patch))).await?;
        done.map(drop).map_err(failed)
    }

    /// Write the status. Conditions of others stay as they are.
    async fn report(&self, ours: &Value) -> Result<(), String> {
        let (nodes, name) = (self.nodes(), self.name());
        for _ in 0..5 {
            let live = in_time(nodes.get_opt(name)).await?.map_err(failed)?;
            let live = live.ok_or("the object of this node is gone")?;
            let live = serde_json::to_value(live).map_err(failed)?;
            let mut status = ours.clone();
            status["conditions"] = merged(&live["status"]["conditions"], &ours["conditions"]);
            let version = &live["metadata"]["resourceVersion"];
            let patch = json!({"metadata": {"resourceVersion": version}, "status": status});
            let params = PatchParams::default();
            let patch = Patch::Merge(&patch);
            match in_time(nodes.patch_status(name, &params, &patch)).await? {
                Ok(_) => return Ok(()),
                Err(e) if is_code(&e, 409) => {}
                Err(e) => return Err(failed(e)),
            }
        }
        Err("others write to the object of this node all the time".into())
    }

    /// Keep the object up to date until somebody ends this.
    pub async fn keep(&self) {
        let parts = &self.pods.shared().parts;
        let mut last: Option<(Value, DateTime<Utc>)> = None;
        let mut is_registered = false;
        let mut recovering = self.recovering.clone();
        loop {
            let status = self.status().await;
            let now = parts.clock.now();
            let is_due = last
                .as_ref()
                .is_none_or(|(last, at)| untimed(last) != untimed(&status) || now - *at >= REPORT);
            let mut done = Ok(());
            // Somebody may have deleted it since.
            if is_registered && !is_due {
                let there = in_time(self.nodes().get_metadata_opt(self.name())).await;
                is_registered = !matches!(there, Ok(Ok(None)));
            }
            let was_gone = !is_registered;
            if was_gone {
                done = self.register().await;
                is_registered = done.is_ok();
            }
            if is_registered && (is_due || was_gone) {
                done = self.report(&status).await;
                match &done {
                    Ok(()) => last = Some((status, now)),
                    // Perhaps somebody deleted it.
                    Err(_) => is_registered = false,
                }
            }
            if let Err(why) = done {
                tracing::warn!("the object of this node is not up to date: {why}");
            }
            tokio::select! {
                () = tokio::time::sleep(parts.config.node_status_period) => {}
                Ok(()) = recovering.changed() => {}
            }
        }
    }

    /// Renew the lease until somebody ends this.
    pub async fn keep_lease(&self) {
        let seconds = self.pods.shared().parts.config.lease_seconds.max(4);
        let period = Duration::from_secs(seconds as u64) / 4;
        // At the start the node itself is not there yet, so it begins short.
        let first = Duration::from_secs(1);
        let (mut pause, mut said) = (first, String::new());
        loop {
            match self.renew(seconds).await {
                Ok(()) => {
                    (pause, said) = (first, String::new());
                    tokio::time::sleep(period).await;
                }
                Err(why) => {
                    if why != said {
                        tracing::warn!("the lease of this node is not renewed: {why}");
                        said = why;
                    }
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(period);
                }
            }
        }
    }

    async fn renew(&self, seconds: i32) -> Result<(), String> {
        let leases: Api<Lease> = Api::namespaced(self.client.clone(), LEASES);
        let name = self.name();
        let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let spec = json!({
            "holderIdentity": name,
            "leaseDurationSeconds": seconds,
            "renewTime": now,
        });
        let patch = json!({"spec": spec});
        let params = PatchParams::default();
        let done = in_time(leases.patch(name, &params, &Patch::Merge(&patch))).await?;
        match done {
            Ok(_) => return Ok(()),
            Err(e) if !is_code(&e, 404) => return Err(failed(e)),
            Err(_) => {}
        }
        let node = in_time(self.nodes().get_opt(name)).await?.map_err(failed)?;
        let uid = node.and_then(|node| node.metadata.uid);
        let uid = uid.ok_or("this node has no object yet")?;
        let lease = json!({
            "metadata": {
                "name": name,
                // It goes with the node.
                "ownerReferences": [
                    {"apiVersion": "v1", "kind": "Node", "name": name, "uid": uid}
                ]
            },
            "spec": spec
        });
        let lease: Lease = serde_json::from_value(lease).map_err(failed)?;
        let made = in_time(leases.create(&PostParams::default(), &lease)).await?;
        made.map(drop).map_err(failed)
    }
}

fn value_text(value: &Value) -> Option<&String> {
    match value {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// A status without the times that are no change.
fn untimed(status: &Value) -> Value {
    let mut status = status.clone();
    for condition in status["conditions"].as_array_mut().into_iter().flatten() {
        condition["lastHeartbeatTime"] = Value::Null;
        condition["lastTransitionTime"] = Value::Null;
    }
    status
}

/// Our conditions among those of others.
fn merged(there: &Value, ours: &Value) -> Value {
    let mut all = there.as_array().cloned().unwrap_or_default();
    for condition in ours.as_array().into_iter().flatten() {
        let mut condition = condition.clone();
        match all.iter_mut().find(|c| c["type"] == condition["type"]) {
            Some(old) => {
                if old["status"] == condition["status"] && !old["lastTransitionTime"].is_null() {
                    condition["lastTransitionTime"] = old["lastTransitionTime"].clone();
                }
                *old = condition;
            }
            None => all.push(condition),
        }
    }
    Value::Array(all)
}
