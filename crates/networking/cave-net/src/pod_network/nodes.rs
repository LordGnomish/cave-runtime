// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The way to the pods of other nodes.
//!
//! A node in the same network gets a route to its pod range. To a node behind
//! a router a VXLAN tunnel leads, since the router does not know the ranges.
//! Nothing is asked for or learned over the tunnel: who is at its other end
//! follows from the pod range of that node, on every node in the same way. The
//! idea is that of the backends `host-gw` and `vxlan` of flannel (Apache-2.0).
//! When the nodes encrypt, all of that is replaced by the way of `encryption`.

use super::bridge::{addresses, kernel_has_ipv6, prepare_for_ipv6, text, Bridge, ALIAS};
use super::encryption::{self, Encryption, Peer};
use super::error::{NetworkError, Result};
use super::range::Range;
use super::rules;
use super::tools::Tools;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};

/// The nodes of the cluster as the API server knows them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClusterNodes {
    /// The name of this node.
    pub own: String,
    /// Every node, this one as well.
    pub nodes: Vec<NodeInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub name: String,
    /// `spec.podCIDRs`
    pub pod_cidrs: Vec<IpNet>,
    /// The addresses of type `InternalIP` in `status.addresses`.
    pub addresses: Vec<IpAddr>,
    /// What `NodeNetwork::public_key` says on that node, for the encryption
    /// between nodes.
    #[serde(default)]
    pub public_key: Option<String>,
}

/// Where the nodes come from: whoever watches the API server.
pub trait NodeSource: Send {
    /// All nodes, each time something has changed; nothing when it ends.
    fn next(&mut self) -> impl std::future::Future<Output = Option<ClusterNodes>> + Send;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tunnel {
    /// For nodes behind a router.
    #[default]
    WhenNeeded,
    /// For every node, where the network between them lets nothing through
    /// that has the address of a pod.
    Always,
    Never,
}

/// The number of our tunnel; the same on every node.
const TUNNEL_ID: u32 = 4919;
/// The mark on our routes, a number no routing program has taken.
const ROUTE_PROTOCOL: &str = "201";
/// What the tunnel puts around a packet: Ethernet, VXLAN, UDP and IP.
const AROUND_IPV4: u32 = 50;
const AROUND_IPV6: u32 = 70;

/// How this node gets to one range of another one.
#[derive(Debug, Clone, PartialEq)]
struct Way {
    range: IpNet,
    hop: Hop,
}

#[derive(Debug, Clone, PartialEq)]
enum Hop {
    Direct { via: IpAddr, device: String },
    Tunnel { node: IpAddr, hardware: String },
    Encrypted { key: String, end: SocketAddr },
}

/// What the rules have to know of the other nodes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Others {
    /// Pods go there with their own addresses.
    pub(crate) ranges: Vec<IpNet>,
    /// Of all nodes, also those that have no way.
    pub(crate) addresses: BTreeSet<IpAddr>,
    pub(crate) tunnel: Option<TunnelRules>,
    pub(crate) encryption: Option<EncryptionRules>,
}

#[derive(Debug, Clone)]
pub(crate) struct EncryptionRules {
    pub(crate) device: String,
    /// Of all other nodes, also those that have no way.
    pub(crate) ranges: Vec<IpNet>,
}

#[derive(Debug, Clone)]
pub(crate) struct TunnelRules {
    pub(crate) device: String,
    pub(crate) port: u16,
    pub(crate) nodes: Vec<IpAddr>,
    pub(crate) ranges: Vec<IpNet>,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    ways: Vec<(String, Way)>,
    /// The address of this node that the tunnel begins at.
    own_end: Option<IpAddr>,
    /// The ranges of all other nodes that are not in use here, with a way or
    /// without.
    known: Vec<IpNet>,
    /// When the nodes encrypt; nothing in it when this node has no key.
    own_key: Option<String>,
    pub(crate) problems: Vec<String>,
}

pub(crate) fn tunnel_name(bridge: &str) -> String {
    format!("{bridge}x")
}

