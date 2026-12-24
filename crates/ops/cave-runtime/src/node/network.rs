// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The network of the pods as the kubelet asks for it (`PodNetwork`), made by
//! `cave_net::pod_network`. It can come later than the kubelet: until then
//! pods wait, and the node says why.

use crate::metrics::node::Node as Numbers;
use crate::parts::Run;
use async_trait::async_trait;
use cave_cri::pod_sandbox::PodSandboxes;
use cave_kubelet::node::runtime::{NetworkPod, PodNetwork};
use cave_net::dataplane::NetState;
use cave_net::pod_network::{NodeNetwork, NodeNetworkConfig, Pod, PortMapping, PortProtocol};
use ipnet::IpNet;
use k8s_openapi::api::core::v1::Node;
use kube::api::{Api, Patch, PatchParams};
use serde_json::json;
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{RwLock, watch};

/// How often it is seen to that everything is still there.
const LOOK: Duration = Duration::from_secs(30);

pub struct PodsNetwork {
    folder: PathBuf,
    node: String,
    /// The range of the pods if the node has none in the cluster.
    range: IpNet,
    sandboxes: PodSandboxes,
    shown: Arc<NetState>,
    /// Attaching holds it for reading. Whoever compares what is attached with
    /// the sandboxes there are holds it alone.
    network: RwLock<Option<NodeNetwork>>,
    is_open: watch::Sender<bool>,
    /// The ranges it was opened with.
    opened_with: OnceLock<Vec<IpNet>>,
    /// Why there is none.
    why: Mutex<String>,
    numbers: Numbers,
}

/// Where container programs look for the network they are to use.
const USUAL: &str = "/etc/cni/net.d";

/// The network of the pods, always the one of this program: what a program
/// like Podman has left in the usual folder is for its own containers, and it
/// knows neither the policies nor the names of the cluster.
pub(super) fn config_of(folder: &Path, ranges: Vec<IpNet>) -> NodeNetworkConfig {
    let mut config = NodeNetworkConfig::new(folder, ranges);
    config.cni_conf_dir = folder.join("no-plugins");
    config
}

