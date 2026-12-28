// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The settings of the pod network of a node.

use super::error::{NetworkError, Result};
use super::nodes::Tunnel;
use super::range::Range;
use ipnet::IpNet;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct NodeNetworkConfig {
    /// Where the addresses are kept. One process at a time has it.
    pub data_dir: PathBuf,
    /// The pod range of this node: one for IPv4, one for IPv6, or both. The
    /// first one gives the first address of a pod. The bridge needs one; CNI
    /// plugins that know their addresses themselves do not.
    pub pod_cidrs: Vec<IpNet>,
    /// The name of the bridge: one to five letters and a digit, `cave0`.
    pub bridge: String,
    /// The MTU of the pods; that of the way out of the node when not given.
    pub mtu: Option<u32>,
    /// Whether pods appear outside with the address of the node.
    pub masquerade: bool,
    /// Networks that see the addresses of the pods all the same.
    pub no_masquerade_to: Vec<IpNet>,
    /// How to get to the pods of nodes behind a router.
    pub tunnel: Tunnel,
    /// The UDP port of the tunnel, the same on every node.
    pub tunnel_port: u16,
    /// Whether what goes to the pods of other nodes is encrypted, with
    /// WireGuard. It is the same on every node, and `tunnel` does not count
    /// then. Each node has to be told the `public_key` of the others.
    pub encrypt: bool,
    /// The UDP port of that, the same on every node.
    pub encryption_port: u16,
    /// Where an operator puts CNI configuration. The first usable file there
    /// is used in place of the bridge; the folder is looked at once, when the
    /// network is opened.
    pub cni_conf_dir: PathBuf,
    /// Where the CNI plugins are.
    pub cni_bin_dirs: Vec<PathBuf>,
    /// How long one program, or one CNI plugin, may take.
    pub program_timeout: Duration,
}

impl NodeNetworkConfig {
    pub fn new(data_dir: impl AsRef<Path>, pod_cidrs: Vec<IpNet>) -> Self {
        Self {
            data_dir: data_dir.as_ref().into(),
            pod_cidrs,
            bridge: "cave0".into(),
            mtu: None,
            masquerade: true,
            no_masquerade_to: Vec::new(),
            tunnel: Tunnel::default(),
            tunnel_port: 8474,
            encrypt: false,
            encryption_port: 8475,
            cni_conf_dir: "/etc/cni/net.d".into(),
            cni_bin_dirs: vec!["/opt/cni/bin".into()],
            program_timeout: Duration::from_secs(30),
        }
    }

    pub(crate) fn ranges(&self) -> Result<Vec<Range>> {
        let name = self.bridge.as_bytes();
        let good_name = matches!(name, [letters @ .., last]
            if (1..=5).contains(&letters.len())
                && letters.iter().all(u8::is_ascii_lowercase)
                && last.is_ascii_digit());
        if !good_name {
            return Err(NetworkError::Settings(format!(
                "{:?} is not a name for the bridge: it takes one to five small letters and a digit",
                self.bridge
            )));
        }
        let ranges: Vec<Range> = self
            .pod_cidrs
            .iter()
            .map(|net| Range::new(*net))
            .collect::<Result<_>>()?;
        let ipv4 = ranges.iter().filter(|r| r.is_ipv4()).count();
        if ipv4 > 1 || ranges.len() - ipv4 > 1 {
            return Err(NetworkError::Settings(
                "a node has one pod range for IPv4, one for IPv6, or one of each".into(),
            ));
        }
        let least = if ipv4 == ranges.len() { 576 } else { 1280 };
        if self.mtu.is_some_and(|mtu| !(least..=65535).contains(&mtu)) {
            return Err(NetworkError::Settings(format!(
                "the MTU has to be from {least} to 65535"
            )));
        }
        Ok(ranges)
    }
}
