// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The bridge of the node and the wires from it to the pods.
//!
//! A pod reaches only the node, which passes on what is for another pod: its
//! frames have to be for the gateway (see `rules`), and broadcasts go to no
//! other port. So every packet of a pod is a routed one, seen by the rules and
//! by the tracking of connections of the node. The ports are not `isolated`,
//! which looks like the same thing: with br_netfilter the kernel itself moves
//! a packet for a mapped port from one port of the bridge to the other.
//!
//! The bridge learns nothing and guesses nothing: each port has one fixed
//! hardware address, and a frame for an unknown address goes to no pod. So a
//! pod gets the frames that are for it and broadcasts, not those of others.

use super::error::{NetworkError, Result};
use super::netns::NetNs;
use super::nodes::{self, Others, Tunnel};
use super::policy::Compiled;
use super::range::Range;
use super::rules::{self, RuleSettings};
use super::tools::Tools;
use super::types::{Attachment, AttachmentState, PortProtocol};
use ipnet::IpNet;
use serde_json::Value;
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};

/// The mark on the bridge that says it is ours.
pub(crate) const ALIAS: &str = "cave-net";
/// Without a way out of the node there is nothing to take the MTU from.
const USUAL_MTU: u32 = 1500;
/// How long a pod waits for its interface to come up.
const UP_WITHIN: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub(crate) struct Bridge {
    pub(crate) name: String,
    pub(crate) ranges: Vec<Range>,
    pub(crate) mtu: Option<u32>,
    pub(crate) masquerade: bool,
    pub(crate) no_masquerade_to: Vec<IpNet>,
    /// The number of the data folder that it belongs to.
    pub(crate) owner: String,
    pub(crate) tunnel: Tunnel,
    pub(crate) tunnel_port: u16,
}

impl Bridge {
    /// Brings the bridge, its addresses and the settings of the kernel to
    /// what they have to be; what is right already is not touched.
    /// `alone` when no plugins give out addresses: what those have on the node
    /// may have the same range.
    pub(crate) fn ensure(&self, tools: &Tools, alone: bool) -> Result<()> {
        tools.check()?;
        if self.ranges.is_empty() {
            return Err(NetworkError::Settings(
                "the bridge needs a pod range, for IPv4, for IPv6 or for both".into(),
            ));
        }
        let name = &self.name;
        let with_ipv6 = self.ranges.iter().any(|r| !r.is_ipv4());
        if with_ipv6 && !kernel_has_ipv6() {
            return Err(NetworkError::Settings(
                "this kernel has no IPv6, so there can be no IPv6 pod range".into(),
            ));
        }
        if alone {
            self.check_overlap(tools)?;
        }
        let mtu = self.mtu(tools)?;
        let gateways: Vec<IpAddr> = self.ranges.iter().map(Range::gateway).collect();
        let hardware = rules::hardware_address(&gateways);

        let links = tools.ask_ip(&["link", "show"])?;
        match links.iter().find(|l| text(l, "ifname") == name) {
            None => tools.ip(&format!(
                "link add name {name} address {hardware} mtu {mtu} type bridge stp_state 0 forward_delay 0 mcast_snooping 0\n"
            ))?,
            Some(link) => self.check_ours(tools, link, &links)?,
        }
        tools.ip(&format!(
            "link set dev {name} alias {}\nlink set dev {name} address {hardware} mtu {mtu}\n",
            self.mark()
        ))?;
        if with_ipv6 {
            prepare_for_ipv6(name)?;
        }
        self.ensure_addresses(tools)?;
        self.ensure_forwarding(with_ipv6)
    }

    /// What the bridge has as its alias.
    fn mark(&self) -> String {
        format!("{ALIAS}-{}", self.owner)
    }

    /// The first version left the number out.
    fn is_our_mark(&self, mark: &str) -> bool {
        mark == self.mark() || mark == ALIAS
    }

    /// An error when there is a bridge of this name that belongs to somebody
    /// else. To be asked before anything is taken away.
    pub(crate) fn check_owner(&self, tools: &Tools) -> Result<()> {
        let links = tools.ask_ip(&["link", "show"])?;
        match links.iter().find(|l| text(l, "ifname") == self.name) {
            Some(link) => self.check_ours(tools, link, &links),
            None => Ok(()),
        }
    }

