// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is known about the cluster: services with their endpoints, one family
//! of addresses at a time.

use ipnet::IpNet;
use k8s_openapi::api::core::v1 as core;
use k8s_openapi::api::discovery::v1 as discovery;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use tracing::warn;

/// Namespace and name.
pub(super) type Key = (String, String);

const SERVICE_NAME: &str = "kubernetes.io/service-name";
const ZONE: &str = "topology.kubernetes.io/zone";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Protocol {
    Tcp,
    Udp,
    Sctp,
}

impl Protocol {
    fn read(text: Option<&str>) -> Option<Self> {
        match text {
            None | Some("TCP") => Some(Self::Tcp),
            Some("UDP") => Some(Self::Udp),
            Some("SCTP") => Some(Self::Sctp),
            Some(_) => None,
        }
    }

    /// Its name in nftables.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
            Self::Sctp => "sctp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Port {
    pub(super) name: String,
    pub(super) protocol: Protocol,
    pub(super) number: u16,
    pub(super) node_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Service {
    pub(super) cluster_ips: Vec<IpAddr>,
    pub(super) external_ips: Vec<IpAddr>,
    pub(super) balancer_ips: Vec<IpAddr>,
    /// The networks that reach the addresses of the balancer; nothing for
    /// all. A network that cannot be read counts as none.
    pub(super) balancer_sources: Option<Vec<IpNet>>,
    pub(super) ports: Vec<Port>,
    /// For how many seconds a client stays with its endpoint.
    pub(super) affinity: Option<u32>,
    pub(super) external_local: bool,
    pub(super) internal_local: bool,
    pub(super) health_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub(super) ips: Vec<IpAddr>,
    pub(super) ready: bool,
    pub(super) serving: bool,
    pub(super) terminating: bool,
    pub(super) node: Option<String>,
    pub(super) for_zones: Vec<String>,
    pub(super) for_nodes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Slice {
    service: Key,
    /// Name, protocol and number.
    ports: Vec<(String, Protocol, u16)>,
    endpoints: Vec<Endpoint>,
}

#[derive(Debug, Default)]
pub(super) struct Cluster {
    services: BTreeMap<Key, Service>,
    slices: BTreeMap<Key, Slice>,
    slices_of: BTreeMap<Key, BTreeSet<Key>>,
    /// The zone of this node.
    zone: Option<String>,
    known: [bool; 3],
    /// Whether anything is different since [`Cluster::take_changed`].
    changed: bool,
}

/// Names become names in nftables, so only what Kubernetes allows gets in.
fn is_name(text: &str) -> bool {
    let good = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.';
    !text.is_empty() && text.len() <= 63 && text.bytes().all(good)
}

fn addresses<'a>(texts: impl IntoIterator<Item = &'a String>) -> Vec<IpAddr> {
    // An address that stands for all or for this computer itself leads
    // nowhere useful.
    let usable = |ip: &IpAddr| !ip.is_unspecified() && !ip.is_loopback();
    let ips = texts.into_iter().filter_map(|t| t.parse().ok());
    ips.filter(usable).collect()
}

fn number(number: i32) -> Option<u16> {
    u16::try_from(number).ok().filter(|n| *n != 0)
}

impl Service {
    /// Nothing for a service that has no addresses of its own.
    fn read(service: &core::Service) -> Option<Self> {
        let spec = service.spec.as_ref()?;
        if spec.type_.as_deref() == Some("ExternalName") {
            return None;
        }
        let cluster_ips = match &spec.cluster_ips {
            Some(ips) if !ips.is_empty() => addresses(ips),
            _ => addresses(&spec.cluster_ip),
        };
        if cluster_ips.is_empty() {
            return None;
        }
        let status = service.status.as_ref();
        let ingress = status
            .and_then(|s| s.load_balancer.as_ref()?.ingress.as_ref())
            .into_iter()
            .flatten()
            .filter(|i| i.ip_mode.as_deref() != Some("Proxy"));
        let sources = spec.load_balancer_source_ranges.as_ref();
        let sources = sources.filter(|s| !s.is_empty()).map(|texts| {
            let nets = texts.iter().filter_map(|t| t.trim().parse::<IpNet>().ok());
            nets.map(|n| n.trunc()).collect()
        });
        let timeout = || {
            let config = spec.session_affinity_config.as_ref()?;
            config.client_ip.as_ref()?.timeout_seconds
        };
        let affinity = spec.session_affinity.as_deref() == Some("ClientIP");
        let seconds = |t: i32| u32::try_from(t).ok().filter(|t| *t > 0);
        // Kubernetes allows a day at most.
        let seconds = |t: i32| seconds(t).map(|t| t.min(86_400));
        let ports = spec.ports.iter().flatten().filter_map(|port| {
            Some(Port {
                name: port.name.clone().unwrap_or_default(),
                protocol: Protocol::read(port.protocol.as_deref())?,
                number: number(port.port)?,
                node_port: port.node_port.and_then(number),
            })
        });
        let local = |policy: &Option<String>| policy.as_deref() == Some("Local");
        let external_local = local(&spec.external_traffic_policy);
        let health_port = spec.health_check_node_port.and_then(number);
        Some(Self {
            cluster_ips,
            external_ips: addresses(spec.external_ips.iter().flatten()),
            balancer_ips: addresses(ingress.filter_map(|i| i.ip.as_ref())),
            balancer_sources: sources,
            ports: ports
                .filter(|p| p.name.is_empty() || is_name(&p.name))
                .collect(),
            affinity: affinity.then(|| timeout().and_then(seconds).unwrap_or(10800)),
            external_local,
            internal_local: local(&spec.internal_traffic_policy),
            health_port: health_port.filter(|_| external_local),
        })
    }
}

impl Slice {
    fn read(slice: &discovery::EndpointSlice) -> Option<Self> {
        let namespace = slice.metadata.namespace.clone().unwrap_or_default();
        let labels = slice.metadata.labels.as_ref()?;
        let service = labels.get(SERVICE_NAME)?.clone();
        let ports = slice.ports.iter().flatten().filter_map(|port| {
            let name = port.name.clone().unwrap_or_default();
            let protocol = Protocol::read(port.protocol.as_deref())?;
            Some((name, protocol, number(port.port?)?))
        });
        let endpoints = slice.endpoints.iter().flatten().map(|endpoint| {
            // What is not said: see EndpointConditions in discovery/v1.
            let conditions = endpoint.conditions.clone().unwrap_or_default();
            let ready = conditions.ready.unwrap_or(true);
            let hints = endpoint.hints.clone().unwrap_or_default();
            let zones = hints.for_zones.unwrap_or_default();
            let nodes = hints.for_nodes.unwrap_or_default();
            Endpoint {
                // "The addresses are fungible": the first is enough.
                ips: addresses(endpoint.addresses.iter().take(1)),
                ready,
                serving: conditions.serving.unwrap_or(ready),
                terminating: conditions.terminating.unwrap_or(false),
                node: endpoint.node_name.clone(),
                for_zones: zones.into_iter().map(|z| z.name).collect(),
                for_nodes: nodes.into_iter().map(|n| n.name).collect(),
            }
        });
        Some(Self {
            service: (namespace, service),
            ports: ports.collect(),
            endpoints: endpoints.collect(),
        })
    }
}

/// A kind of object that rules are made from.
pub(super) trait Tracked: Sized {
    const NUMBER: usize;
    fn put(self, cluster: &mut Cluster);
    fn remove(cluster: &mut Cluster, key: &Key);
    fn keys(cluster: &Cluster) -> Vec<Key>;
}

pub(super) fn key(object: &impl kube::ResourceExt) -> Key {
    (object.namespace().unwrap_or_default(), object.name_any())
}

impl Tracked for core::Service {
    const NUMBER: usize = 0;

