// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cave-runtime node clean-up`: takes away what a node leaves on the computer
//! when the server has ended, so that its pods and services go on until the
//! next start: the pods, their network and the rules for services.

use anyhow::{Context, Result, bail};
use cave_cri::runtime::{ContainerEngine, EngineOptions};
use cave_kube_proxy::service_rules::{self, ServiceRulesConfig};
use cave_kubelet::node::mounts;
use cave_kubelet::node::runtime::{CriRuntime, Runtime, labels};
use cave_net::pod_network::{NodeNetwork, NodeNetworkConfig};
use ipnet::IpNet;
use std::path::Path;

/// The pods in `data` go only `with_pods`; without that, and with pods that
/// are there, nothing is changed.
pub async fn run(data: &Path, range: IpNet, with_pods: bool) -> Result<()> {
    let options = EngineOptions::from_env();
    let engine = ContainerEngine::new(options.clone());
    let runtime = CriRuntime::with_engine(engine, options);
    // It says so if a server still runs.
    let text = anyhow::Error::msg::<String>;
    let containers = runtime.list().await.map_err(text)?;
    let of_pods = containers
        .into_iter()
        .filter(|one| one.labels.contains_key(labels::POD_UID));
    let containers: Vec<_> = of_pods.collect();
    let sandboxes = runtime.sandboxes().await.map_err(text)?;
    if !with_pods && !(containers.is_empty() && sandboxes.is_empty()) {
        bail!(
            "there are still {} pods with {} containers on this node: delete them, or take them \
             away as well with --with-pods",
            sandboxes.len(),
            containers.len()
        );
    }
    for container in containers {
        runtime.remove(container.id).await.map_err(text)?;
    }
    let config = NodeNetworkConfig::new(data.join("network"), vec![range]);
    // Nothing runs, so what is attached goes with this.
    let network = NodeNetwork::open(config, &[]).await;
    let network = network.context("the network of the pods")?;
    network.remove().await.context("the network of the pods")?;
    for sandbox in sandboxes {
        runtime.remove_sandbox(sandbox.id).await.map_err(text)?;
    }
    runtime.remove_cgroup("/kubepods").await.map_err(text)?;
    for folder in ["kubelet/pods", "kubelet/logs"] {
        let folder = data.join(folder);
        mounts::remove(&folder).with_context(|| format!("remove {}", folder.display()))?;
    }
    let rules = ServiceRulesConfig::new("this-node");
    let rules = service_rules::clean_up(&rules).await;
    rules.context("the rules for services")?;
    println!("The pods, their network and the rules for services are gone from this computer.");
    Ok(())
}