/// The hardware address of the tunnel on the node with these ranges.
fn tunnel_hardware(ranges: &[IpNet]) -> Option<String> {
    let first = ranges
        .iter()
        .find(|r| r.addr().is_ipv4())
        .or(ranges.first())?;
    // FNV-1a, for five bytes that differ from node to node.
    let hash = first
        .trunc()
        .to_string()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let [a, b, c, d, e, ..] = hash.to_be_bytes();
    Some(format!("0e:{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}"))
}

impl Plan {
    pub(crate) fn new(tools: &Tools, bridge: &Bridge, cluster: &ClusterNodes) -> Result<Self> {
        let mut plan = Self::default();
        let own_ranges: Vec<IpNet> = bridge.ranges.iter().map(Range::net).collect();
        let own = cluster.nodes.iter().find(|n| n.name == cluster.own);
        if let Some(own) = own {
            let told: Vec<IpNet> = own.pod_cidrs.iter().map(IpNet::trunc).collect();
            if !told.is_empty() && !own_ranges.iter().all(|r| told.contains(r)) {
                plan.problems.push(format!(
                    "node {}: the cluster says its pod ranges are {}, and it uses {}",
                    own.name,
                    list(&told),
                    list(&own_ranges)
                ));
            }
        }
        let foreign = foreign_routes(tools, bridge)?;
        // What this node reaches without a router.
        let near: Vec<(IpNet, String)> = used_here(tools, bridge)?;
        // The outside of a tunnel is of one family, that of our first address.
        let here = addresses(&tools.ask_ip(&["address", "show"])?);
        let own_end = own.and_then(|o| {
            let mut told = o.addresses.iter().copied();
            told.find(|a| here.iter().any(|h| h.addr() == *a))
        });
        if let Some(encryption) = &bridge.encryption {
            plan.find_own_key(tools, encryption, own);
        }
        let mut taken = own_ranges;
        for node in cluster.nodes.iter().filter(|n| n.name != cluster.own) {
            if bridge.encryption.is_none() && node.public_key.is_some() {
                plan.problems.push(format!(
                    "node {}: it encrypts what it sends to pods and this node does not, so their pods do not reach each other",
                    node.name
                ));
            }
            for range in &node.pod_cidrs {
                let range = range.trunc();
                if range.addr().is_ipv6() && !kernel_has_ipv6() {
                    continue;
                }
                let is_used = |other: &IpNet| overlap(other, &range);
                if !taken.iter().any(is_used) && !near.iter().any(|(net, _)| is_used(net)) {
                    plan.known.push(range);
                }
                let way = plan.way(tools, bridge, node, range, own_end, &taken, &foreign, &near);
                match way {
                    Ok(hop) => {
                        taken.push(range);
                        plan.ways.push((node.name.clone(), Way { range, hop }));
                    }
                    Err(reason) => {
                        // What is wrong with a node is so for all its ranges.
                        let problem = format!("node {}: {reason}", node.name);
                        if !plan.problems.contains(&problem) {
                            plan.problems.push(problem);
                        }
                    }
                }
            }
        }
        plan.own_end = own_end;
        Ok(plan)
    }

    #[allow(clippy::too_many_arguments)]
    fn way(
        &self,
        tools: &Tools,
        bridge: &Bridge,
        node: &NodeInfo,
        range: IpNet,
        own_end: Option<IpAddr>,
        taken: &[IpNet],
        foreign: &[(IpNet, String)],
        near: &[(IpNet, String)],
    ) -> std::result::Result<Hop, String> {
        let overlaps = |other: &IpNet| overlap(other, &range);
        if let Some(other) = taken.iter().find(|t| overlaps(t)) {
            return Err(format!(
                "its pod range {range} overlaps with {other}, which another node has"
            ));
        }
        if let Some((_, route)) = foreign.iter().find(|(net, _)| *net == range) {
            return Err(format!(
                "somebody else has a route to its pod range: {route}"
            ));
        }
        if let Some((_, what)) = near.iter().find(|(net, _)| overlaps(net)) {
            return Err(format!(
                "its pod range {range} overlaps with a network of this node: {what}"
            ));
        }
        if let Some(encryption) = &bridge.encryption {
            return self.encrypted_way(encryption, node, own_end);
        }
        if bridge.tunnel != Tunnel::Always {
            let same_family = node
                .addresses
                .iter()
                .find(|a| a.is_ipv4() == range.addr().is_ipv4());
            if let Some(via) = same_family {
                if let Some(device) = neighbour_on(tools, *via).map_err(|e| e.to_string())? {
                    return Ok(Hop::Direct { via: *via, device });
                }
            }
        }
        if bridge.tunnel == Tunnel::Never {
            return Err(format!(
                "it is in no network of this node, and the tunnel is switched off, so there is no way to its pod range {range}"
            ));
        }
        let Some(own_end) = own_end else {
            return Err("this node has no address that a tunnel could begin at".into());
        };
        let end = node
            .addresses
            .iter()
            .find(|a| a.is_ipv4() == own_end.is_ipv4());
        let Some(end) = end else {
            return Err(format!(
                "it has no address of the family of {own_end} for the tunnel"
            ));
        };
        let hardware = tunnel_hardware(&node.pod_cidrs).unwrap_or_default();
        Ok(Hop::Tunnel {
            node: *end,
            hardware,
        })
    }