    fn put(self, cluster: &mut Cluster) {
        let key = key(&self);
        if !is_name(&key.0) || !is_name(&key.1) {
            warn!(service = ?key, "not a name of Kubernetes; leaving the service out");
            return;
        }
        let Some(service) = Service::read(&self) else {
            return Self::remove(cluster, &key);
        };
        if cluster.services.get(&key) != Some(&service) {
            cluster.changed = true;
            cluster.services.insert(key, service);
        }
    }

    fn remove(cluster: &mut Cluster, key: &Key) {
        if cluster.services.remove(key).is_some() {
            cluster.changed = true;
        }
    }

    fn keys(cluster: &Cluster) -> Vec<Key> {
        cluster.services.keys().cloned().collect()
    }
}

impl Tracked for discovery::EndpointSlice {
    const NUMBER: usize = 1;

    fn put(self, cluster: &mut Cluster) {
        let key = key(&self);
        let Some(slice) = Slice::read(&self) else {
            return Self::remove(cluster, &key);
        };
        if cluster.slices.get(&key) == Some(&slice) {
            return;
        }
        Self::remove(cluster, &key);
        let service = slice.service.clone();
        cluster.changed = true;
        let slices = cluster.slices_of.entry(service).or_default();
        slices.insert(key.clone());
        cluster.slices.insert(key, slice);
    }

