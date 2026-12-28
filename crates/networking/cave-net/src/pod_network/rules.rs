// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The nftables rules, as a function of the pods that are attached.
//!
//! There are two tables of ours, one for routed packets and one for the
//! frames of the bridge. They are always loaded whole and in one step, so
//! what is loaded never depends on what was there before.

use super::nodes::Others;
use super::policy::Compiled;
use super::range::Range;
use super::types::{Attachment, AttachmentState};
use ipnet::IpNet;
use std::fmt::Write;
use std::net::{IpAddr, Ipv6Addr};

pub(crate) struct RuleSettings<'a> {
    pub(crate) bridge: &'a str,
    pub(crate) ranges: &'a [Range],
    pub(crate) masquerade: bool,
    pub(crate) no_masquerade_to: &'a [IpNet],
    pub(crate) others: &'a Others,
    pub(crate) tunnel_port: u16,
}

pub(crate) fn table_name(bridge: &str) -> String {
    format!("{bridge}_pods")
}

/// The interface on the bridge that leads to a pod. Its name comes from the
/// address of the pod, which no other pod of the node has.
pub(crate) fn port_name(bridge: &str, attachment: &Attachment) -> String {
    let ips = attachment.pod_ips();
    let number = match ips.iter().find(|ip| ip.is_ipv4()).or(ips.first()) {
        Some(IpAddr::V4(ip)) => u32::from(*ip),
        // The range uses the first 2^32 addresses, so these bits are all.
        Some(IpAddr::V6(ip)) => u128::from(*ip) as u32,
        None => 0,
    };
    format!("{}{number:08x}", port_prefix(bridge))
}

pub(crate) fn port_prefix(bridge: &str) -> String {
    format!("{bridge}p")
}

pub(crate) fn is_port_name(bridge: &str, name: &str) -> bool {
    name.strip_prefix(&port_prefix(bridge))
        .is_some_and(|n| n.len() == 8 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The hardware address that goes with an address, so that a neighbour who
/// remembers it is right also when the address has moved on to another pod.
/// The scheme for IPv4 is that of the CNI plugins (pkg/utils/hwaddr,
/// Apache-2.0).
pub(crate) fn hardware_address(ips: &[IpAddr]) -> String {
    let tail = match ips.iter().find(|ip| ip.is_ipv4()).or(ips.first()) {
        Some(IpAddr::V4(ip)) => ip.octets(),
        Some(IpAddr::V6(ip)) => (u128::from(*ip) as u32).to_be_bytes(),
        None => [0; 4],
    };
    let [a, b, c, d] = tail;
    format!("0a:58:{a:02x}:{b:02x}:{c:02x}:{d:02x}")
}

/// The link-local address the kernel makes from a hardware address.
fn link_local(ips: &[IpAddr]) -> Ipv6Addr {
    link_local_of(&hardware_address(ips))
}

pub(crate) fn link_local_of(mac: &str) -> Ipv6Addr {
    let mut octets = mac
        .split(':')
        .map(|part| u8::from_str_radix(part, 16).unwrap_or(0));
    let mut next = || octets.next().unwrap_or(0);
    let [a, b, c, d, e, f] = [next(), next(), next(), next(), next(), next()];
    Ipv6Addr::from([
        0xfe,
        0x80,
        0,
        0,
        0,
        0,
        0,
        0,
        a ^ 2,
        b,
        c,
        0xff,
        0xfe,
        d,
        e,
        f,
    ])
}

/// Both tables, to be loaded after `empty`.
pub(crate) fn load(
    settings: &RuleSettings<'_>,
    attachments: &[Attachment],
    policies: &Compiled,
) -> String {
    let attachments: Vec<&Attachment> = attachments
        .iter()
        .filter(|a| a.state != AttachmentState::Detaching)
        .collect();
    let mut text = String::new();
    routed(&mut text, settings, &attachments, policies);
    bridged(&mut text, settings, &attachments);
    format!("{}{text}", entries(&text))
}

/// The chains that packets enter by, still without rules. They come first, so
/// that a list of the rules looks the same however often they were exchanged.
fn entries(text: &str) -> String {
    let mut entries = String::new();
    let lines: Vec<&str> = text.lines().collect();
    for (n, line) in lines.iter().enumerate() {
        let next = lines.get(n + 1).unwrap_or(&"");
        if line.starts_with("table ") || *line == "}" {
            let _ = writeln!(entries, "{line}");
        } else if line.starts_with("\tchain ") && next.contains(" hook ") {
            let _ = writeln!(entries, "{line}\n{next}\n\t}}");
        }
    }
    entries
}

/// Takes everything out of the tables but the chains that packets enter by.
///
/// To load a table anew after deleting it is one step as well, but not for a
/// packet that is on its way: the kernel puts a new chain in front of the old
/// one with the same priority. A packet that passes the new one just before
/// the step, and the old one just after it, meets no rules in either.
pub(crate) fn empty(bridge: &str, before: &[Object]) -> String {
    let table = table_name(bridge);
    let mut text = String::new();
    for family in FAMILIES {
        let _ = writeln!(text, "table {family} {table}\nflush table {family} {table}");
    }
    for object in before {
        let (family, kind, name) = (&object.family, &object.kind, &object.name);
        let _ = writeln!(text, "delete {kind} {family} {table} {name}");
    }
    text
}

pub(crate) const FAMILIES: [&str; 2] = ["inet", "bridge"];

/// A set, or a chain that others lead to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Object {
    family: String,
    kind: String,
    name: String,
}

/// The objects in rules that `load` has written.
pub(crate) fn objects(text: &str) -> Vec<Object> {
    let mut found = Vec::new();
    let mut family = "";
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["table", of, _, "{"] => family = of,
            [kind @ ("chain" | "set"), name, "{"] => {
                let entered = lines.peek().is_some_and(|l| l.contains(" hook "));
                if !entered {
                    found.push(Object {
                        family: family.into(),
                        kind: kind.into(),
                        name: name.into(),
                    });
                }
            }
            _ => {}
        }
    }
    found
}

