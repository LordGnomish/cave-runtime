// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Encryption between nodes, with the WireGuard of the kernel.
//!
//! Every other node is a peer that is known by its public key and may send
//! from its own pod ranges, so a packet that says it is from a pod comes from
//! the node of that pod. The program `wg` makes the private key, writes it to
//! a file of this node and gives it to the kernel; it is never in the memory
//! of this process. The idea is that of the backend `wireguard` of flannel
//! (Apache-2.0).

use super::bridge::{kernel_has_ipv6, prepare_for_ipv6, text, Bridge, ALIAS};
use super::error::{NetworkError, Result};
use super::tools::Tools;
use ipnet::IpNet;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// What WireGuard puts around a packet, with UDP and IP.
const AROUND_IPV4: u32 = 60;
const AROUND_IPV6: u32 = 80;
/// How many nodes `wg` is told in one call.
const AT_ONCE: usize = 200;

#[derive(Debug, Clone)]
pub(crate) struct Encryption {
    pub(crate) key_file: PathBuf,
    pub(crate) port: u16,
}

/// Another node, as the kernel has to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Peer {
    pub(crate) end: SocketAddr,
    pub(crate) ranges: BTreeSet<IpNet>,
}

pub(crate) fn device_name(bridge: &str) -> String {
    format!("{bridge}w")
}

/// 32 bytes in base64: 43 characters, of which the last one has two bits that
/// are always zero, and `=`.
pub(crate) fn is_public_key(key: &str) -> bool {
    let [first @ .., last, b'='] = key.as_bytes() else {
        return false;
    };
    let is_base64 = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/');
    first.len() == 42 && first.iter().all(is_base64) && b"AEIMQUYcgkosw048".contains(last)
}

impl Encryption {
    /// The public key of this node. The private one is made when there is none.
    pub(crate) fn public_key(&self, tools: &Tools) -> Result<String> {
        if !self.key_file.exists() {
            tools.make_key(&self.key_file)?;
            tracing::info!(file = %self.key_file.display(), "this node has a new key for the encryption between nodes");
        }
        let key = tools.public_key(&self.key_file)?;
        if is_public_key(&key) {
            return Ok(key);
        }
        Err(NetworkError::BadFile {
            path: self.key_file.clone(),
            reason: "wg gave no public key for it".into(),
        })
    }

    /// Brings the interface and what it knows of the other nodes to what they
    /// have to be. A node that is known already keeps its connection.
    pub(crate) fn ensure(
        &self,
        tools: &Tools,
        bridge: &Bridge,
        public: &str,
        peers: &BTreeMap<String, Peer>,
    ) -> Result<()> {
        let device = device_name(&bridge.name);
        let over_ipv6 = peers.values().any(|p| p.end.is_ipv6());
        let around = if over_ipv6 { AROUND_IPV6 } else { AROUND_IPV4 };
        let mtu = bridge.mtu(tools)?.saturating_sub(around);
        let links = tools.ask_ip(&["link", "show"])?;
        let link = links.iter().find(|l| text(l, "ifname") == device);
        match link.map(|l| text(l, "ifalias")) {
            Some(mark) if mark.is_empty() || mark.starts_with(ALIAS) => {}
            Some(_) => {
                return Err(NetworkError::ForeignInterface {
                    name: device,
                    reason: "it has the mark of somebody else".into(),
                })
            }
            None => tools.ip(&format!("link add name {device} type wireguard\n"))?,
        }
        let mut script = format!("link set dev {device} alias \"{ALIAS} encryption\"\n");
        script.push_str(&format!("link set dev {device} mtu {mtu}\n"));
        if kernel_has_ipv6() {
            prepare_for_ipv6(&device)?;
            script.push_str(&format!("link set dev {device} addrgenmode none\n"));
        }
        tools.ip(&script)?;
        self.tell(tools, &device, public, peers)?;
        tools.ip(&format!("link set dev {device} up\n"))
    }

    fn tell(
        &self,
        tools: &Tools,
        device: &str,
        public: &str,
        peers: &BTreeMap<String, Peer>,
    ) -> Result<()> {
        let port = self.port.to_string();
        let own_is_right = tools.ask_wg(device, "public-key")?.trim() == public
            && tools.ask_wg(device, "listen-port")?.trim() == port;
        if !own_is_right {
            let file = self.key_file.to_string_lossy();
            tools.set_wg(device, &["listen-port", &port, "private-key", &file])?;
        }
        let ranges = by_key(&tools.ask_wg(device, "allowed-ips")?);
        let ends = by_key(&tools.ask_wg(device, "endpoints")?);
        // First those that go: a range can belong to one only.
        let mut changes: Vec<Vec<String>> = Vec::new();
        for key in ranges.keys().filter(|k| !peers.contains_key(*k)) {
            changes.push(vec!["peer".into(), key.clone(), "remove".into()]);
        }
        for (key, peer) in peers {
            let has_ranges = ranges.get(key).is_some_and(|told| {
                let told = told.split_whitespace().map(|r| r.parse::<IpNet>().ok());
                told.collect::<BTreeSet<_>>() == peer.ranges.iter().copied().map(Some).collect()
            });
            let end = peer.end.to_string();
            if !has_ranges || ends.get(key) != Some(&end) {
                let ranges: Vec<String> = peer.ranges.iter().map(|r| r.to_string()).collect();
                changes.push(
                    ["peer", key, "endpoint", &end, "allowed-ips"]
                        .map(String::from)
                        .into_iter()
                        .chain([ranges.join(",")])
                        .collect(),
                );
            }
        }
        for some in changes.chunks(AT_ONCE) {
            let args: Vec<&str> = some.iter().flatten().map(String::as_str).collect();
            tools.set_wg(device, &args)?;
        }
        Ok(())
    }
}

/// The lines of `wg show`: a key, a tab, and what is asked for.
fn by_key(answer: &str) -> BTreeMap<String, String> {
    let lines = answer.lines().filter_map(|l| l.split_once('\t'));
    lines
        .map(|(key, value)| (key.to_string(), value.trim().to_string()))
        .collect()
}

/// The address of another node that this one can send to.
pub(crate) fn end_of(addresses: &[IpAddr], own: IpAddr, port: u16) -> Option<SocketAddr> {
    let mut of_family = addresses.iter().filter(|a| a.is_ipv4() == own.is_ipv4());
    of_family.next().map(|a| SocketAddr::new(*a, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_key_is_known_by_its_form() {
        assert!(is_public_key(
            "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA="
        ));
        for other in [
            "",
            "=",
            "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyB=",
            "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA",
            "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHy==",
            "-QIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=",
            "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA= remove",
        ] {
            assert!(!is_public_key(other), "{other}");
        }
    }

    #[test]
    fn the_lines_of_wg_are_read() {
        let read = by_key("abc=\t10.77.2.0/24 fd77:0:0:2::/64\ndef=\t(none)\n");
        assert_eq!(read["abc="], "10.77.2.0/24 fd77:0:0:2::/64");
        assert_eq!(read["def="], "(none)");
        assert!(by_key("\n").is_empty());
    }
}
