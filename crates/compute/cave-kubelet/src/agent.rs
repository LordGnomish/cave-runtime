// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `/api/kubelet` knows of the node this program runs on.
//!
//! The kubelet itself is in `node`. It takes its pods from the apiserver and
//! says there how they are; this only shows what it knows. The program gives
//! the same state to the routes and to `NodeConfig::shown`.

use crate::models::*;
use chrono::Utc;

/// The node of this program.
pub struct KubeletState {
    pub node_name: String,
    #[cfg(target_os = "linux")]
    kubelet: std::sync::RwLock<Option<std::sync::Arc<crate::node::pods::Pods>>>,
}

impl KubeletState {
    pub fn new(node_name: &str) -> Self {
        Self {
            node_name: node_name.to_string(),
            #[cfg(target_os = "linux")]
            kubelet: Default::default(),
        }
    }

    /// These are the pods of the kubelet that runs in this program; `None`
    /// when it has ended.
    #[cfg(target_os = "linux")]
    pub(crate) fn show(&self, pods: Option<std::sync::Arc<crate::node::pods::Pods>>) {
        *self.kubelet.write().unwrap_or_else(|p| p.into_inner()) = pods;
    }

    #[cfg(target_os = "linux")]
    fn kubelet(&self) -> Option<std::sync::Arc<crate::node::pods::Pods>> {
        let kubelet = self.kubelet.read().unwrap_or_else(|p| p.into_inner());
        kubelet.clone()
    }

    /// The pods of this node.
    pub fn pods(&self) -> Vec<ManagedPod> {
        #[cfg(target_os = "linux")]
        if let Some(pods) = self.kubelet() {
            return pods.views().iter().map(managed).collect();
        }
        vec![]
    }
}

impl Default for KubeletState {
    fn default() -> Self {
        let hostname = std::env::var("CAVE_NODE_NAME").unwrap_or_else(|_| "cave-node".into());
        Self::new(&hostname)
    }
}

/// What the kubelet knows of a pod, in the format of this route.
#[cfg(target_os = "linux")]
fn managed(view: &crate::node::pods::View) -> ManagedPod {
    use crate::node::state::InstanceState;
    let meta = &view.pod.metadata;
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let spec = view.pod.spec.as_ref();
    let init = spec.iter().flat_map(|s| s.init_containers.iter().flatten());
    let all = init.chain(spec.iter().flat_map(|s| &s.containers));
    let containers = all.map(|container| {
        let known = view.state.get(&container.name);
        let current = known.and_then(|known| known.current());
        ManagedContainer {
            name: container.name.clone(),
            image: text(&container.image),
            container_id: current.map(|instance| instance.id),
            state: match current.map(|instance| &instance.state) {
                Some(InstanceState::Running { since }) => {
                    ContainerState::Running { started_at: *since }
                }
                Some(InstanceState::Ended(end)) => ContainerState::Terminated {
                    exit_code: end.exit_code,
                    reason: end.reason.clone(),
                    finished_at: end.finished_at,
                },
                Some(InstanceState::Created) | None => {
                    let waiting = known.and_then(|known| known.waiting.as_ref());
                    let reason = waiting.map_or("ContainerCreating", |w| &w.reason);
                    ContainerState::Waiting {
                        reason: reason.into(),
                    }
                }
            },
            restart_count: current.map_or(0, |instance| instance.attempt),
            ready: known.is_some_and(|known| known.is_running() && known.ready),
        }
    });
    let started = view.state.started_at;
    ManagedPod {
        uid: text(&meta.uid).parse().unwrap_or_default(),
        name: text(&meta.name),
        namespace: text(&meta.namespace),
        containers: containers.collect(),
        status: match view.status["phase"].as_str() {
            Some("Pending") => PodPhase::Pending,
            Some("Running") => PodPhase::Running,
            Some("Succeeded") => PodPhase::Succeeded,
            Some("Failed") => PodPhase::Failed,
            _ => PodPhase::Unknown,
        },
        assigned_at: started.unwrap_or_else(Utc::now),
        started_at: started,
        node_name: spec.and_then(|s| s.node_name.clone()).unwrap_or_default(),
    }
}

/// What this computer has, measured, and whether pods can run on it.
pub fn node_status(state: &KubeletState) -> NodeStatusReport {
    let measured = measured();
    let mut report = NodeStatusReport {
        node_name: state.node_name.clone(),
        ready: false,
        cpu_capacity_millicores: measured.processors * 1000,
        memory_capacity_bytes: measured.memory,
        cpu_used_millicores: 0,
        memory_used_bytes: measured.memory_used,
        pod_count: 0,
        pod_capacity: 0,
        conditions: vec![NodeCondition {
            condition_type: "Ready".into(),
            status: false,
            message: "no kubelet runs in this program".into(),
        }],
        reported_at: Utc::now(),
    };
    #[cfg(target_os = "linux")]
    if let Some(pods) = state.kubelet() {
        let shared = pods.shared();
        let config = &shared.parts.config;
        report.node_name = config.node_name.clone();
        report.pod_count = pods.views().len() as u32;
        report.pod_capacity = u32::try_from(config.max_pods).unwrap_or(0);
        let conditions = shared.conditions();
        let all = conditions.as_array().into_iter().flatten();
        report.conditions = all
            .map(|condition| {
                let text = |key: &str| condition[key].as_str().unwrap_or_default().to_string();
                NodeCondition {
                    condition_type: text("type"),
                    status: condition["status"] == "True",
                    message: text("message"),
                }
            })
            .collect();
        let mut all = report.conditions.iter();
        report.ready = all.any(|c| c.condition_type == "Ready" && c.status);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &mut report;
    report
}

#[derive(Default)]
struct Measured {
    processors: u64,
    memory: u64,
    memory_used: u64,
}

#[cfg(target_os = "linux")]
fn measured() -> Measured {
    let memory = crate::node::measure::memory();
    Measured {
        processors: crate::node::measure::processors(),
        memory: memory.total,
        memory_used: memory.total.saturating_sub(memory.available),
    }
}

#[cfg(not(target_os = "linux"))]
fn measured() -> Measured {
    Measured::default()
}