    fn find_own_key(&mut self, tools: &Tools, encryption: &Encryption, own: Option<&NodeInfo>) {
        match encryption.public_key(tools) {
            Err(error) => self.problems.push(format!(
                "this node has no key, so there is no way to the pods of other nodes: {error}"
            )),
            Ok(key) => {
                if let Some(own) = own.filter(|o| o.public_key.as_ref() != Some(&key)) {
                    self.problems.push(format!(
                        "node {}: the cluster does not have its key {key} yet, so the other nodes do not reach its pods",
                        own.name
                    ));
                }
                self.own_key = Some(key);
            }
        }
    }

    fn encrypted_way(
        &self,
        encryption: &Encryption,
        node: &NodeInfo,
        own_end: Option<IpAddr>,
    ) -> std::result::Result<Hop, String> {
        let key = match &node.public_key {
            None => {
                return Err("its key is not known, so there is no encrypted way to its pods".into())
            }
            Some(key) if !encryption::is_public_key(key) => {
                return Err(format!("what it has as its key is none: {key:?}"))
            }
            Some(key) if self.own_key.as_ref() == Some(key) => {
                return Err("it has the key of this node, and each node needs its own".into())
            }
            Some(key) => key,
        };
        let has_it = |(name, way): &&(String, Way)| {
            *name != node.name && matches!(&way.hop, Hop::Encrypted { key: k, .. } if k == key)
        };
        if let Some((other, _)) = self.ways.iter().find(has_it) {
            return Err(format!(
                "it has the same key as node {other}, and each node needs its own"
            ));
        }
        let Some(own_end) = own_end else {
            return Err("this node has no address that it could send from".into());
        };
        let Some(end) = encryption::end_of(&node.addresses, own_end, encryption.port) else {
            return Err(format!("it has no address of the family of {own_end}"));
        };
        Ok(Hop::Encrypted {
            key: key.clone(),
            end,
        })
    }

    pub(crate) fn others(&self, bridge: &Bridge, cluster: &ClusterNodes) -> Others {
        let mut nodes = BTreeSet::new();
        let mut ranges = Vec::new();
        for (_, way) in &self.ways {
            if let Hop::Tunnel { node, .. } = &way.hop {
                nodes.insert(*node);
                ranges.push(way.range);
            }
        }
        Others {
            ranges: self.ways.iter().map(|(_, w)| w.range).collect(),
            addresses: cluster
                .nodes
                .iter()
                .flat_map(|n| n.addresses.iter().copied())
                .collect(),
            tunnel: (!nodes.is_empty()).then(|| TunnelRules {
                device: tunnel_name(&bridge.name),
                port: bridge.tunnel_port,
                nodes: nodes.into_iter().collect(),
                ranges,
            }),
            encryption: bridge.encryption.is_some().then(|| EncryptionRules {
                device: encryption::device_name(&bridge.name),
                ranges: self.known.clone(),
            }),
        }
    }