    fn check_ours(&self, tools: &Tools, link: &Value, links: &[Value]) -> Result<()> {
        let foreign = |reason: String| {
            Err(NetworkError::ForeignInterface {
                name: self.name.clone(),
                reason,
            })
        };
        // Details of this one only: about some kinds of interfaces the `ip` of
        // some distributions writes JSON that cannot be read.
        let details = tools.ask_ip(&["-details", "link", "show", "dev", &self.name])?;
        let kind = details.iter().map(|l| &l["linkinfo"]["info_kind"]);
        if !kind.into_iter().any(|k| k == "bridge") {
            return foreign("it is not a bridge".into());
        }
        let mark = text(link, "ifalias");
        if self.is_our_mark(mark) {
            return Ok(());
        }
        if mark.starts_with(ALIAS) {
            return foreign(format!(
                "it belongs to a pod network with another data folder; if that is gone for good, take it away with: ip link del {}",
                self.name
            ));
        }
        // Without the mark it may still be ours, from a program that stopped
        // right after making it. Then nothing is connected to it.
        if links.iter().any(|l| text(l, "master") == self.name) {
            return foreign("it is a bridge that others use".into());
        }
        Ok(())
    }

    fn ensure_addresses(&self, tools: &Tools) -> Result<()> {
        let name = &self.name;
        let wanted: Vec<IpNet> = self
            .ranges
            .iter()
            .map(|r| r.with_prefix(r.gateway()))
            .collect();
        let mut script = String::new();
        for address in addresses(&tools.ask_ip(&["address", "show", "dev", name])?) {
            if !wanted.contains(&address) {
                script.push_str(&format!("address del {address} dev {name}\n"));
            }
        }
        for address in wanted {
            // Nobody else can have it, and a bridge without ports would never
            // finish asking around.
            let nodad = if address.addr().is_ipv6() {
                " nodad"
            } else {
                ""
            };
            script.push_str(&format!("address replace {address} dev {name}{nodad}\n"));
        }
        script.push_str(&format!("link set dev {name} up\n"));
        tools.ip(&script)
    }

    fn ensure_forwarding(&self, with_ipv6: bool) -> Result<()> {
        if self.ranges.iter().any(Range::is_ipv4) {
            set_sysctl("ipv4/ip_forward", "1")?;
        }
        if !with_ipv6 || sysctl("ipv6/conf/all/forwarding")? == "1" {
            return Ok(());
        }
        // A node that forwards stops listening to the router it has its own
        // address and default route from, unless it is told to go on (2).
        let conf = Path::new("/proc/sys/net/ipv6/conf");
        for interface in std::fs::read_dir(conf).map_err(NetworkError::io("list interfaces"))? {
            let interface = interface.map_err(NetworkError::io("list interfaces"))?;
            let interface = interface.file_name().to_string_lossy().into_owned();
            let key = format!("ipv6/conf/{interface}/accept_ra");
            // One that has just gone needs nothing.
            if interface != self.name && sysctl(&key).is_ok_and(|v| v == "1") {
                set_sysctl(&key, "2")?;
            }
        }
        set_sysctl("ipv6/conf/all/forwarding", "1")
    }

    /// A pod range must not hide a network the node is in, nor have an address
    /// of the node in it.
    fn check_overlap(&self, tools: &Tools) -> Result<()> {
        let mut routes = tools.ask_ip(&["-4", "route", "show"])?;
        if kernel_has_ipv6() {
            routes.extend(tools.ask_ip(&["-6", "route", "show"])?);
        }
        let mut used: Vec<(IpNet, String)> = Vec::new();
        for route in &routes {
            let destination = text(route, "dst");
            let device = text(route, "dev");
            // Routes to other nodes are ours, and brought up to date later.
            if device == self.name
                || nodes::leads_nowhere(route)
                || nodes::is_ours(route, &self.name)
            {
                continue;
            }
            let net = destination.parse::<IpNet>().ok().or_else(|| {
                let address: IpAddr = destination.parse().ok()?;
                Some(address.into())
            });
            let Some(net) = net else { continue };
            let connected = route.get("gateway").is_none() && !device.is_empty();
            let around = self.ranges.iter().any(|r| net.contains(&r.net()));
            if connected || !around {
                used.push((net, format!("{destination} on {device}")));
            }
        }
        let links = tools.ask_ip(&["address", "show"])?;
        for link in links.iter().filter(|l| text(l, "ifname") != self.name) {
            for address in addresses(std::slice::from_ref(link)) {
                let address = address.addr();
                let device = text(link, "ifname");
                used.push((address.into(), format!("the address {address} on {device}")));
            }
        }
        for range in &self.ranges {
            let overlaps = |net: &IpNet| range.net().contains(net) || net.contains(&range.net());
            if let Some((_, route)) = used.iter().find(|(net, _)| overlaps(net)) {
                return Err(NetworkError::RangeOverlaps {
                    range: range.to_string(),
                    route: route.clone(),
                });
            }
        }
        Ok(())
    }