/// The same from the answers of `nft --json list table`.
pub(crate) fn objects_loaded(bridge: &str, answer: &serde_json::Value) -> Vec<Object> {
    let table = table_name(bridge);
    let all = answer["nftables"].as_array();
    all.into_iter()
        .flatten()
        .filter_map(|object| {
            let (kind, object) = object.as_object()?.iter().next()?;
            let text = |key: &str| object[key].as_str().unwrap_or("").to_string();
            let ours = text("table") == table && FAMILIES.contains(&&*text("family"));
            let is_led_to = matches!(&**kind, "chain" | "set") && object.get("hook").is_none();
            (ours && is_led_to).then(|| Object {
                family: text("family"),
                kind: kind.clone(),
                name: text("name"),
            })
        })
        // A chain can lead to another one, but every rule is gone by then.
        .collect()
}

/// Deletes those of our tables that are there.
pub(crate) fn unload(bridge: &str, there: &[&str]) -> String {
    let table = table_name(bridge);
    let mut text = String::new();
    for family in there {
        let _ = writeln!(text, "delete table {family} {table}");
    }
    text
}

fn routed(
    text: &mut String,
    settings: &RuleSettings<'_>,
    attachments: &[&Attachment],
    policies: &Compiled,
) {
    let bridge = settings.bridge;
    let _ = write!(
        text,
        "table inet {} {{
	chain prerouting {{
		type nat hook prerouting priority dstnat; policy accept;
		fib daddr type local jump ports
	}}
	chain output {{
		type nat hook output priority -100; policy accept;
		fib daddr type local jump ports
	}}
	chain ports {{
		ip daddr 127.0.0.0/8 return
		ip6 daddr ::1 return
",
        table_name(bridge)
    );
    for attachment in attachments {
        for ip in attachment.pod_ips() {
            port_rules(text, attachment, ip);
        }
    }
    text.push_str(
        "	}
	chain postrouting {
		type nat hook postrouting priority srcnat; policy accept;
",
    );
    // A pod that calls its own mapped port would get a packet from itself.
    for ip in attachments.iter().flat_map(|a| a.pod_ips()) {
        let family = family(ip.is_ipv4());
        let _ = writeln!(
            text,
            "		{family} saddr {ip} {family} daddr {ip} ct status dnat masquerade"
        );
    }
    for range in settings.ranges {
        let family = family(range.is_ipv4());
        if !settings.masquerade {
            continue;
        }
        let others = &settings.others.ranges;
        for net in settings.no_masquerade_to.iter().chain(others) {
            if net.addr().is_ipv4() == range.is_ipv4() {
                let _ = writeln!(text, "		{family} saddr {range} {family} daddr {net} return");
            }
        }
        let _ = writeln!(
            text,
            "		{family} saddr {range} {family} daddr != {range} oifname != \"{bridge}\" masquerade"
        );
    }
    text.push_str("	}\n");
    strangers(text, settings);
    for_nodes(text, settings);
    only_encrypted(text, settings);
    let local: Vec<IpAddr> = attachments.iter().flat_map(|a| a.pod_ips()).collect();
    policies.write(text, bridge, &local);
    // Every packet between pods leaves by the interface it came in by, and the
    // kernel would tell the sender to go there directly.
    let _ = write!(
        text,
        "	chain redirects {{
		type filter hook output priority 0; policy accept;
		oifname \"{bridge}\" icmp type redirect drop
		oifname \"{bridge}\" icmpv6 type nd-redirect drop
	}}
}}
"
    );
}