    /// Brings the tunnel and the routes to what they have to be. A node that
    /// fails is named and does not keep the others from being reached.
    pub(crate) fn carry_out(&mut self, tools: &Tools, bridge: &Bridge) -> Result<()> {
        if let Some(encryption) = &bridge.encryption {
            return self.carry_out_encrypted(tools, bridge, encryption);
        }
        delete_if_ours(tools, &encryption::device_name(&bridge.name))?;
        let device = tunnel_name(&bridge.name);
        let needs_tunnel = self
            .ways
            .iter()
            .any(|(_, w)| matches!(w.hop, Hop::Tunnel { .. }));
        let made = match self.own_end {
            Some(own) if needs_tunnel => ensure_tunnel(tools, bridge, &device, own),
            _ => delete_if_ours(tools, &device),
        };
        // As long as the tunnel of before is there, its routes work, and they
        // go with it.
        let mut left_alone = Vec::new();
        if let Err(error) = &made {
            let (far, near) = std::mem::take(&mut self.ways)
                .into_iter()
                .partition(|(_, w)| matches!(w.hop, Hop::Tunnel { .. }));
            self.ways = near;
            let far: Vec<(String, Way)> = far;
            if far.is_empty() {
                self.problems.push(format!("the tunnel: {error}"));
            }
            for (node, way) in far {
                self.problems.push(format!(
                    "node {node}: there is no tunnel to its pod range {}: {error}",
                    way.range
                ));
                left_alone.push(way.range);
            }
        }

        let has_tunnel = needs_tunnel && made.is_ok();
        let have = Existing::read(tools, bridge, has_tunnel.then_some(device.as_str()))?;
        let mut wanted = Existing::default();
        let mut problems = Vec::new();
        for (node, way) in &self.ways {
            let lines = way.lines(&device, bridge);
            let is_there = have.routes.contains(&lines.route_key)
                && lines
                    .neighbour
                    .as_ref()
                    .is_none_or(|n| have.neighbours.contains(n))
                && lines.end.as_ref().is_none_or(|e| have.ends.contains(e));
            if !is_there {
                let done = lines
                    .bridge_script(&device)
                    .map_or(Ok(()), |s| tools.bridge(&s))
                    .and_then(|()| tools.ip(&lines.ip_script(&device)));
                if let Err(error) = done {
                    problems.push(format!("node {node}: {error}"));
                }
            }
            wanted.routes.insert(lines.route_key);
            wanted.neighbours.extend(lines.neighbour);
            wanted.ends.extend(lines.end);
        }
        self.problems.append(&mut problems);
        have.remove_all_but(&wanted, &left_alone, tools, bridge)
    }

    /// The same when the nodes encrypt. What cannot be done leaves a way that
    /// is encrypted already as it is, and no other one.
    fn carry_out_encrypted(
        &mut self,
        tools: &Tools,
        bridge: &Bridge,
        encryption: &Encryption,
    ) -> Result<()> {
        let device = encryption::device_name(&bridge.name);
        let mut peers: BTreeMap<String, Peer> = BTreeMap::new();
        for (_, way) in &self.ways {
            if let Hop::Encrypted { key, end } = &way.hop {
                let peer = peers.entry(key.clone()).or_insert_with(|| Peer {
                    end: *end,
                    ranges: BTreeSet::new(),
                });
                peer.ranges.insert(way.range);
            }
        }
        let have = Existing::read(tools, bridge, None)?;
        let mut wanted = Existing::default();
        let mut left_alone = Vec::new();
        let encrypted = |range: &IpNet| {
            let mut routes = have.routes.iter();
            routes.any(|(net, _, on)| net == range && *on == device)
        };
        let made = match &self.own_key {
            Some(key) => encryption.ensure(tools, bridge, key, &peers),
            // This is said already.
            None => {
                left_alone.extend(self.known.iter().copied().filter(|r| encrypted(r)));
                self.ways.clear();
                Ok(())
            }
        };
        let mut problems = Vec::new();
        if let Err(error) = &made {
            if self.ways.is_empty() {
                problems.push(format!("the encryption between nodes: {error}"));
            }
            for (node, way) in std::mem::take(&mut self.ways) {
                problems.push(format!(
                    "node {node}: the encrypted way to its pod range {} could not be made: {error}",
                    way.range
                ));
                if encrypted(&way.range) {
                    left_alone.push(way.range);
                }
            }
        }
        for (node, way) in &self.ways {
            let lines = way.lines(&device, bridge);
            if !have.routes.contains(&lines.route_key) {
                if let Err(error) = tools.ip(&lines.route) {
                    problems.push(format!("node {node}: {error}"));
                }
            }
            wanted.routes.insert(lines.route_key);
        }
        self.problems.append(&mut problems);
        have.remove_all_but(&wanted, &left_alone, tools, bridge)?;
        delete_if_ours(tools, &tunnel_name(&bridge.name))
    }
}