    /// Puts interfaces that lead to pods back on the bridge, after somebody has
    /// deleted it.
    pub(crate) fn reconnect(&self, tools: &Tools, attachments: &[Attachment]) -> Result<()> {
        let links = tools.ask_ip(&["link", "show"])?;
        for attachment in attachments {
            let port = rules::port_name(&self.name, attachment);
            let link = links.iter().find(|l| text(l, "ifname") == port);
            if link.is_none_or(|l| text(l, "master") == self.name) {
                continue;
            }
            tools.ip(&format!(
                "link set dev {port} master {}\n{}",
                self.name,
                port_settings(&port)
            ))?;
            tools.bridge(&fixed_address(attachment, &port))?;
            tools.ip(&format!("link set dev {port} up\n"))?;
        }
        Ok(())
    }

    /// The pods that are attached and have no wire to the bridge.
    pub(crate) fn disconnected(
        &self,
        tools: &Tools,
        attachments: &[Attachment],
    ) -> Result<Vec<String>> {
        let links = tools.ask_ip(&["link", "show"])?;
        let connected = |a: &Attachment| {
            let port = rules::port_name(&self.name, a);
            let mut links = links.iter();
            links.any(|l| text(l, "ifname") == port && text(l, "master") == self.name && is_up(l))
        };
        let attached = attachments
            .iter()
            .filter(|a| a.state == AttachmentState::Attached);
        Ok(attached
            .filter(|a| !connected(a))
            .map(|a| a.pod.full_name())
            .collect())
    }

    pub(crate) fn mtu(&self, tools: &Tools) -> Result<u32> {
        if let Some(mtu) = self.mtu {
            return Ok(mtu);
        }
        let mut families = vec!["-4"];
        if kernel_has_ipv6() {
            families.push("-6");
        }
        for family in families {
            let routes = tools.ask_ip(&[family, "route", "show", "default"])?;
            let Some(device) = routes
                .iter()
                .map(|r| text(r, "dev"))
                .find(|d| !d.is_empty())
            else {
                continue;
            };
            let links = tools.ask_ip(&["link", "show", "dev", device])?;
            let mtu = links.iter().find_map(|l| l["mtu"].as_u64());
            if let Some(mtu) = mtu.and_then(|m| u32::try_from(m).ok()) {
                return Ok(mtu);
            }
        }
        Ok(USUAL_MTU)
    }

    /// The names of the interfaces that lead to pods, attached or left over.
    pub(crate) fn ports(&self, tools: &Tools) -> Result<Vec<String>> {
        let links = tools.ask_ip(&["link", "show"])?;
        Ok(links
            .iter()
            .map(|l| text(l, "ifname"))
            .filter(|name| rules::is_port_name(&self.name, name))
            .map(String::from)
            .collect())
    }

    /// Whether the wire to a pod is there and complete.
    pub(crate) fn is_wired(
        &self,
        tools: &Tools,
        attachment: &Attachment,
        ns: &NetNs,
    ) -> Result<bool> {
        let port = rules::port_name(&self.name, attachment);
        let links = tools.ask_ip(&["link", "show"])?;
        let Some(link) = links.iter().find(|l| text(l, "ifname") == port) else {
            return Ok(false);
        };
        if text(link, "master") != self.name || !is_up(link) {
            return Ok(false);
        }
        let (inside, routes) = ns.inside(|| {
            let mut routes = tools.ask_ip(&["-4", "route", "show", "default"])?;
            if kernel_has_ipv6() {
                routes.extend(tools.ask_ip(&["-6", "route", "show", "default"])?);
            }
            Ok((tools.ask_ip(&["address", "show"])?, routes))
        })?;
        let interface = inside
            .iter()
            .find(|l| text(l, "ifname") == attachment.interface);
        let Some(interface) = interface else {
            return Ok(false);
        };
        let have = addresses(std::slice::from_ref(interface));
        let mac = rules::hardware_address(&attachment.pod_ips());
        Ok(link["ifindex"] == interface["link_index"]
            && is_up(interface)
            && text(interface, "address") == mac
            && attachment.addresses.iter().all(|a| have.contains(a))
            && attachment.gateways.iter().all(|gateway| {
                let gateway = gateway.to_string();
                routes.iter().any(|r| text(r, "gateway") == gateway)
            }))
    }