/// Packets that say they come from a pod and come from somewhere else.
fn strangers(text: &mut String, settings: &RuleSettings<'_>) {
    let bridge = settings.bridge;
    text.push_str(
        "	chain strangers {\n		type filter hook prerouting priority -300; policy accept;\n",
    );
    for range in settings.ranges {
        let family = family(range.is_ipv4());
        let _ = writeln!(
            text,
            "		iifname != \"{bridge}\" iifname != \"lo\" {family} saddr {range} drop"
        );
    }
    if let Some(tunnel) = &settings.others.tunnel {
        let port = tunnel.port;
        for (family, ipv4) in [("ip", true), ("ip6", false)] {
            let nodes: Vec<String> = tunnel
                .nodes
                .iter()
                .filter(|n| n.is_ipv4() == ipv4)
                .map(|n| n.to_string())
                .collect();
            if !nodes.is_empty() {
                let nodes = nodes.join(", ");
                let _ = writeln!(
                    text,
                    "		udp dport {port} {family} saddr {{ {nodes} }} accept"
                );
            }
        }
        let _ = writeln!(text, "		udp dport {port} fib daddr type local drop");
        for range in &tunnel.ranges {
            let family = family(range.addr().is_ipv4());
            let _ = writeln!(
                text,
                "		iifname \"{}\" {family} saddr {range} accept",
                tunnel.device
            );
        }
        let _ = writeln!(text, "		iifname \"{}\" drop", tunnel.device);
    }
    if let Some(encryption) = &settings.others.encryption {
        let device = &encryption.device;
        for range in &encryption.ranges {
            let family = family(range.addr().is_ipv4());
            let _ = writeln!(
                text,
                "		iifname != \"{device}\" iifname != \"lo\" {family} saddr {range} drop\n		\
                 iifname \"{device}\" {family} saddr {range} accept"
            );
        }
        let _ = writeln!(text, "		iifname \"{device}\" drop");
    }
    text.push_str("	}\n");
}

/// What is for the pods of other nodes goes out encrypted or not at all, also
/// when there is no way to them, or somebody has changed the routes.
fn only_encrypted(text: &mut String, settings: &RuleSettings<'_>) {
    let Some(encryption) = &settings.others.encryption else {
        return;
    };
    text.push_str("	chain only_encrypted {\n");
    for range in &encryption.ranges {
        let family = family(range.addr().is_ipv4());
        let _ = writeln!(
            text,
            "		{family} daddr {range} oifname != \"{}\" drop",
            encryption.device
        );
    }
    text.push_str("	}\n");
    for hook in ["forward", "output"] {
        let _ = write!(
            text,
            "	chain encrypted_{hook} {{
		type filter hook {hook} priority -1; policy accept;
		jump only_encrypted
	}}
"
        );
    }
}

