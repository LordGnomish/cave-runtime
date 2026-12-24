// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How a node is set up. The numbers are the defaults of the kubelet
//! (`pkg/kubelet/apis/config/v1beta1/defaults.go`).

use super::compute::Amounts;
use super::images::ImageLimits;
use super::runtime::{LoopbackOnly, PodNetwork};
use super::server::ServerConfig;
use crate::agent::KubeletState;
use cave_cri::models::LogConfig;
use cave_cri::runtime::{ContainerEngine, EngineOptions};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct NodeConfig {
    /// The name of this node. Pods with it in `nodeName` run here.
    pub node_name: String,
    /// What belongs to the pods: their volumes and what is known of them.
    pub root: PathBuf,
    /// `<namespace>_<name>_<uid>/<container>/<number>.log`
    pub log_root: PathBuf,
    /// Where containers and images are, and the program that is their
    /// monitor.
    pub engine: EngineOptions,
    /// The engine for that folder, if this program has it already: there can
    /// be only one. `None` to make it.
    pub shared_engine: Option<ContainerEngine>,
    /// The cgroup above those of all pods.
    pub cgroup_root: String,
    pub network: Arc<dyn PodNetwork>,
    /// The addresses of this node, the first one is its main one. Empty for
    /// those that are found.
    pub host_ips: Vec<IpAddr>,
    /// Labels for the node object.
    pub labels: BTreeMap<String, String>,
    /// What pods can use: processors in thousandths, memory in bytes. Empty
    /// for what is measured.
    pub capacity: Amounts,
    /// What of it pods do not get.
    pub reserved: Amounts,
    pub max_pods: i64,
    /// The addresses of the name servers of the cluster.
    pub cluster_dns: Vec<String>,
    pub cluster_domain: String,
    pub resolv_conf: PathBuf,
    /// The size of a log, and how many files of it are kept.
    pub log: LogConfig,
    pub images: ImageLimits,
    /// A container that says nothing about seccomp gets the default profile.
    /// Kubernetes calls that `SeccompDefault` and leaves it off.
    pub seccomp_default: bool,
    /// Sysctls that are allowed besides those Kubernetes calls safe. A name
    /// can end with `*`.
    pub allowed_sysctls: Vec<String>,
    /// How often the volumes of a pod are looked at for changes.
    pub sync_period: Duration,
    pub node_status_period: Duration,
    pub lease_seconds: i32,
    /// Where the program shows what is known here (`/api/kubelet`).
    pub shown: Option<Arc<KubeletState>>,
    /// The HTTPS port for logs and numbers; `None` for none.
    pub server: Option<ServerConfig>,
}

impl NodeConfig {
    /// A node called `node_name` with everything below `root`. This very
    /// program is the monitor of the containers, so its `main` has to begin
    /// with `cave_cri::monitor::run_if_requested`.
    pub fn new(node_name: &str, root: &Path) -> Self {
        Self {
            node_name: node_name.into(),
            root: root.to_path_buf(),
            log_root: root.join("logs"),
            engine: EngineOptions {
                root: root.join("containers"),
                run_dir: root.join("run"),
                monitor: "/proc/self/exe".into(),
            },
            shared_engine: None,
            cgroup_root: "/kubepods".into(),
            network: Arc::new(LoopbackOnly),
            host_ips: vec![],
            labels: BTreeMap::new(),
            capacity: Amounts::new(),
            reserved: Amounts::new(),
            max_pods: 110,
            cluster_dns: vec![],
            cluster_domain: "cluster.local".into(),
            resolv_conf: "/etc/resolv.conf".into(),
            log: LogConfig::default(),
            images: ImageLimits::default(),
            seccomp_default: true,
            allowed_sysctls: vec![],
            sync_period: Duration::from_secs(60),
            node_status_period: Duration::from_secs(10),
            lease_seconds: 40,
            shown: None,
            server: None,
        }
    }

    /// What pods can have.
    pub fn allocatable(&self) -> Amounts {
        let mut left = self.capacity.clone();
        for (name, amount) in &self.reserved {
            if let Some(left) = left.get_mut(name) {
                *left = (*left - amount).max(0);
            }
        }
        left
    }
}