    /// Lays the wire to a pod. `load_rules` runs between the two halves, so
    /// that the rules for the pod are there before its interface is up.
    pub(crate) fn wire(
        &self,
        tools: &Tools,
        attachment: &Attachment,
        ns: &NetNs,
        load_rules: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let bridge = &self.name;
        let interface = &attachment.interface;
        let port = rules::port_name(bridge, attachment);
        let mac = rules::hardware_address(&attachment.pod_ips());
        self.unwire(tools, attachment)?;
        ns.inside(|| {
            let links = tools.ask_ip(&["link", "show"])?;
            if links.iter().any(|l| text(l, "ifname") == interface) {
                return Err(NetworkError::BadPod(format!(
                    "its network namespace already has an interface {interface}"
                )));
            }
            Ok(())
        })?;
        let mtu = tools
            .ask_ip(&["link", "show", "dev", bridge])?
            .iter()
            .find_map(|l| l["mtu"].as_u64())
            .unwrap_or(u64::from(USUAL_MTU));

        let mut script = format!(
            "link add name {port} mtu {mtu} master {bridge} type veth peer name {interface} address {mac} mtu {mtu} netns {}\n",
            ns.path_for_programs()
        );
        script.push_str(&format!(
            "link set dev {port} alias {}\n",
            attachment.pod.container_id
        ));
        if kernel_has_ipv6() {
            script.push_str(&format!("link set dev {port} addrgenmode none\n"));
        }
        // Hairpin: with br_netfilter a pod that calls its own mapped port gets
        // the frame back through the port it came from.
        script.push_str(&port_settings(&port));
        tools.ip(&script)?;
        tools.bridge(&fixed_address(attachment, &port))?;
        load_rules()?;

        ns.inside(|| {
            if attachment.addresses.iter().any(|a| a.addr().is_ipv6()) {
                prepare_for_ipv6(interface)?;
            }
            let mut script = String::from("link set dev lo up\n");
            for address in &attachment.addresses {
                let nodad = if address.addr().is_ipv6() {
                    " nodad"
                } else {
                    ""
                };
                script.push_str(&format!(
                    "address add {address} dev {interface} noprefixroute{nodad}\n"
                ));
            }
            if kernel_has_ipv6() {
                script.push_str(&format!("link set dev {interface} addrgenmode eui64\n"));
            }
            script.push_str(&format!("link set dev {interface} up\n"));
            // The other pods are not on this wire, they are behind the gateway.
            for gateway in &attachment.gateways {
                let alone = IpNet::from(*gateway);
                script.push_str(&format!("route add {alone} dev {interface}\n"));
                script.push_str(&format!(
                    "route add default via {gateway} dev {interface}\n"
                ));
            }
            tools.ip(&script)
        })?;
        tools.ip(&format!("link set dev {port} up\n"))?;
        self.wait_for(tools, &port)
    }

    /// The kernel works off the news that an interface is up in a queue for
    /// the whole machine, some of it once a second only. Until then nothing
    /// goes through the interface, and the pod would not be ready.
    fn wait_for(&self, tools: &Tools, port: &str) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < UP_WITHIN {
            let links = tools.ask_ip(&["link", "show"])?;
            let is_up = |name: &str| {
                let link = links.iter().find(|l| text(l, "ifname") == name);
                link.is_some_and(|l| text(l, "operstate") == "UP")
            };
            if is_up(port) && is_up(&self.name) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        tracing::warn!(interface = %port, "the interface of a pod did not come up in time");
        Ok(())
    }

    pub(crate) fn unwire(&self, tools: &Tools, attachment: &Attachment) -> Result<()> {
        self.delete_port(tools, &rules::port_name(&self.name, attachment))
    }

