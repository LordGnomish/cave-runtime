// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! This computer as a node of the cluster in the data folder (`--run-pods`):
//! the network of the pods, the rules for services, the names, the kubelet,
//! the controllers and the scheduler, each a part of its own ([`crate::parts`]).
//! `docs/runbook/06-one-computer.md` is for who runs it.

pub mod clean_up;
mod identity;
mod network;

use crate::Local;
use crate::cluster_runtime::{ClusterRuntime, Ports, is_node_name};
use crate::parts::{Parts, Run};
use anyhow::{Context, Result, anyhow};
use cave_controller_manager::run::{self as controllers, ControllerManagerConfig};
use cave_cri::pod_sandbox::PodSandboxes;
use cave_cri::runtime::EngineOptions;
use cave_dns::cluster::ClusterDnsConfig;
use cave_kube_proxy::service_rules::{self, ServiceRulesConfig};
use cave_kubelet::agent::KubeletState;
use cave_kubelet::node::config::NodeConfig;
use cave_kubelet::node::measure;
use cave_kubelet::node::server::ServerConfig;
use cave_scheduler::run::SchedulerConfig;
use ipnet::IpNet;
use k8s_openapi::api::core::v1::Node;
use kube::{Api, Client};
use network::{PodsNetwork, first_address};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The port the apiserver asks a kubelet at, on every address of the node.
/// Nobody gets an answer there of whom the apiserver does not say that they
/// may.
const KUBELET_PORT: u16 = 10250;

/// What is missing on this computer for pods, in words for an operator.
pub fn missing() -> Vec<String> {
    let mut missing = Vec::new();
    if !nix::unistd::geteuid().is_root() {
        missing.push("it has to run as root".into());
    }
    if let Err(e) = cave_cri::oci_runtime::find() {
        missing.push(e.to_string());
    }
    for (program, package) in [
        ("ip", "iproute2"),
        ("bridge", "iproute2"),
        ("nft", "nftables"),
    ] {
        if !is_there(program) {
            missing.push(format!(
                "the program {program} (package {package}) is not there"
            ));
        }
    }
    missing
}

fn is_there(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // Where they are, also if the PATH of a service has not all of it.
    let usual = ["/usr/sbin", "/sbin", "/usr/bin", "/bin"].map(Into::into);
    let mut folders = std::env::split_paths(&path).chain(usual);
    folders.any(|folder| folder.join(program).is_file())
}

/// The name of this node: the one that was given, or that of the computer.
pub fn name(given: Option<&str>) -> Result<String> {
    let name = given.map_or_else(measure::host_name, str::to_string);
    match is_node_name(&name) {
        true => Ok(name),
        false => Err(anyhow!(
            "{name:?} cannot be the name of a node: it takes small letters, digits, `-` and `.` \
             (--node-name names another)"
        )),
    }
}

/// Starts the parts of the node `name`. The ports of the cluster are open.
pub fn begin(
    name: &str,
    range: IpNet,
    cluster: &ClusterRuntime,
    ports: &Ports,
    local: &Local,
) -> Result<Parts> {
    // Everything below opens files, for connections and for logs.
    let files = measure::open_files();
    if files < 4096 {
        tracing::warn!(
            files,
            "this program can have few files open; LimitNOFILE=1048576 helps"
        );
    }
    crate::cluster_tls::provider();
    let address = ports.address(&cluster.manifest);
    let client = identity::client(cluster, &address).context("a client for the parts")?;
    let options = EngineOptions::from_env();
    let network = Arc::new(PodsNetwork::new(
        cluster.data_dir.join("network"),
        name,
        range,
        PodSandboxes::new(options.clone()),
        local.net.clone(),
    ));
    let mut parts = Parts::new(local.board.clone());

    let (net, api) = (network.clone(), client.clone());
    parts.begin("network", move |run| {
        let (net, api) = (net.clone(), api.clone());
        async move { net.keep(api, run).await }
    });

    let (net, api, node) = (network.clone(), client.clone(), name.to_string());
    parts.begin("services", move |run| {
        services(net.clone(), api.clone(), node.clone(), run)
    });

    let (net, api) = (network.clone(), client.clone());
    parts.begin("names", move |run| names(net.clone(), api.clone(), run));

    let config = kubelet_config(
        name,
        &cluster.data_dir,
        options,
        &cluster.authority.pem,
        local,
    );
    let config = NodeConfig {
        network: network.clone(),
        ..config
    };
    let (net, api, shown) = (network, client.clone(), local.kubelet.clone());
    parts.begin("kubelet", move |run| {
        kubelet(net.clone(), api.clone(), config.clone(), shown.clone(), run)
    });

    let (api, authority) = (client.clone(), cluster.authority.pem.clone());
    parts.begin("controllers", move |run| {
        let config = ControllerManagerConfig {
            // This is the only one.
            leader: None,
            root_ca: Some(authority.clone()),
            ..Default::default()
        };
        let (api, all) = (api.clone(), api.clone());
        async move {
            let stop = run.stop.clone();
            let work = controllers::run_as(api.clone(), move |_| all.clone(), config, stop);
            tokio::select! {
                ended = work => ended.map_err(|e| e.to_string()),
                never = kinds_are_known(&api, OF_CONTROLLERS, &run) => match never {},
            }
        }
    });

    parts.begin("scheduler", move |run| {
        let config = SchedulerConfig {
            leader: None,
            ..Default::default()
        };
        let api = client.clone();
        async move {
            let work = cave_scheduler::run::run(api.clone(), config, run.stop.clone());
            tokio::select! {
                ended = work => ended.map_err(|e| e.to_string()),
                never = kinds_are_known(&api, OF_THE_SCHEDULER, &run) => match never {},
            }
        }
    });
    Ok(parts)
}