struct Lines {
    route: String,
    route_key: RouteKey,
    neighbour: Option<(IpAddr, String)>,
    end: Option<(String, IpAddr)>,
}

/// Range, gateway and device of a route.
type RouteKey = (IpNet, Option<IpAddr>, String);

impl Way {
    /// What this node sends itself has to come from an address that the other
    /// one answers through the tunnel.
    fn from(&self, bridge: &Bridge) -> String {
        let mut own = bridge.ranges.iter();
        own.find(|r| r.is_ipv4() == self.range.addr().is_ipv4())
            .map_or(String::new(), |r| format!(" src {}", r.gateway()))
    }

    fn lines(&self, tunnel: &str, bridge: &Bridge) -> Lines {
        let range = self.range;
        match &self.hop {
            Hop::Direct { via, device } => Lines {
                route: format!(
                    "route replace {range} via {via} dev {device} {}\n",
                    our_routes(&bridge.name)
                ),
                route_key: (range, Some(*via), device.clone()),
                neighbour: None,
                end: None,
            },
            Hop::Encrypted { .. } => Lines {
                route: format!(
                    "route replace {range} dev {tunnel}{} {}\n",
                    self.from(bridge),
                    our_routes(&bridge.name)
                ),
                route_key: (range, None, tunnel.into()),
                neighbour: None,
                end: None,
            },
            Hop::Tunnel { node, hardware } => {
                // An address that only stands for the other end: the first one
                // of its range, which no pod has.
                let via = match range.network() {
                    IpAddr::V4(first) => first.into(),
                    IpAddr::V6(_) => IpAddr::V6(rules::link_local_of(hardware)),
                };
                let from = self.from(bridge);
                Lines {
                    route: format!(
                        "route replace {range} via {via} dev {tunnel} onlink{from} {}\n",
                        our_routes(&bridge.name)
                    ),
                    route_key: (range, Some(via), tunnel.into()),
                    neighbour: Some((via, hardware.clone())),
                    end: Some((hardware.clone(), *node)),
                }
            }
        }
    }
}

impl Lines {
    fn ip_script(&self, tunnel: &str) -> String {
        let neighbour = self.neighbour.as_ref().map(|(ip, hardware)| {
            format!("neigh replace {ip} lladdr {hardware} dev {tunnel} nud permanent\n")
        });
        format!("{}{}", neighbour.unwrap_or_default(), self.route)
    }

    fn bridge_script(&self, tunnel: &str) -> Option<String> {
        let (hardware, node) = self.end.as_ref()?;
        Some(format!(
            "fdb replace {hardware} dev {tunnel} dst {node} self permanent\n"
        ))
    }
}

/// What is there of ours: routes, and what the tunnel knows.
#[derive(Debug, Default)]
struct Existing {
    routes: BTreeSet<RouteKey>,
    neighbours: BTreeSet<(IpAddr, String)>,
    ends: BTreeSet<(String, IpAddr)>,
}

impl Existing {
    fn read(tools: &Tools, bridge: &Bridge, tunnel: Option<&str>) -> Result<Self> {
        let mut existing = Self::default();
        for route in routes(tools)? {
            if !is_ours(&route, &bridge.name) {
                continue;
            }
            let gateway = text(&route, "gateway").parse().ok();
            if let Some(net) = destination(&route) {
                let device = text(&route, "dev").to_string();
                existing.routes.insert((net, gateway, device));
            }
        }
        let Some(tunnel) = tunnel else {
            return Ok(existing);
        };
        for family in families() {
            for n in tools.ask_ip(&[family, "neigh", "show", "dev", tunnel, "nud", "permanent"])? {
                if let Ok(ip) = text(&n, "dst").parse() {
                    existing.neighbours.insert((ip, text(&n, "lladdr").into()));
                }
            }
        }
        for end in tools.ask_bridge(&["fdb", "show", "dev", tunnel])? {
            if let Ok(node) = text(&end, "dst").parse() {
                existing.ends.insert((text(&end, "mac").into(), node));
            }
        }
        Ok(existing)
    }