    /// Deletes an interface that leads to a pod, and with it its other end.
    pub(crate) fn delete_port(&self, tools: &Tools, port: &str) -> Result<()> {
        let is_there = || Ok(self.ports(tools)?.iter().any(|p| p == port));
        if !is_there()? {
            return Ok(());
        }
        match tools.ip(&format!("link del dev {port}\n")) {
            // It goes by itself when the namespace of the pod goes.
            Err(_) if !is_there()? => Ok(()),
            other => other,
        }
    }

    pub(crate) fn rules(
        &self,
        attachments: &[Attachment],
        policies: &Compiled,
        others: &Others,
    ) -> String {
        let settings = RuleSettings {
            bridge: &self.name,
            ranges: &self.ranges,
            masquerade: self.masquerade,
            no_masquerade_to: &self.no_masquerade_to,
            others,
            tunnel_port: self.tunnel_port,
        };
        rules::load(&settings, attachments, policies)
    }

    /// A client that keeps sending datagrams keeps its flow, and with it the
    /// decision where it leads. Flows to a port of the node from before the
    /// port led to this pod are forgotten.
    pub(crate) fn forget_flows_to_ports(
        &self,
        tools: &Tools,
        attachment: &Attachment,
    ) -> Result<()> {
        let ports: Vec<_> = udp_ports(attachment).collect();
        if ports.is_empty() {
            return Ok(());
        }
        let own = addresses(&tools.ask_ip(&["address", "show"])?);
        for port in ports {
            let number = port.host_port.to_string();
            for address in own.iter().map(IpNet::addr).filter(|a| !a.is_loopback()) {
                if !port.covers(address.is_ipv4()) || port.only_on().is_some_and(|a| a != address) {
                    continue;
                }
                let family = conntrack_family(address);
                let address = address.to_string();
                tools.forget_flows(&[
                    "-p",
                    "udp",
                    "-f",
                    family,
                    "--orig-dst",
                    &address,
                    "--orig-port-dst",
                    &number,
                    "--reply-src",
                    &address,
                ]);
            }
        }
        Ok(())
    }

    /// Datagrams to the mapped ports of a pod are led anew.
    pub(crate) fn forget_flows_to_pod(&self, tools: &Tools, attachment: &Attachment) {
        if udp_ports(attachment).next().is_none() {
            return;
        }
        for ip in attachment.pod_ips() {
            let (family, ip) = (conntrack_family(ip), ip.to_string());
            tools.forget_flows(&["-p", "udp", "-f", family, "--reply-src", &ip]);
        }
    }

    /// Takes away the bridge and the rules, whichever of them is there.
    pub(crate) fn remove(&self, tools: &Tools) -> Result<()> {
        nodes::remove(tools, self)?;
        let there = tools.tables_there(&rules::table_name(&self.name), &rules::FAMILIES)?;
        if !there.is_empty() {
            tools.nft(&rules::unload(&self.name, &there))?;
        }
        let links = tools.ask_ip(&["link", "show"])?;
        let ours =
            |l: &Value| text(l, "ifname") == self.name && self.is_our_mark(text(l, "ifalias"));
        if links.iter().any(ours) {
            tools.ip(&format!("link del dev {}\n", self.name))?;
        }
        Ok(())
    }

    /// Chains of others that drop what is forwarded, by default or with their
    /// last rule. A packet has to pass every table, so rules of ours cannot
    /// let it through.
    pub(crate) fn dropping_chains(&self, tools: &Tools) -> Result<Vec<String>> {
        let answer = tools.nft_ruleset()?;
        let objects = answer["nftables"].as_array().cloned().unwrap_or_default();
        let ends_with_no = |chain: &Value| {
            let mut rules = objects.iter().map(|o| &o["rule"]).rev();
            let last = rules.find(|r| {
                ["family", "table"].iter().all(|k| r[k] == chain[k]) && r["chain"] == chain["name"]
            });
            let statements = last.and_then(|r| r["expr"].as_array());
            statements.is_some_and(|all| {
                let is = |s: &Value, names: &[&str]| names.iter().any(|n| s.get(n).is_some());
                all.iter()
                    .all(|s| is(s, &["counter", "log", "reject", "drop"]))
                    && all.iter().any(|s| is(s, &["reject", "drop"]))
            })
        };
        Ok(objects
            .iter()
            .map(|o| &o["chain"])
            .filter(|c| {
                c["hook"] == "forward" && matches!(text(c, "family"), "ip" | "ip6" | "inet")
            })
            .filter(|c| c["policy"] == "drop" || ends_with_no(c))
            .map(|c| {
                format!(
                    "the firewall chain {} {} {} drops forwarded packets unless a rule lets them \
                     through: pods reach the outside, and mapped ports are reached from there, \
                     only when it accepts {}",
                    text(c, "family"),
                    text(c, "table"),
                    text(c, "name"),
                    self.name
                )
            })
            .collect())
    }
}