/// The port of the tunnel is for the nodes. What a pod sends there, or a
/// service leads there, goes to pods only, also on a node that has no tunnel
/// itself. In these chains the address behind a service is known. A client
/// that is no node may have the same port, and gets its answers.
fn for_nodes(text: &mut String, settings: &RuleSettings<'_>) {
    text.push_str("	chain tunnel_port {\n");
    let own = settings.ranges.iter().map(|r| r.to_string());
    let others = settings.others.ranges.iter().map(|r| r.to_string());
    for range in own.chain(others) {
        let family = family(!range.contains(':'));
        let _ = writeln!(text, "		{family} daddr {range} accept");
    }
    for address in &settings.others.addresses {
        let family = family(address.is_ipv4());
        let _ = writeln!(text, "		{family} daddr {address} drop");
    }
    let (bridge, port) = (settings.bridge, settings.tunnel_port);
    let _ = write!(
        text,
        "		ct direction reply accept
		drop
	}}
	chain for_nodes {{
		type filter hook forward priority -1; policy accept;
		iifname \"{bridge}\" udp dport {port} jump tunnel_port
		ct status dnat udp dport {port} jump tunnel_port
	}}
	chain for_this_node {{
		type filter hook input priority -1; policy accept;
		ct status dnat udp dport {port} drop
	}}
"
    );
}

fn port_rules(text: &mut String, attachment: &Attachment, ip: IpAddr) {
    let family = family(ip.is_ipv4());
    let to = match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let ports = &attachment.pod.ports;
    for port in ports.iter().filter(|p| p.covers(ip.is_ipv4())) {
        let only_on = match port.only_on() {
            Some(address) => format!("{family} daddr {address} "),
            None => String::new(),
        };
        let nfproto = if ip.is_ipv4() { "ipv4" } else { "ipv6" };
        let _ = writeln!(
            text,
            "		meta nfproto {nfproto} {only_on}{} dport {} dnat {family} to {to}:{}",
            port.protocol, port.host_port, port.container_port
        );
    }
}

/// What a pod may put on the bridge: frames for the gateway and questions to
/// all, from its own hardware address, with its own addresses. Other frames of the node are not looked at.
fn bridged(text: &mut String, settings: &RuleSettings<'_>, attachments: &[&Attachment]) {
    let bridge = settings.bridge;
    let gateways: Vec<IpAddr> = settings.ranges.iter().map(Range::gateway).collect();
    let gateway = hardware_address(&gateways);
    let mut hardware = Vec::new();
    let mut ipv4 = Vec::new();
    let mut ipv6 = Vec::new();
    let mut advertised = String::new();
    for attachment in attachments {
        let port = port_name(bridge, attachment);
        let ips = attachment.pod_ips();
        hardware.push(format!("\"{port}\" . {}", hardware_address(&ips)));
        // The address a neighbour advertisement is about, which need not be
        // the one it is sent from. By its place in the message, as older
        // versions of nft have no name for it.
        let own = ips.iter().filter_map(|ip| match ip {
            IpAddr::V4(_) => None,
            IpAddr::V6(ip) => Some(*ip),
        });
        let own: Vec<String> = own
            .chain([link_local(&ips)])
            .map(|ip| format!("{:#x}", u128::from(ip)))
            .collect();
        let _ = writeln!(
            advertised,
            "		iifname \"{port}\" @th,64,128 != {{ {} }} drop",
            own.join(", ")
        );
        for ip in &ips {
            match ip {
                IpAddr::V4(ip) => ipv4.push(format!("\"{port}\" . {ip}")),
                IpAddr::V6(ip) => {
                    ipv6.push(format!("\"{port}\" . {ip}"));
                    ipv6.push(format!("\"{port}\" . {}", link_local(&ips)));
                }
            }
        }
    }
    let _ = write!(
        text,
        "table bridge {} {{
{}{}{}	chain advertised {{
{advertised}	}}
	chain prerouting {{
		type filter hook prerouting priority -300; policy accept;
		iifname != \"{}*\" accept
		iifname . ether saddr != @hardware drop
		ether daddr != {{ {gateway}, ff:ff:ff:ff:ff:ff, 33:33:00:00:00:00-33:33:ff:ff:ff:ff }} drop
		ether type arp iifname . arp saddr ip @ipv4 iifname . arp saddr ether @hardware accept
		ether type ip iifname . ip saddr @ipv4 accept
		icmpv6 type nd-router-advert drop
		icmpv6 type nd-neighbor-advert jump advertised
		ether type ip6 ip6 saddr :: icmpv6 type {{ nd-neighbor-solicit, mld2-listener-report }} accept
		ether type ip6 iifname . ip6 saddr @ipv6 accept
		drop
	}}
}}
",
        table_name(bridge),
        set("hardware", "ether_addr", &hardware),
        set("ipv4", "ipv4_addr", &ipv4),
        set("ipv6", "ipv6_addr", &ipv6),
        port_prefix(bridge),
    );
}