    fn remove(cluster: &mut Cluster, key: &Key) {
        let Some(slice) = cluster.slices.remove(key) else {
            return;
        };
        if let Some(slices) = cluster.slices_of.get_mut(&slice.service) {
            slices.remove(key);
            if slices.is_empty() {
                cluster.slices_of.remove(&slice.service);
            }
        }
        cluster.changed = true;
    }

    fn keys(cluster: &Cluster) -> Vec<Key> {
        cluster.slices.keys().cloned().collect()
    }
}

impl Tracked for core::Node {
    const NUMBER: usize = 2;

    fn put(self, cluster: &mut Cluster) {
        let zone = self.metadata.labels.and_then(|mut l| l.remove(ZONE));
        if cluster.zone != zone {
            cluster.zone = zone;
            cluster.changed = true;
        }
    }

    fn remove(cluster: &mut Cluster, _: &Key) {
        if cluster.zone.take().is_some() {
            cluster.changed = true;
        }
    }

    fn keys(_: &Cluster) -> Vec<Key> {
        vec![Key::default()]
    }
}

impl Cluster {
    /// Takes these objects for all there are of the kind.
    pub(super) fn replace<T: Tracked + kube::ResourceExt>(&mut self, objects: Vec<T>) {
        let there: BTreeSet<Key> = objects.iter().map(key).collect();
        for key in T::keys(self) {
            if !there.contains(&key) {
                T::remove(self, &key);
            }
        }
        for object in objects {
            object.put(self);
        }
        self.known[T::NUMBER] = true;
    }

    pub(super) fn knows_everything(&self) -> bool {
        self.known.iter().all(|known| *known)
    }

    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    pub(super) fn zone(&self) -> Option<&str> {
        self.zone.as_deref()
    }

    pub(super) fn services(&self) -> impl Iterator<Item = (&Key, &Service)> {
        self.services.iter()
    }

    /// The endpoints for a port of a service, each address and number once.
    pub(super) fn endpoints(
        &self,
        key: &Key,
        port: &Port,
        ipv4: bool,
    ) -> BTreeMap<(IpAddr, u16), &Endpoint> {
        let mut endpoints: BTreeMap<(IpAddr, u16), &Endpoint> = BTreeMap::new();
        let slices = self.slices_of.get(key).into_iter().flatten();
        for slice in slices.filter_map(|key| self.slices.get(key)) {
            let numbers = slice.ports.iter().filter_map(|(name, protocol, number)| {
                (*name == port.name && *protocol == port.protocol).then_some(*number)
            });
            for number in numbers {
                for endpoint in &slice.endpoints {
                    for ip in endpoint.ips.iter().filter(|ip| ip.is_ipv4() == ipv4) {
                        // While an endpoint moves from one slice to another
                        // it can be in both; the better state counts.
                        let better = |e: &Endpoint| (e.ready, e.serving);
                        let entry = endpoints.entry((*ip, number)).or_insert(endpoint);
                        if better(endpoint) > better(entry) {
                            *entry = endpoint;
                        }
                    }
                }
            }
        }
        endpoints
    }

    /// How many endpoints of this node are ready.
    pub(super) fn ready_here(&self, key: &Key, node: &str) -> usize {
        let slices = self.slices_of.get(key).into_iter().flatten();
        let endpoints = slices
            .filter_map(|key| self.slices.get(key))
            .flat_map(|slice| &slice.endpoints)
            .filter(|e| e.ready && e.node.as_deref() == Some(node));
        let ips: BTreeSet<&IpAddr> = endpoints.flat_map(|e| &e.ips).collect();
        ips.len()
    }
}