fn port_settings(port: &str) -> String {
    format!("link set dev {port} type bridge_slave hairpin on flood off bcast_flood off mcast_flood off learning off\n")
}

fn fixed_address(attachment: &Attachment, port: &str) -> String {
    let mac = rules::hardware_address(&attachment.pod_ips());
    format!("fdb replace {mac} dev {port} master static\n")
}

pub(crate) fn kernel_has_ipv6() -> bool {
    Path::new("/proc/sys/net/ipv6").exists()
}

fn udp_ports(attachment: &Attachment) -> impl Iterator<Item = &super::types::PortMapping> {
    let ports = attachment.pod.ports.iter();
    ports.filter(|p| p.protocol == PortProtocol::Udp)
}

/// Whatever goes on of a pod that is gone does not concern the next one with
/// its address.
pub(crate) fn forget_flows_of(tools: &Tools, ips: &[IpAddr]) {
    // To forget the flows of one address means to go through all there are.
    const FEW: usize = 4;
    let some = (ips.len() > FEW).then(|| {
        let families = [true, false].map(|v4| ips.iter().find(|ip| ip.is_ipv4() == v4));
        let families: Vec<_> = families.into_iter().flatten().collect();
        tools.addresses_with_flows(families.into_iter().map(|ip| conntrack_family(*ip)))
    });
    let some = some.flatten();
    let has_none = |ip: &IpAddr| some.as_ref().is_some_and(|some| !some.contains(ip));
    for ip in ips.iter().filter(|ip| !has_none(ip)) {
        let (family, ip) = (conntrack_family(*ip), ip.to_string());
        for side in ["--orig-src", "--reply-src"] {
            tools.forget_flows(&["-f", family, side, &ip]);
        }
    }
}

fn conntrack_family(ip: IpAddr) -> &'static str {
    if ip.is_ipv4() {
        "ipv4"
    } else {
        "ipv6"
    }
}

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn is_up(link: &Value) -> bool {
    link["flags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|f| f == "UP"))
}

/// The addresses in an answer of `ip address`, without the link-local ones
/// the kernel makes itself.
pub(crate) fn addresses(links: &[Value]) -> Vec<IpNet> {
    links
        .iter()
        .filter_map(|l| l["addr_info"].as_array())
        .flatten()
        .filter(|a| text(a, "scope") != "link")
        .filter_map(|a| {
            let address = text(a, "local").parse().ok()?;
            let prefix = u8::try_from(a["prefixlen"].as_u64()?).ok()?;
            IpNet::new(address, prefix).ok()
        })
        .collect()
}

/// Before an interface is up: its addresses come from us and from no router.
/// Nobody else on the bridge can have them, so they need no second of asking
/// around, in which the kernel could not look for a neighbour.
pub(crate) fn prepare_for_ipv6(interface: &str) -> Result<()> {
    set_sysctl(&format!("ipv6/conf/{interface}/disable_ipv6"), "0")?;
    set_sysctl(&format!("ipv6/conf/{interface}/accept_ra"), "0")?;
    set_sysctl(&format!("ipv6/conf/{interface}/accept_dad"), "0")
}

/// Settings of the kernel for the network namespace of the calling thread.
fn sysctl(key: &str) -> Result<String> {
    let path = Path::new("/proc/sys/net").join(key);
    let value = std::fs::read_to_string(&path)
        .map_err(NetworkError::io(format!("read {}", path.display())))?;
    Ok(value.trim().to_string())
}

fn set_sysctl(key: &str, value: &str) -> Result<()> {
    if sysctl(key)? == value {
        return Ok(());
    }
    let path = Path::new("/proc/sys/net").join(key);
    std::fs::write(&path, value).map_err(NetworkError::io(format!(
        "set {} to {value}",
        path.display()
    )))
}