fn set(name: &str, kind: &str, elements: &[String]) -> String {
    let elements = if elements.is_empty() {
        String::new()
    } else {
        format!("		elements = {{ {} }}\n", elements.join(", "))
    };
    format!("	set {name} {{\n		type ifname . {kind}\n{elements}	}}\n")
}

fn family(ipv4: bool) -> &'static str {
    if ipv4 {
        "ip"
    } else {
        "ip6"
    }
}

#[cfg(test)]
mod tests {
    use super::super::nodes::EncryptionRules;
    use super::super::types::{Pod, PortMapping, PortProtocol, Provider};
    use super::*;

    fn attachment(addresses: &[&str], ports: Vec<PortMapping>) -> Attachment {
        let mut pod = Pod::new("a", "default", "a", "uid");
        pod.ports = ports;
        Attachment {
            pod,
            netns: "/run/netns/a".into(),
            interface: "eth0".into(),
            addresses: addresses.iter().map(|a| a.parse().unwrap()).collect(),
            gateways: Vec::new(),
            provider: Provider::Bridge,
            state: AttachmentState::Attached,
        }
    }

    fn load_with(no_masquerade_to: &[IpNet], attachments: &[Attachment]) -> String {
        let ranges = ["10.77.0.0/24", "fd77::/64"].map(|r| Range::new(r.parse().unwrap()).unwrap());
        let settings = RuleSettings {
            bridge: "cave0",
            ranges: &ranges,
            masquerade: true,
            no_masquerade_to,
            others: &Others::default(),
            tunnel_port: 8474,
        };
        load(&settings, attachments, &Compiled::default())
    }

    /// A set can seem empty for a moment while rules are exchanged.
    #[test]
    fn packets_of_pods_are_known_by_comparisons() {
        let text = load_with(&[], &[]);
        for range in ["ip saddr 10.77.0.0/24", "ip6 saddr fd77::/64"] {
            let line = format!("iifname != \"cave0\" iifname != \"lo\" {range} drop");
            assert!(text.contains(&line), "{line} in {text}");
        }
    }

    #[test]
    fn names_and_hardware_addresses_come_from_the_address() {
        let both = attachment(&["10.77.0.2/24", "fd77::3/64"], Vec::new());
        assert_eq!(port_name("cave0", &both), "cave0p0a4d0002");
        assert_eq!(hardware_address(&both.pod_ips()), "0a:58:0a:4d:00:02");
        assert_eq!(
            link_local(&both.pod_ips()).to_string(),
            "fe80::858:aff:fe4d:2"
        );
        let ipv6 = attachment(&["fd77::1:3/64"], Vec::new());
        assert_eq!(port_name("cave0", &ipv6), "cave0p00010003");
        assert_eq!(hardware_address(&ipv6.pod_ips()), "0a:58:00:01:00:03");
        assert!(is_port_name("cave0", "cave0p0a4d0002"));
        for other in ["cave0", "cave0p", "cave0p0a4d000", "cave0p0a4d000g", "eth0"] {
            assert!(!is_port_name("cave0", other), "{other}");
        }
    }