    /// The routes to the ranges `left_alone` stay as they are.
    fn remove_all_but(
        &self,
        wanted: &Self,
        left_alone: &[IpNet],
        tools: &Tools,
        bridge: &Bridge,
    ) -> Result<()> {
        let tunnel = tunnel_name(&bridge.name);
        // A range that has a new route has lost the old one by that.
        let ranges: BTreeMap<_, _> = wanted.routes.iter().map(|(net, ..)| (net, ())).collect();
        let mut script = String::new();
        for (net, _, _) in &self.routes {
            if !ranges.contains_key(net) && !left_alone.contains(net) {
                script.push_str(&format!("route del {net} {}\n", our_routes(&bridge.name)));
            }
        }
        let kept: BTreeSet<&IpAddr> = wanted.neighbours.iter().map(|(ip, _)| ip).collect();
        for (ip, _) in &self.neighbours {
            if !kept.contains(ip) {
                script.push_str(&format!("neigh del {ip} dev {tunnel}\n"));
            }
        }
        if !script.is_empty() {
            tools.ip(&script)?;
        }
        let kept: BTreeSet<&String> = wanted.ends.iter().map(|(hardware, _)| hardware).collect();
        let mut script = String::new();
        for (hardware, node) in &self.ends {
            if !kept.contains(hardware) {
                script.push_str(&format!(
                    "fdb del {hardware} dev {tunnel} dst {node} self\n"
                ));
            }
        }
        if script.is_empty() {
            return Ok(());
        }
        tools.bridge(&script)
    }
}

/// Takes away every route and the tunnel.
pub(crate) fn remove(tools: &Tools, bridge: &Bridge) -> Result<()> {
    let device = tunnel_name(&bridge.name);
    Existing::read(tools, bridge, None)?.remove_all_but(
        &Existing::default(),
        &[],
        tools,
        bridge,
    )?;
    delete_if_ours(tools, &encryption::device_name(&bridge.name))?;
    delete_tunnel(tools, &device)
}

/// One of somebody else is in nobody's way.
fn delete_if_ours(tools: &Tools, device: &str) -> Result<()> {
    match delete_tunnel(tools, device) {
        Err(NetworkError::ForeignInterface { .. }) => Ok(()),
        done => done,
    }
}

fn ensure_tunnel(tools: &Tools, bridge: &Bridge, device: &str, own: IpAddr) -> Result<()> {
    let ranges: Vec<IpNet> = bridge.ranges.iter().map(Range::net).collect();
    let hardware = tunnel_hardware(&ranges).unwrap_or_default();
    let around = if own.is_ipv4() {
        AROUND_IPV4
    } else {
        AROUND_IPV6
    };
    let mtu = bridge.mtu(tools)?.saturating_sub(around);
    let port = bridge.tunnel_port;
    // The mark says how it was made. When that is different now, it is made
    // anew; `ip` cannot be asked for the details everywhere.
    let mark = format!("{ALIAS} tunnel {TUNNEL_ID} port {port} from {own}");
    let links = tools.ask_ip(&["link", "show"])?;
    match links.iter().find(|l| text(l, "ifname") == device) {
        Some(link) if text(link, "ifalias") == mark => {}
        other => {
            if other.is_some() {
                delete_tunnel(tools, device)?;
            }
            tools.ip(&format!(
                "link add name {device} address {hardware} mtu {mtu} type vxlan id {TUNNEL_ID} local {own} dstport {port} nolearning\nlink set dev {device} alias \"{mark}\"\n"
            ))?;
        }
    }
    let mut script = format!("link set dev {device} address {hardware} mtu {mtu}\n");
    if kernel_has_ipv6() {
        prepare_for_ipv6(device)?;
        script.push_str(&format!("link set dev {device} addrgenmode eui64\n"));
    }
    script.push_str(&format!("link set dev {device} up\n"));
    tools.ip(&script)
}

