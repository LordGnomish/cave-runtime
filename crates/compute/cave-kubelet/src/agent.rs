// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `/api/kubelet` knows of the node this program runs on.
//!
//! The kubelet itself is in [`crate::node`]. It takes its pods from the
//! apiserver and says there how they are; nothing here gives it one.

use crate::models::*;
use chrono::Utc;

/// The node of this program.
pub struct KubeletState {
    pub node_name: String,
}

impl KubeletState {
    pub fn new(node_name: &str) -> Self {
        Self {
            node_name: node_name.to_string(),
        }
    }
}

impl Default for KubeletState {
    fn default() -> Self {
        let hostname = std::env::var("CAVE_NODE_NAME").unwrap_or_else(|_| "cave-node".into());
        Self::new(&hostname)
    }
}

/// What this computer has, measured. It is not ready: no kubelet runs in
/// this program yet.
pub fn node_status(state: &KubeletState) -> NodeStatusReport {
    let measured = measured();
    NodeStatusReport {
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
            message: "no kubelet runs in this program yet".into(),
        }],
        reported_at: Utc::now(),
    }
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