    #[test]
    fn a_port_leads_to_the_address_of_its_family() {
        let port = |host_ip: Option<&str>| PortMapping {
            host_ip: host_ip.map(|ip| ip.parse().unwrap()),
            host_port: 8080,
            container_port: 80,
            protocol: PortProtocol::Tcp,
        };
        let ipv4 = "meta nfproto ipv4 tcp dport 8080 dnat ip to 10.77.0.2:80\n";
        let ipv6 = "meta nfproto ipv6 tcp dport 8080 dnat ip6 to [fd77::2]:80\n";
        for (host_ip, has_ipv4, has_ipv6) in [
            (None, true, true),
            (Some("0.0.0.0"), true, false),
            (Some("::"), false, true),
        ] {
            let pod = attachment(&["10.77.0.2/24", "fd77::2/64"], vec![port(host_ip)]);
            let text = load_with(&[], &[pod]);
            assert_eq!(text.contains(ipv4), has_ipv4, "{host_ip:?}: {text}");
            assert_eq!(text.contains(ipv6), has_ipv6, "{host_ip:?}: {text}");
        }
        let pod = attachment(&["10.77.0.2/24"], vec![port(Some("192.0.2.1"))]);
        let text = load_with(&[], &[pod]);
        assert!(
            text.contains("ip daddr 192.0.2.1 tcp dport 8080 dnat ip to 10.77.0.2:80\n"),
            "{text}"
        );
    }

    #[test]
    fn a_pod_that_is_going_has_no_rules() {
        let mut pod = attachment(&["10.77.0.2/24"], Vec::new());
        assert!(load_with(&[], &[pod.clone()]).contains("10.77.0.2"));
        pod.state = AttachmentState::Detaching;
        assert!(!load_with(&[], &[pod]).contains("10.77.0.2"));
    }

    #[test]
    fn pods_of_other_nodes_are_reached_encrypted_only() {
        let ranges = [Range::new("10.77.0.0/24".parse().unwrap()).unwrap()];
        let others = Others {
            encryption: Some(EncryptionRules {
                device: "cave0w".into(),
                ranges: vec!["10.77.2.0/24".parse().unwrap()],
            }),
            ..Others::default()
        };
        let settings = RuleSettings {
            bridge: "cave0",
            ranges: &ranges,
            masquerade: true,
            no_masquerade_to: &[],
            others: &others,
            tunnel_port: 8474,
        };
        let text = load(&settings, &[], &Compiled::default());
        for line in [
            "ip daddr 10.77.2.0/24 oifname != \"cave0w\" drop",
            "iifname != \"cave0w\" iifname != \"lo\" ip saddr 10.77.2.0/24 drop",
            "iifname \"cave0w\" ip saddr 10.77.2.0/24 accept",
            "iifname \"cave0w\" drop",
        ] {
            assert!(text.contains(&format!("\t\t{line}\n")), "{line} in {text}");
        }
        assert!(!load_with(&[], &[]).contains("cave0w"));
    }

    #[test]
    fn networks_without_masquerade_come_before_the_rule_for_the_rest() {
        let text = load_with(&["10.0.0.0/8".parse().unwrap()], &[]);
        let exception = text.find("ip saddr 10.77.0.0/24 ip daddr 10.0.0.0/8 return");
        let rest = text.find("ip saddr 10.77.0.0/24 ip daddr != 10.77.0.0/24");
        assert!(exception.unwrap() < rest.unwrap(), "{text}");
        assert!(!text.contains("ip6 daddr 10.0.0.0/8"));
    }
}