fn delete_tunnel(tools: &Tools, device: &str) -> Result<()> {
    let links = tools.ask_ip(&["link", "show"])?;
    match links.iter().find(|l| text(l, "ifname") == device) {
        None => Ok(()),
        // Without a mark it is ours as well, from a program that stopped
        // right after making it: the name is taken by nobody else.
        Some(l) if text(l, "ifalias").is_empty() || text(l, "ifalias").starts_with(ALIAS) => {
            tools.ip(&format!("link del dev {device}\n"))
        }
        Some(_) => Err(NetworkError::ForeignInterface {
            name: device.into(),
            reason: "it has the mark of somebody else".into(),
        }),
    }
}

/// The interface to a node that is in a network of ours; nothing when a
/// router is between.
fn neighbour_on(tools: &Tools, address: IpAddr) -> Result<Option<String>> {
    // An address that has no route at all is in no network of ours either.
    let Ok(routes) = tools.ask_ip(&["route", "get", &address.to_string()]) else {
        return Ok(None);
    };
    let direct = routes.iter().find(|r| {
        r.get("gateway").is_none() && r.get("via").is_none() && text(r, "type") != "local"
    });
    Ok(direct
        .map(|r| text(r, "dev").to_string())
        .filter(|d| !d.is_empty() && d != "lo"))
}

fn families() -> Vec<&'static str> {
    if kernel_has_ipv6() {
        vec!["-4", "-6"]
    } else {
        vec!["-4"]
    }
}

fn routes(tools: &Tools) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    for family in families() {
        all.extend(tools.ask_ip(&[family, "route", "show"])?);
    }
    Ok(all)
}

fn destination(route: &Value) -> Option<IpNet> {
    let destination = text(route, "dst");
    let net = destination.parse().ok();
    net.or_else(|| Some(destination.parse::<IpAddr>().ok()?.into()))
}

/// The metric of the routes of the network with this bridge. It tells them
/// from those of another one on the same node.
fn metric(bridge: &str) -> u64 {
    let hash = bridge.bytes().fold(0x811c_9dc5u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    0x4000_0000 | u64::from(hash >> 2)
}

fn our_routes(bridge: &str) -> String {
    format!("proto {ROUTE_PROTOCOL} metric {}", metric(bridge))
}

pub(crate) fn is_ours(route: &Value, bridge: &str) -> bool {
    text(route, "protocol") == ROUTE_PROTOCOL && route["metric"].as_u64() == Some(metric(bridge))
}

/// The networks this node is in, and its own addresses.
fn used_here(tools: &Tools, bridge: &Bridge) -> Result<Vec<(IpNet, String)>> {
    let mut used = Vec::new();
    for route in routes(tools)? {
        let device = text(&route, "dev");
        let connected = route.get("gateway").is_none() && route.get("via").is_none();
        let ours = device == bridge.name || is_ours(&route, &bridge.name);
        if !connected || device.is_empty() || ours || leads_nowhere(&route) {
            continue;
        }
        used.extend(destination(&route).map(|net| (net, format!("{net} on {device}"))));
    }
    for link in tools.ask_ip(&["address", "show"])? {
        let device = text(&link, "ifname");
        if device != bridge.name {
            let own = addresses(std::slice::from_ref(&link)).into_iter();
            let own = own.map(|a| a.addr());
            used.extend(own.map(|a| (a.into(), format!("the address {a} on {device}"))));
        }
    }
    Ok(used)
}

/// Some routes only say that there is nothing.
pub(crate) fn leads_nowhere(route: &Value) -> bool {
    matches!(
        text(route, "type"),
        "unreachable" | "blackhole" | "prohibit" | "throw"
    )
}

fn foreign_routes(tools: &Tools, bridge: &Bridge) -> Result<Vec<(IpNet, String)>> {
    let found = routes(tools)?;
    let others = found
        .iter()
        .filter(|r| !is_ours(r, &bridge.name) && text(r, "dev") != bridge.name);
    Ok(others
        .filter_map(|r| {
            let net = destination(r)?;
            let way = match text(r, "gateway") {
                "" => format!("{net} on {}", text(r, "dev")),
                gateway => format!("{net} via {gateway}"),
            };
            Some((net, way))
        })
        .collect())
}

fn overlap(one: &IpNet, other: &IpNet) -> bool {
    one.contains(other) || other.contains(one)
}

fn list(ranges: &[IpNet]) -> String {
    let ranges: Vec<String> = ranges.iter().map(|r| r.to_string()).collect();
    ranges.join(", ")
}