/// The files of other networks in a folder like [`USUAL`].
fn networks_of_others(folder: &Path) -> Vec<String> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let names = files.map(|file| file.file_name().to_string_lossy().into_owned());
    let is_one = |name: &String| {
        let end = Path::new(name).extension().and_then(|end| end.to_str());
        matches!(end, Some("conf" | "conflist" | "json"))
    };
    let mut names: Vec<String> = names.filter(is_one).collect();
    names.sort();
    names
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl PodsNetwork {
    pub fn new(
        folder: PathBuf,
        node: &str,
        range: IpNet,
        sandboxes: PodSandboxes,
        shown: Arc<NetState>,
        numbers: Numbers,
    ) -> Self {
        Self {
            folder,
            node: node.into(),
            range,
            sandboxes,
            shown,
            network: RwLock::default(),
            is_open: watch::Sender::new(false),
            opened_with: OnceLock::new(),
            why: Mutex::new("the network for pods is not open yet".into()),
            numbers,
        }
    }

    /// The part that opens the network and looks after it.
    pub async fn keep(&self, client: kube::Client, run: Run) -> Result<(), String> {
        let nodes: Api<Node> = Api::all(client);
        self.open(&nodes).await.inspect_err(|why| {
            *self.why.lock().unwrap_or_else(|p| p.into_inner()) = why.clone();
        })?;
        run.ready();
        let mut said = BTreeSet::new();
        let mut is_noted = false;
        loop {
            // The node is made by the kubelet, a little later.
            let pause = if is_noted {
                LOOK
            } else {
                Duration::from_secs(1)
            };
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = run.stop.cancelled() => {
                    self.numbers.network_has(None);
                    return Ok(());
                }
            }
            if !is_noted {
                is_noted = self.note_range(&nodes).await.is_ok();
                continue;
            }
            match self.look_after(&mut said).await {
                Ok(()) => run.ready(),
                Err(why) => {
                    self.numbers.network_has(None);
                    tracing::warn!("the network of the pods: {why}");
                    run.not_ready(why);
                }
            }
        }
    }

    async fn open(&self, nodes: &Api<Node>) -> Result<(), String> {
        let mut network = self.network.write().await;
        if network.is_some() {
            return Ok(());
        }
        let ranges = self.ranges(nodes).await?;
        let running = self.running().await?;
        for file in networks_of_others(Path::new(USUAL)) {
            tracing::warn!(
                "{USUAL}/{file} is there from another network: pods do not use it, they get the \
                 network of this program"
            );
        }
        let config = config_of(&self.folder, ranges.clone());
        let open = NodeNetwork::open(config, &running).await.map_err(text)?;
        self.shown.connect(open.clone());
        *network = Some(open);
        let _ = self.opened_with.set(ranges);
        self.is_open.send_replace(true);
        Ok(())
    }

    /// The first addresses of the ranges, which are those of the bridge; none
    /// before the network is open.
    pub fn addresses(&self) -> Vec<IpAddr> {
        let ranges = self.opened_with.get().into_iter().flatten();
        ranges.filter_map(first_address).collect()
    }

    /// The network, when it is open.
    pub async fn opened(&self) -> NodeNetwork {
        let mut is_open = self.is_open.subscribe();
        loop {
            is_open.wait_for(|is_open| *is_open).await.ok();
            if let Some(network) = self.network.read().await.as_ref() {
                return network.clone();
            }
        }
    }

    /// The ranges of the pods of this node: what the cluster says, or else
    /// what this program was started with.
    pub async fn ranges(&self, nodes: &Api<Node>) -> Result<Vec<IpNet>, String> {
        let node = nodes.get_opt(&self.node).await.map_err(text)?;
        let known = node.map(|node| ranges_of(&node)).transpose()?;
        let known = known.filter(|ranges| !ranges.is_empty());
        Ok(known.unwrap_or_else(|| vec![self.range]))
    }

    /// The sandboxes that containers can run in. After a restart of the
    /// computer an old one is there, but its network is gone.
    async fn running(&self) -> Result<Vec<String>, String> {
        let all = self.sandboxes.list().await.map_err(text)?;
        let ready = all.into_iter().filter(|sandbox| sandbox.ready);
        Ok(ready.map(|sandbox| sandbox.id.to_string()).collect())
    }

    /// Writes the range into the object of the node, where others look for it.
    async fn note_range(&self, nodes: &Api<Node>) -> Result<(), String> {
        let node = nodes.get(&self.node).await.map_err(text)?;
        if !ranges_of(&node)?.is_empty() {
            return Ok(());
        }
        let range = self.range.to_string();
        let patch = json!({"spec": {"podCIDR": range, "podCIDRs": [range]}});
        let (params, patch) = (PatchParams::default(), Patch::Merge(&patch));
        let done = nodes.patch(&self.node, &params, &patch);
        done.await.map(drop).map_err(text)
    }

    async fn look_after(&self, said: &mut BTreeSet<String>) -> Result<(), String> {
        let network = self.network.write().await;
        let Some(network) = network.as_ref() else {
            return Ok(());
        };
        network.repair().await.map_err(text)?;
        network.retain(&self.running().await?).await.map_err(text)?;
        let warnings: BTreeSet<String> = network.warnings().await.into_iter().collect();
        for new in warnings.difference(said) {
            tracing::warn!("the network of the pods: {new}");
        }
        self.numbers.network_has(Some(warnings.len()));
        *said = warnings;
        Ok(())
    }
}

/// The ranges the cluster has given to a node.
pub(super) fn ranges_of(node: &Node) -> Result<Vec<IpNet>, String> {
    let spec = node.spec.as_ref();
    let all = spec.and_then(|spec| spec.pod_cidrs.clone()).or_else(|| {
        let one = spec?.pod_cidr.clone()?;
        Some(vec![one])
    });
    let all = all.unwrap_or_default().into_iter();
    all.map(|range| {
        let parsed = range.parse();
        parsed.map_err(|e| format!("the range {range:?} of the node: {e}"))
    })
    .collect()
}

/// The first address of a range, which is that of the bridge.
pub fn first_address(range: &IpNet) -> Option<IpAddr> {
    range.hosts().next()
}