fn kubelet_config(
    name: &str,
    data: &Path,
    options: EngineOptions,
    authority: &str,
    local: &Local,
) -> NodeConfig {
    let pki = data.join("pki");
    NodeConfig {
        engine: options,
        shared_engine: Some(local.cri.engine.clone()),
        shown: Some(local.kubelet.clone()),
        server: Some(ServerConfig {
            address: SocketAddr::from((Ipv4Addr::UNSPECIFIED, KUBELET_PORT)),
            certificate: Some((pki.join("kubelet.crt"), pki.join("kubelet.key"))),
            client_ca: Some(authority.as_bytes().to_vec()),
        }),
        ..NodeConfig::new(name, &data.join("kubelet"))
    }
}

async fn kubelet(
    network: Arc<PodsNetwork>,
    client: Client,
    mut config: NodeConfig,
    shown: Arc<KubeletState>,
    run: Run,
) -> Result<(), String> {
    let ranges = network.ranges(&Api::all(client.clone())).await?;
    let names = ranges.iter().filter_map(first_address);
    config.cluster_dns = names.map(|address| address.to_string()).collect();
    let stop = run.stop.clone();
    let is_ready = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let status = cave_kubelet::agent::node_status(&shown);
            let ready = status
                .conditions
                .iter()
                .find(|c| c.condition_type == "Ready");
            match ready {
                _ if status.ready => run.ready(),
                Some(ready) => run.not_ready(&ready.message),
                None => {}
            }
        }
    };
    tokio::select! {
        ended = cave_kubelet::node::run::run(client, config, stop) => ended,
        () = is_ready => Ok(()),
    }
}

async fn services(
    network: Arc<PodsNetwork>,
    client: Client,
    node: String,
    run: Run,
) -> Result<(), String> {
    let mut config = ServiceRulesConfig::new(node);
    config.pod_ranges = network.ranges(&Api::<Node>::all(client.clone())).await?;
    let port = free_port()?;
    config.http_listen = Some(port);
    let stop = run.stop.clone().cancelled_owned();
    tokio::select! {
        ended = service_rules::run(client, config, stop) => ended.map_err(|e| e.to_string()),
        () = ask_whether_ready(port, &run) => Ok(()),
    }
}

async fn names(network: Arc<PodsNetwork>, client: Client, run: Run) -> Result<(), String> {
    // They are asked at the address of the bridge.
    run.not_ready("it waits for the network of the pods");
    tokio::select! {
        () = network.opened() => {}
        () = run.stop.cancelled() => return Ok(()),
    }
    let ranges = network.ranges(&Api::all(client.clone())).await?;
    let listen = ranges.iter().filter_map(first_address);
    let mut config = ClusterDnsConfig::new(listen.map(|ip| (ip, 53).into()).collect());
    let port = free_port()?;
    config.http_listen = Some(port);
    let stop = run.stop.clone().cancelled_owned();
    tokio::select! {
        ended = cave_dns::cluster::run(client, config, stop) => ended.map_err(|e| e.to_string()),
        () = ask_whether_ready(port, &run) => Ok(()),
    }
}

/// What a part reads before it begins its work. It waits for as long as the
/// apiserver does not know one of them.
const OF_CONTROLLERS: &[&str] = &[
    "/api/v1/pods",
    "/api/v1/services",
    "/apis/apps/v1/deployments",
    "/apis/apps/v1/replicasets",
    "/apis/apps/v1/controllerrevisions",
    "/apis/batch/v1/jobs",
    "/apis/coordination.k8s.io/v1/leases",
    "/apis/discovery.k8s.io/v1/endpointslices",
    "/apis/policy/v1/poddisruptionbudgets",
];
const OF_THE_SCHEDULER: &[&str] = &[
    "/api/v1/nodes",
    "/api/v1/pods",
    "/api/v1/replicationcontrollers",
    "/apis/policy/v1/poddisruptionbudgets",
    "/apis/storage.k8s.io/v1/csinodes",
    "/apis/storage.k8s.io/v1/storageclasses",
];

/// Says for as long as somebody waits for this whether the apiserver has the
/// `kinds`: those two parts do not say themselves how they are.
async fn kinds_are_known(client: &Client, kinds: &[&str], run: &Run) -> Infallible {
    loop {
        let mut missing = Vec::new();
        for kind in kinds {
            let ask = http::Request::get(format!("{kind}?limit=1")).body(vec![]);
            let known = match ask {
                Ok(ask) => client.request_text(ask).await.is_ok(),
                Err(_) => false,
            };
            if !known {
                missing.push(*kind);
            }
        }
        match missing.is_empty() {
            true => run.ready(),
            false => run.not_ready(format!("the apiserver has no {}", missing.join(", "))),
        }
        let pause = if missing.is_empty() { 60 } else { 5 };
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
}

/// A port of this computer for `/ready` of a part.
fn free_port() -> Result<SocketAddr, String> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
    let address = listener.and_then(|listener| listener.local_addr());
    address.map_err(|e| format!("no port for its state: {e}"))
}

/// Asks a part again and again how it is.
async fn ask_whether_ready(port: SocketAddr, run: &Run) {
    let client = reqwest::Client::builder().no_proxy();
    let client = client.timeout(Duration::from_secs(5)).build();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Ok(client) = &client else { continue };
        match client.get(format!("http://{port}/ready")).send().await {
            Ok(answer) if answer.status().is_success() => run.ready(),
            Ok(answer) => run.not_ready(answer.text().await.unwrap_or_default().trim()),
            Err(_) => run.not_ready("it does not answer yet"),
        }
    }
}
