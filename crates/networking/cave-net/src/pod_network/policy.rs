// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Network policies (networking.k8s.io/v1), compiled for the pods of a node.
//!
//! The compiled form is what the rules are written from and what a question
//! about a connection is answered from, so the two cannot disagree.
//!
//! A pod with policies for a direction is closed in that direction but for
//! what one of them lets through. What makes no sense in a policy lets nothing
//! through, and is named.

use super::types::PortProtocol;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::net::IpAddr;

/// What has to be known of the cluster to keep its policies. The parts have
/// the shape of the objects of Kubernetes, so a policy can be read from what
/// the API server says.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterState {
    #[serde(default)]
    pub namespaces: Vec<NamespaceInfo>,
    /// The pods of every node.
    #[serde(default)]
    pub pods: Vec<PodInfo>,
    #[serde(default)]
    pub policies: Vec<NetworkPolicy>,
}

impl ClusterState {
    /// The addresses that a pod had in the state before and has no more.
    /// Without policies it does not matter whose they are.
    pub(crate) fn addresses_that_moved(&self, before: &Self) -> Vec<IpAddr> {
        if self.policies.is_empty() && before.policies.is_empty() {
            return Vec::new();
        }
        let owners = |state| -> BTreeMap<IpAddr, (&str, &str)> {
            let pods = with_own_address(state);
            pods.flat_map(|p| p.ips.iter().map(move |ip| (*ip, (&*p.namespace, &*p.name))))
                .collect()
        };
        let now = owners(self);
        let mut moved = owners(before);
        moved.retain(|ip, owner| now.get(ip) != Some(owner));
        moved.into_keys().collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NamespaceInfo {
    pub name: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodInfo {
    pub namespace: String,
    pub name: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub ips: Vec<IpAddr>,
    /// The ports of all its containers.
    #[serde(default)]
    pub ports: Vec<ContainerPort>,
    /// `spec.hostNetwork`: it has the addresses of its node, and policies are
    /// not about it.
    #[serde(default)]
    pub host_network: bool,
    /// Its phase is `Succeeded` or `Failed`: its addresses may be those of
    /// another pod by now.
    #[serde(default)]
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerPort {
    #[serde(default)]
    pub name: Option<String>,
    pub container_port: u16,
    #[serde(default)]
    pub protocol: Option<Protocol>,
}

/// As Kubernetes writes it; TCP when it is not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Protocol {
    Tcp,
    Udp,
    Sctp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkPolicy {
    pub metadata: PolicyName,
    pub spec: NetworkPolicySpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyName {
    pub namespace: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicySpec {
    pub pod_selector: LabelSelector,
    /// `Ingress` and `Egress`. Without any it is about ingress, and about
    /// egress when it has rules for it.
    pub policy_types: Vec<String>,
    pub ingress: Vec<IngressRule>,
    pub egress: Vec<EgressRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngressRule {
    pub from: Vec<NetworkPolicyPeer>,
    pub ports: Vec<NetworkPolicyPort>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EgressRule {
    pub to: Vec<NetworkPolicyPeer>,
    pub ports: Vec<NetworkPolicyPort>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicyPeer {
    pub pod_selector: Option<LabelSelector>,
    pub namespace_selector: Option<LabelSelector>,
    pub ip_block: Option<IpBlock>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpBlock {
    pub cidr: String,
    #[serde(default)]
    pub except: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicyPort {
    pub port: Option<PortName>,
    pub end_port: Option<u16>,
    pub protocol: Option<Protocol>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PortName {
    Number(u16),
    Name(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelSelector {
    pub match_labels: BTreeMap<String, String>,
    pub match_expressions: Vec<LabelExpression>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelExpression {
    pub key: String,
    pub operator: String,
    #[serde(default)]
    pub values: Vec<String>,
}

/// Where the state of the cluster comes from: whoever watches the API server.
pub trait PolicySource: Send {
    /// The whole state, each time it has changed; nothing when it ends.
    fn next(&mut self) -> impl std::future::Future<Output = Option<ClusterState>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodRef {
    pub namespace: String,
    pub name: String,
}

/// A connection somebody asks about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub from: PodRef,
    pub to: PodRef,
    pub protocol: PortProtocol,
    pub port: u16,
}

/// The answer, from the rules that are loaded on this node. A node keeps the
/// policies of its own pods, so with a pod of another node it knows one half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict {
    /// Over every family that both pods have an address of.
    pub allowed: bool,
    /// The families one by one, for a policy can name blocks of one of them;
    /// nothing for a family that one of the pods does not have.
    pub ipv4: Option<bool>,
    pub ipv6: Option<bool>,
    /// The sender is on this node, and its policies for egress were asked.
    pub egress_checked: bool,
    /// The receiver is on this node, and its policies for ingress were asked.
    pub ingress_checked: bool,
}

impl From<PortProtocol> for Protocol {
    fn from(protocol: PortProtocol) -> Self {
        match protocol {
            PortProtocol::Tcp => Self::Tcp,
            PortProtocol::Udp => Self::Udp,
            PortProtocol::Sctp => Self::Sctp,
        }
    }
}

impl Protocol {
    fn keyword(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
            Self::Sctp => "sctp",
        }
    }
}

impl LabelSelector {
    /// An error for an operator that does not exist.
    fn matches(&self, labels: &BTreeMap<String, String>) -> Result<bool, String> {
        let mut all = self
            .match_labels
            .iter()
            .all(|(k, v)| labels.get(k) == Some(v));
        for e in &self.match_expressions {
            let value = labels.get(&e.key);
            let listed = value.is_some_and(|v| e.values.contains(v));
            all &= match e.operator.as_str() {
                "In" => listed,
                "NotIn" => !listed,
                "Exists" => value.is_some(),
                "DoesNotExist" => value.is_none(),
                other => return Err(format!("{other:?} is no operator of a selector")),
            };
        }
        Ok(all)
    }
}

impl NetworkPolicySpec {
    fn is_about(&self, direction: Direction) -> bool {
        let name = match direction {
            Direction::Ingress => "Ingress",
            Direction::Egress => "Egress",
        };
        if self.policy_types.is_empty() {
            return direction == Direction::Ingress || !self.egress.is_empty();
        }
        self.policy_types.iter().any(|t| t == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Direction {
    Ingress,
    Egress,
}

impl Direction {
    /// Where a packet names the peer of the pod.
    fn peer_side(self) -> &'static str {
        match self {
            Self::Ingress => "saddr",
            Self::Egress => "daddr",
        }
    }
}

/// A pod whose policies are kept here.
#[derive(Debug, Clone)]
pub(crate) struct LocalPod {
    pub(crate) namespace: String,
    pub(crate) name: String,
    pub(crate) ips: Vec<IpAddr>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Packet {
    pub(crate) from: IpAddr,
    pub(crate) to: IpAddr,
    pub(crate) protocol: PortProtocol,
    pub(crate) port: u16,
}

/// The policies as rules for addresses and ports.
#[derive(Debug, Default)]
pub(crate) struct Compiled {
    /// What each policy lets through, for each direction it is about.
    parts: BTreeMap<(Direction, usize), Vec<Rule>>,
    /// One list of policies for all pods that have the same ones. Of an empty
    /// list nothing is let through.
    groups: Vec<(Direction, Vec<usize>)>,
    /// The group of each address of a pod of this node.
    ingress: BTreeMap<IpAddr, usize>,
    egress: BTreeMap<IpAddr, usize>,
    pub(crate) problems: Vec<String>,
}

/// Lets a packet through when both match.
#[derive(Debug, Clone, PartialEq)]
struct Rule {
    peer: Peer,
    port: Port,
}

#[derive(Debug, Clone, PartialEq)]
enum Peer {
    Any,
    Addresses(BTreeSet<IpAddr>),
    Block { net: IpNet, except: Vec<IpNet> },
}

#[derive(Debug, Clone, PartialEq)]
enum Port {
    /// Every protocol, also those without ports.
    Any,
    Protocol(Protocol),
    Numbers(Protocol, Vec<(u16, u16)>),
    /// A name stands for another number in each pod that receives.
    Named(Protocol, BTreeSet<(IpAddr, u16)>),
}

impl Compiled {
    pub(crate) fn new(state: &ClusterState, local: &[LocalPod]) -> Self {
        let mut compiled = Self::default();
        let labels: BTreeMap<(&str, &str), &BTreeMap<String, String>> = state
            .pods
            .iter()
            .map(|p| ((p.namespace.as_str(), p.name.as_str()), &p.labels))
            .collect();
        // The other policies are the business of other nodes.
        let here: BTreeSet<&str> = local.iter().map(|p| p.namespace.as_str()).collect();
        let is_here = |p: &NetworkPolicy| here.contains(p.metadata.namespace.as_str());
        for (n, policy) in state.policies.iter().enumerate() {
            if !is_here(policy) {
                continue;
            }
            for direction in [Direction::Ingress, Direction::Egress] {
                if policy.spec.is_about(direction) {
                    let rules = compiled.rules_of(state, policy, direction);
                    compiled.parts.insert((direction, n), rules);
                }
            }
        }
        let mut groups = BTreeMap::new();
        for pod in local {
            let labels = labels.get(&(pod.namespace.as_str(), pod.name.as_str()));
            for direction in [Direction::Ingress, Direction::Egress] {
                let mut any = false;
                let mut own = Vec::new();
                for (n, policy) in state.policies.iter().enumerate() {
                    if policy.metadata.namespace != pod.namespace
                        || !policy.spec.is_about(direction)
                    {
                        continue;
                    }
                    any = true;
                    // A selector that makes no sense is for every pod.
                    if labels.is_some_and(|l| policy.spec.pod_selector.matches(l).unwrap_or(true)) {
                        own.push(n);
                    }
                }
                // A pod whose labels nobody has told yet could be meant by
                // any policy of its namespace, so it is closed until then.
                if own.is_empty() && (labels.is_some() || !any) {
                    continue;
                }
                let next = groups.len();
                let group = *groups.entry((direction, own)).or_insert(next);
                let addresses = match direction {
                    Direction::Ingress => &mut compiled.ingress,
                    Direction::Egress => &mut compiled.egress,
                };
                addresses.extend(pod.ips.iter().map(|ip| (*ip, group)));
            }
        }
        let mut in_order: Vec<_> = groups.into_iter().map(|(key, n)| (n, key)).collect();
        in_order.sort();
        compiled.groups = in_order.into_iter().map(|(_, key)| key).collect();
        for policy in state.policies.iter().filter(|p| is_here(p)) {
            if let Err(e) = policy.spec.pod_selector.matches(&BTreeMap::new()) {
                compiled.problem(policy, &e);
            }
        }
        compiled
    }

    fn problem(&mut self, policy: &NetworkPolicy, reason: &str) {
        let name = &policy.metadata;
        let text = format!("network policy {}/{}: {reason}", name.namespace, name.name);
        if !self.problems.contains(&text) {
            self.problems.push(text);
        }
    }

    fn rules_of(
        &mut self,
        state: &ClusterState,
        policy: &NetworkPolicy,
        direction: Direction,
    ) -> Vec<Rule> {
        let rules: Vec<(&[NetworkPolicyPeer], &[NetworkPolicyPort])> = match direction {
            Direction::Ingress => {
                let rules = policy.spec.ingress.iter();
                rules.map(|r| (&*r.from, &*r.ports)).collect()
            }
            Direction::Egress => {
                let rules = policy.spec.egress.iter();
                rules.map(|r| (&*r.to, &*r.ports)).collect()
            }
        };
        let mut compiled = Vec::new();
        for (peers, ports) in rules {
            let ports = ports_of(state, ports);
            for peer in self.peers_of(state, policy, peers) {
                for port in &ports {
                    compiled.push(Rule {
                        peer: peer.clone(),
                        port: port.clone(),
                    });
                }
            }
        }
        compiled
    }

    fn peers_of(
        &mut self,
        state: &ClusterState,
        policy: &NetworkPolicy,
        peers: &[NetworkPolicyPeer],
    ) -> Vec<Peer> {
        if peers.is_empty() {
            return vec![Peer::Any];
        }
        let mut addresses = BTreeSet::new();
        let mut compiled = Vec::new();
        for peer in peers {
            let found = match &peer.ip_block {
                Some(block) => block_of(block).map(|b| compiled.push(b)),
                None => pods_of(state, &policy.metadata.namespace, peer)
                    .map(|found| addresses.extend(found)),
            };
            if let Err(reason) = found {
                self.problem(policy, &reason);
            }
        }
        if !addresses.is_empty() {
            compiled.push(Peer::Addresses(addresses));
        }
        compiled
    }

    /// Whether the policies of the pods of this node let a packet begin a
    /// connection.
    pub(crate) fn lets_through(&self, packet: &Packet) -> bool {
        let allows = |group: Option<&usize>, peer: IpAddr| {
            let Some(group) = group else { return true };
            self.rules(*group).any(|r| r.matches(peer, packet))
        };
        packet.from == packet.to
            || (allows(self.egress.get(&packet.from), packet.to)
                && allows(self.ingress.get(&packet.to), packet.from))
    }

    fn rules(&self, group: usize) -> impl Iterator<Item = &Rule> {
        let (direction, policies) = &self.groups[group];
        policies.iter().flat_map(|n| &self.parts[&(*direction, *n)])
    }

    /// The chains for a table of the family `inet`, and what they need.
    ///
    /// Every address of a pod of this node is in the maps, also of those
    /// without policies, and what is not in them is dropped. While rules are
    /// exchanged a packet can still be in the old ones when their maps are
    /// empty already; it must not get through because nothing was found.
    pub(crate) fn write(&self, text: &mut String, bridge: &str, local: &[IpAddr]) {
        let mut sets = Sets::default();
        let mut chains = String::new();
        for (n, (direction, _)) in self.groups.iter().enumerate() {
            let _ = writeln!(chains, "	chain policy_{n} {{");
            let verdict = match direction {
                Direction::Ingress => "accept",
                Direction::Egress => "goto to_pods",
            };
            let mut written = BTreeSet::new();
            for rule in self.rules(n) {
                for line in rule.lines(*direction, &mut sets) {
                    // Policies often say the same.
                    if written.insert(line.clone()) {
                        let _ = writeln!(chains, "		{line}{verdict}");
                    }
                }
            }
            chains.push_str("		drop\n	}\n");
        }
        for (name, kind, elements) in sets.all() {
            let _ = writeln!(
                text,
                "	set {name} {{\n		type {kind}\n		elements = {{ {elements} }}\n	}}"
            );
        }

        let mut itself = String::new();
        let mut from_pods = String::new();
        let mut to_pods = String::new();
        for (family, ipv4) in [("ip", true), ("ip6", false)] {
            let own: Vec<&IpAddr> = local.iter().filter(|ip| ip.is_ipv4() == ipv4).collect();
            if own.is_empty() {
                continue;
            }
            let pairs: Vec<String> = own.iter().map(|ip| format!("{ip} . {ip}")).collect();
            let _ = writeln!(
                itself,
                "		{family} saddr . {family} daddr {{ {} }} accept",
                pairs.join(", ")
            );
            let map = |groups: &BTreeMap<IpAddr, usize>, open: &str| {
                let verdicts: Vec<String> = own
                    .iter()
                    .map(|ip| match groups.get(ip) {
                        Some(group) => format!("{ip} : goto policy_{group}"),
                        None => format!("{ip} : {open}"),
                    })
                    .collect();
                verdicts.join(", ")
            };
            let _ = writeln!(
                from_pods,
                "		{family} saddr vmap {{ {} }}",
                map(&self.egress, "goto to_pods")
            );
            let _ = writeln!(
                to_pods,
                "		{family} daddr vmap {{ {} }}",
                map(&self.ingress, "accept")
            );
        }
        // What the node itself sends to its pods passes none of them.
        let _ = write!(
            text,
            "	chain to_pods {{
		oifname != \"{bridge}\" accept
{to_pods}		drop
	}}
{chains}	chain from_pods {{
{from_pods}		drop
	}}
	chain policies_forward {{
		type filter hook forward priority 0; policy accept;
		ct state established,related accept
{itself}		iifname \"{bridge}\" goto from_pods
		oifname \"{bridge}\" goto to_pods
	}}
	chain policies_input {{
		type filter hook input priority 0; policy accept;
		iifname != \"{bridge}\" accept
		ct state established,related accept
		icmpv6 type {{ nd-neighbor-solicit, nd-neighbor-advert, nd-router-solicit, mld2-listener-report }} accept
		goto from_pods
	}}
"
        );
    }
}

impl Rule {
    fn matches(&self, peer: IpAddr, packet: &Packet) -> bool {
        let peer = match &self.peer {
            Peer::Any => true,
            Peer::Addresses(addresses) => addresses.contains(&peer),
            Peer::Block { net, except } => {
                net.contains(&peer) && !except.iter().any(|e| e.contains(&peer))
            }
        };
        let is = |protocol: Protocol| protocol == packet.protocol.into();
        let port = match &self.port {
            Port::Any => true,
            Port::Protocol(protocol) => is(*protocol),
            Port::Numbers(protocol, ranges) => {
                is(*protocol) && ranges.iter().any(|(a, b)| (*a..=*b).contains(&packet.port))
            }
            Port::Named(protocol, ports) => {
                is(*protocol) && ports.contains(&(packet.to, packet.port))
            }
        };
        peer && port
    }

    /// What the rule asks of a packet, as nftables has it: a line for each
    /// family it needs.
    fn lines(&self, direction: Direction, sets: &mut Sets) -> Vec<String> {
        let side = direction.peer_side();
        let mut lines = Vec::new();
        for (family, ipv4) in [("ip", true), ("ip6", false)] {
            let kind = if ipv4 { "ipv4_addr" } else { "ipv6_addr" };
            let nfproto = if ipv4 { "ipv4" } else { "ipv6" };
            let mut any_family = false;
            let peer = match &self.peer {
                Peer::Any => {
                    any_family = true;
                    String::new()
                }
                Peer::Addresses(addresses) => {
                    let own = addresses.iter().filter(|ip| ip.is_ipv4() == ipv4);
                    let own: Vec<String> = own.map(|ip| ip.to_string()).collect();
                    if own.is_empty() {
                        continue;
                    }
                    format!("{family} {side} @{} ", sets.name(kind, &own.join(", ")))
                }
                Peer::Block { net, .. } if net.addr().is_ipv4() != ipv4 => continue,
                Peer::Block { net, except } if !except.is_empty() => {
                    let left = left_of(net, except);
                    if left.is_empty() {
                        continue;
                    }
                    let set = sets.name(&format!("{kind}; flags interval"), &left.join(", "));
                    format!("{family} {side} @{set} ")
                }
                Peer::Block { net, .. } if net.prefix_len() == 0 => {
                    format!("meta nfproto {nfproto} ")
                }
                Peer::Block { net, .. } => format!("{family} {side} {net} "),
            };
            let port = match &self.port {
                Port::Any => String::new(),
                Port::Protocol(protocol) => format!("meta l4proto {} ", protocol.keyword()),
                Port::Numbers(protocol, ranges) => {
                    let ranges: Vec<String> = ranges
                        .iter()
                        .map(|(a, b)| {
                            if a == b {
                                a.to_string()
                            } else {
                                format!("{a}-{b}")
                            }
                        })
                        .collect();
                    format!("{} dport {{ {} }} ", protocol.keyword(), ranges.join(", "))
                }
                Port::Named(protocol, ports) => {
                    any_family = false;
                    let own = ports.iter().filter(|(ip, _)| ip.is_ipv4() == ipv4);
                    let own: Vec<String> = own.map(|(ip, port)| format!("{ip} . {port}")).collect();
                    if own.is_empty() {
                        continue;
                    }
                    let set = sets.name(&format!("{kind} . inet_service"), &own.join(", "));
                    format!("{family} daddr . {} dport @{set} ", protocol.keyword())
                }
            };
            lines.push(format!("{peer}{port}"));
            if any_family {
                break;
            }
        }
        lines
    }
}

/// The ranges of addresses that are left of a block without its exceptions, in
/// their order. Written like this, one lookup is enough for any number of
/// exceptions, and a lookup that finds nothing lets nothing through.
fn left_of(net: &IpNet, except: &[IpNet]) -> Vec<String> {
    let number = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => u128::from(u32::from(ip)),
        IpAddr::V6(ip) => u128::from(ip),
    };
    let address = |number: u128| match net {
        // Every number is between two addresses of the block.
        IpNet::V4(_) => IpAddr::from((number as u32).to_be_bytes()),
        IpNet::V6(_) => IpAddr::from(number.to_be_bytes()),
    };
    let mut ranges = Vec::new();
    let mut add = |first: u128, last: u128| {
        let (first, last) = (address(first), address(last));
        ranges.push(if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        });
    };
    let end = number(net.broadcast());
    let mut gone: Vec<(u128, u128)> = except
        .iter()
        .map(|e| (number(e.network()), number(e.broadcast())))
        .collect();
    gone.sort_unstable();
    let mut next = number(net.network());
    for (first, last) in gone {
        if last < next {
            continue;
        }
        if first > end {
            break;
        }
        if first > next {
            add(next, first - 1);
        }
        if last >= end {
            return ranges;
        }
        next = last + 1;
    }
    add(next, end);
    ranges
}

/// Sets of addresses by what is in them; many rules mean the same pods.
#[derive(Default)]
struct Sets(BTreeMap<(String, String), usize>);

impl Sets {
    fn name(&mut self, kind: &str, elements: &str) -> String {
        let next = self.0.len();
        let number = self.0.entry((kind.into(), elements.into())).or_insert(next);
        format!("pods_{number}")
    }

    fn all(&self) -> impl Iterator<Item = (String, &str, &str)> {
        self.0
            .iter()
            .map(|((kind, elements), n)| (format!("pods_{n}"), kind.as_str(), elements.as_str()))
    }
}

fn block_of(block: &IpBlock) -> Result<Peer, String> {
    let parse = |text: &String| {
        text.parse::<IpNet>()
            .map(|net| net.trunc())
            .map_err(|_| format!("{text:?} is not a block of addresses"))
    };
    let net = parse(&block.cidr)?;
    let except: Vec<IpNet> = block.except.iter().map(parse).collect::<Result<_, _>>()?;
    Ok(Peer::Block {
        net,
        except: IpNet::aggregate(&except)
            .into_iter()
            .filter(|e| e.addr().is_ipv4() == net.addr().is_ipv4())
            .collect(),
    })
}

/// The addresses of the pods a peer means.
fn pods_of(
    state: &ClusterState,
    policy_namespace: &str,
    peer: &NetworkPolicyPeer,
) -> Result<BTreeSet<IpAddr>, String> {
    if peer.pod_selector.is_none() && peer.namespace_selector.is_none() {
        return Err("a peer selects nothing".into());
    }
    let mut namespaces = BTreeSet::new();
    match &peer.namespace_selector {
        None => {
            namespaces.insert(policy_namespace);
        }
        Some(selector) => {
            selector.matches(&BTreeMap::new())?;
            for namespace in &state.namespaces {
                if selector.matches(&namespace.labels)? {
                    namespaces.insert(namespace.name.as_str());
                }
            }
        }
    }
    let everything = LabelSelector::default();
    let selector = peer.pod_selector.as_ref().unwrap_or(&everything);
    selector.matches(&BTreeMap::new())?;
    let mut addresses = BTreeSet::new();
    for pod in with_own_address(state) {
        if namespaces.contains(pod.namespace.as_str()) && selector.matches(&pod.labels)? {
            addresses.extend(&pod.ips);
        }
    }
    Ok(addresses)
}

fn with_own_address(state: &ClusterState) -> impl Iterator<Item = &PodInfo> {
    let pods = state.pods.iter();
    pods.filter(|p| !p.host_network && !p.finished)
}

fn ports_of(state: &ClusterState, ports: &[NetworkPolicyPort]) -> Vec<Port> {
    if ports.is_empty() {
        return vec![Port::Any];
    }
    let mut numbers: BTreeMap<Protocol, Vec<(u16, u16)>> = BTreeMap::new();
    let mut named: BTreeMap<Protocol, BTreeSet<(IpAddr, u16)>> = BTreeMap::new();
    let mut compiled = Vec::new();
    for port in ports {
        let protocol = port.protocol.unwrap_or(Protocol::Tcp);
        match &port.port {
            None => compiled.push(Port::Protocol(protocol)),
            Some(PortName::Number(first)) => {
                let last = port.end_port.unwrap_or(*first);
                if last >= *first {
                    numbers.entry(protocol).or_default().push((*first, last));
                }
            }
            Some(PortName::Name(name)) => {
                let found = named.entry(protocol).or_default();
                for pod in with_own_address(state) {
                    for p in &pod.ports {
                        let same = p.name.as_ref() == Some(name)
                            && p.protocol.unwrap_or(Protocol::Tcp) == protocol;
                        if same {
                            found.extend(pod.ips.iter().map(|ip| (*ip, p.container_port)));
                        }
                    }
                }
            }
        }
    }
    for (protocol, ranges) in numbers {
        compiled.push(Port::Numbers(protocol, without_overlap(ranges)));
    }
    for (protocol, ports) in named {
        compiled.push(Port::Named(protocol, ports));
    }
    compiled
}

fn without_overlap(mut ranges: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    ranges.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::new();
    for (first, last) in ranges {
        match merged.last_mut() {
            Some(before) if first <= before.1 => before.1 = before.1.max(last),
            _ => merged.push((first, last)),
        }
    }
    merged
}