fn pod_of(pod: &NetworkPod) -> Result<Pod, String> {
    let id = pod.sandbox.to_string();
    let mut made = Pod::new(&id, &pod.namespace, &pod.name, &pod.uid);
    for port in &pod.ports {
        made.ports.push(PortMapping {
            host_ip: port.host_ip,
            host_port: port.host_port,
            container_port: port.container_port,
            protocol: match port.protocol.as_str() {
                "TCP" => PortProtocol::Tcp,
                "UDP" => PortProtocol::Udp,
                "SCTP" => PortProtocol::Sctp,
                other => return Err(format!("{other:?} is no protocol for a port")),
            },
        });
    }
    Ok(made)
}

#[async_trait]
impl PodNetwork for PodsNetwork {
    async fn check(&self) -> Result<(), String> {
        match *self.is_open.borrow() {
            true => Ok(()),
            false => Err(self.why.lock().unwrap_or_else(|p| p.into_inner()).clone()),
        }
    }

    async fn attach(&self, pod: &NetworkPod, netns: &Path) -> Result<Vec<IpAddr>, String> {
        let network = self.network.read().await;
        let Some(network) = network.as_ref() else {
            return Err(self.why.lock().unwrap_or_else(|p| p.into_inner()).clone());
        };
        let attached = network.attach(&pod_of(pod)?, netns).await.map_err(text)?;
        Ok(attached.pod_ips())
    }

    async fn detach(&self, pod: &NetworkPod) -> Result<(), String> {
        match self.network.read().await.as_ref() {
            Some(network) => {
                let id = pod.sandbox.to_string();
                network.detach(&id).await.map_err(text)
            }
            // What is left is removed when the network opens: the sandbox is
            // gone by then.
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cave_kubelet::node::runtime::HostPort;

    /// The network is the one of this program, also on a computer that has a
    /// file of another one, and the log says that there is such a file.
    #[test]
    fn a_file_of_another_network_is_not_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let range = "10.42.0.0/24".parse().unwrap();
        let config = config_of(&dir.path().join("network"), vec![range]);
        assert!(config.cni_conf_dir.starts_with(dir.path()));

        let usual = dir.path().join("net.d");
        assert_eq!(networks_of_others(&usual), Vec::<String>::new());
        std::fs::create_dir(&usual).unwrap();
        for name in ["87-podman.conflist", "readme.txt", "10-other.conf"] {
            std::fs::write(usual.join(name), "{}").unwrap();
        }
        let found = networks_of_others(&usual);
        assert_eq!(found, ["10-other.conf", "87-podman.conflist"]);
    }

    #[test]
    fn a_pod_keeps_its_ports_and_has_the_id_of_its_sandbox() {
        let port = |protocol: &str| HostPort {
            host_ip: Some("192.0.2.10".parse().unwrap()),
            host_port: 8080,
            container_port: 80,
            protocol: protocol.into(),
        };
        let mut pod = NetworkPod {
            sandbox: uuid::Uuid::new_v4(),
            namespace: "shop".into(),
            name: "web".into(),
            uid: "u-1".into(),
            ports: vec![port("TCP"), port("UDP"), port("SCTP")],
        };
        let made = pod_of(&pod).unwrap();
        assert_eq!(made.container_id, pod.sandbox.to_string());
        assert_eq!(made.full_name(), "shop/web");
        let protocols: Vec<_> = made.ports.iter().map(|port| port.protocol).collect();
        let all = [PortProtocol::Tcp, PortProtocol::Udp, PortProtocol::Sctp];
        assert_eq!(protocols, all);
        assert_eq!(
            (made.ports[0].host_port, made.ports[0].container_port),
            (8080, 80)
        );
        pod.ports = vec![port("ICMP")];
        assert!(pod_of(&pod).unwrap_err().contains("ICMP"));
    }

    #[test]
    fn the_ranges_are_those_of_the_node() {
        let node = |spec| serde_json::from_value(json!({"metadata": {}, "spec": spec})).unwrap();
        let both = json!({"podCIDR": "10.42.0.0/24", "podCIDRs": ["10.42.0.0/24", "fd42::/64"]});
        assert_eq!(ranges_of(&node(both)).unwrap().len(), 2);
        let one = ranges_of(&node(json!({"podCIDR": "10.42.7.0/24"}))).unwrap();
        assert_eq!(first_address(&one[0]).unwrap().to_string(), "10.42.7.1");
        assert!(ranges_of(&node(json!({}))).unwrap().is_empty());
        assert!(ranges_of(&node(json!({"podCIDR": "all"}))).is_err());
    }
}
