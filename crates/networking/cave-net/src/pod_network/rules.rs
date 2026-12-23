// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The nftables rules, as a function of the pods that are attached.
//!
//! There are two tables of ours, one for routed packets and one for the
//! frames of the bridge. They are always loaded whole and in one step, so
//! what is loaded never depends on what was there before.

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
    let mac = hardware_address(ips);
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

/// Both tables. Naming a table before it is deleted makes the deletion work
/// also when it is not there.
pub(crate) fn load(settings: &RuleSettings<'_>, attachments: &[Attachment]) -> String {
    let attachments: Vec<&Attachment> = attachments
        .iter()
        .filter(|a| a.state != AttachmentState::Detaching)
        .collect();
    let mut text = unload(settings.bridge);
    routed(&mut text, settings, &attachments);
    bridged(&mut text, settings.bridge, &attachments);
    text
}

pub(crate) fn unload(bridge: &str) -> String {
    let table = table_name(bridge);
    let mut text = String::new();
    for family in ["inet", "bridge"] {
        let _ = writeln!(
            text,
            "table {family} {table}\ndelete table {family} {table}"
        );
    }
    text
}

fn routed(text: &mut String, settings: &RuleSettings<'_>, attachments: &[&Attachment]) {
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
    for range in settings.ranges {
        let family = family(range.is_ipv4());
        // Both ends are on the bridge, so the answer would go straight to the
        // client, from an address it has not asked. Through the node it comes
        // back the way it went.
        let _ = writeln!(
            text,
            "		{family} saddr {range} {family} daddr {range} ct status dnat masquerade"
        );
        if !settings.masquerade {
            continue;
        }
        for net in settings.no_masquerade_to {
            if net.addr().is_ipv4() == range.is_ipv4() {
                let _ = writeln!(text, "		{family} saddr {range} {family} daddr {net} return");
            }
        }
        let _ = writeln!(
            text,
            "		{family} saddr {range} {family} daddr != {range} oifname != \"{bridge}\" masquerade"
        );
    }
    text.push_str("	}\n}\n");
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

/// What a pod may put on the bridge: frames from its own hardware address,
/// with its own addresses. Other frames of the node are not looked at.
fn bridged(text: &mut String, bridge: &str, attachments: &[&Attachment]) {
    let mut hardware = Vec::new();
    let mut ipv4 = Vec::new();
    let mut ipv6 = Vec::new();
    for attachment in attachments {
        let port = port_name(bridge, attachment);
        let ips = attachment.pod_ips();
        hardware.push(format!("\"{port}\" . {}", hardware_address(&ips)));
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
{}{}{}	chain prerouting {{
		type filter hook prerouting priority -300; policy accept;
		iifname != \"{}*\" accept
		iifname . ether saddr != @hardware drop
		ether type arp iifname . arp saddr ip @ipv4 iifname . arp saddr ether @hardware accept
		ether type ip iifname . ip saddr @ipv4 accept
		icmpv6 type nd-router-advert drop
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
