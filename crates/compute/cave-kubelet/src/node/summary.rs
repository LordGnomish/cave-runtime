// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `/stats/summary`: what the node and its pods use, measured when somebody
//! asks (`staging/src/k8s.io/kubelet/pkg/apis/stats/v1alpha1/types.go`).
//! A number that is not known is left out.

use super::measure::{self, Disk};
use super::podcgroup::{self, Used};
use super::pods::{Pods, View};
use super::request;
use super::status::time;
use dashmap::DashMap;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Two looks at the processor time have to be this far apart to say
/// something, and one is good for so long.
const SHORTEST: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(600);

/// Keeps the last looks: how much a processor does now is the difference of
/// two.
#[derive(Default)]
pub struct Numbers(DashMap<String, (Instant, u64, Option<u64>)>);

impl Numbers {
    /// Nanoseconds of processor time per second, if there was a look before.
    fn rate(&self, what: &str, total: u64) -> Option<u64> {
        let now = Instant::now();
        let mut last = self.0.entry(what.into()).or_insert((now, total, None));
        let (at, before, rate) = *last;
        let passed = now - at;
        if passed < SHORTEST {
            return rate;
        }
        let used = u128::from(total.saturating_sub(before)) * 1_000_000_000;
        let rate = u64::try_from(used / passed.as_nanos().max(1)).ok();
        let rate = rate.filter(|_| passed < LONGEST);
        *last = (now, total, rate);
        rate
    }

    fn cpu(&self, what: &str, total: u64, now: &str) -> Value {
        let mut made = json!({"time": now, "usageCoreNanoSeconds": total});
        if let Some(rate) = self.rate(what, total) {
            made["usageNanoCores"] = json!(rate);
        }
        made
    }

    pub fn summary(&self, pods: &Pods) -> Value {
        let parts = &pods.shared().parts;
        let config = &parts.config;
        let now = time(parts.clock.now());
        let views = pods.views();
        self.0.retain(|_, (at, _, _)| at.elapsed() < LONGEST);

        let memory = measure::memory();
        let file_system = |disk: Disk| {
            json!({
                "time": now,
                "availableBytes": disk.available,
                "capacityBytes": disk.size,
                "usedBytes": disk.used(),
                "inodes": disk.inodes,
                "inodesFree": disk.inodes_free,
                "inodesUsed": disk.inodes.saturating_sub(disk.inodes_free),
            })
        };
        let (processes, most) = measure::processes();
        let mut node = json!({
            "nodeName": config.node_name,
            "memory": {
                "time": now,
                "availableBytes": memory.available,
                "usageBytes": memory.total.saturating_sub(memory.available),
                "workingSetBytes": memory.total.saturating_sub(memory.available),
            },
            "rlimit": {"time": now, "maxpid": most, "curproc": processes},
        });
        if let Some(total) = measure::processor_time() {
            node["cpu"] = self.cpu("node", total, &now);
        }
        if let Some(disk) = measure::disk(&config.root) {
            node["fs"] = file_system(disk);
        }
        if let Some(disk) = measure::disk(&config.engine.root) {
            node["runtime"] = json!({"imageFs": file_system(disk)});
        }
        let pods = views.iter().filter_map(|view| self.pod(config, view, &now));
        json!({"node": node, "pods": pods.collect::<Vec<_>>()})
    }

    /// A pod that runs.
    fn pod(&self, config: &super::config::NodeConfig, view: &View, now: &str) -> Option<Value> {
        let meta = &view.pod.metadata;
        let cgroup = request::cgroup(config, &view.pod);
        let used = podcgroup::used(&cgroup)?;
        let mut containers = Vec::new();
        for (name, known) in &view.state.containers {
            let Some(current) = known.current().filter(|_| known.is_running()) else {
                continue;
            };
            let Some(used) = podcgroup::used(&format!("{cgroup}/{}", current.id)) else {
                continue;
            };
            let mut made = json!({
                "name": name,
                "cpu": self.cpu(&current.id.to_string(), used.cpu_nanos, now),
                "memory": memory_of(&used, now),
            });
            if let super::state::InstanceState::Running { since } = current.state {
                made["startTime"] = json!(time(since));
            }
            containers.push(made);
        }
        let uid = meta.uid.clone().unwrap_or_default();
        Some(json!({
            "podRef": {"name": meta.name, "namespace": meta.namespace, "uid": meta.uid},
            "startTime": view.state.started_at.map(time),
            "containers": containers,
            "cpu": self.cpu(&uid, used.cpu_nanos, now),
            "memory": memory_of(&used, now),
            "process_stats": {"process_count": used.processes},
        }))
    }
}

fn memory_of(used: &Used, now: &str) -> Value {
    json!({
        "time": now,
        "usageBytes": used.memory,
        "workingSetBytes": used.working_set,
        "rssBytes": used.rss,
        "pageFaults": used.page_faults,
        "majorPageFaults": used.major_page_faults,
    })
}
