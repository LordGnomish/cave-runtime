// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What goes in and what comes out.

use super::error::{NetworkError, Result};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

/// One pod, as the container runtime knows it. `container_id` is the id of
/// the sandbox and the key of everything here: a pod whose sandbox is made
/// anew comes with a new id and gets a new address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pod {
    pub container_id: String,
    pub namespace: String,
    pub name: String,
    pub uid: String,
    #[serde(default)]
    pub ports: Vec<PortMapping>,
}

/// A port of the node that leads to a port of the pod.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortMapping {
    /// One address of the node, or every address when there is none.
    /// `0.0.0.0` and `::` stand for every address of their family.
    pub host_ip: Option<IpAddr>,
    pub host_port: u16,
    pub container_port: u16,
    pub protocol: PortProtocol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortProtocol {
    Tcp,
    Udp,
    Sctp,
}

/// Who made the network of a pod.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// The bridge of this crate.
    Bridge,
    /// The CNI plugins of the operator; the name of their network.
    Cni(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentState {
    /// Has its addresses; the wiring was not finished, or not confirmed.
    Attaching,
    Attached,
    /// Detaching began; the addresses are kept until it is finished.
    Detaching,
}

/// The network of one pod.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub pod: Pod,
    pub netns: PathBuf,
    /// The name of the interface inside the pod.
    pub interface: String,
    /// The addresses with the prefix length of their range, in the order of
    /// the ranges of the node. The first one is the `podIP`.
    pub addresses: Vec<IpNet>,
    pub gateways: Vec<IpAddr>,
    pub provider: Provider,
    pub state: AttachmentState,
}

impl Attachment {
    /// The addresses without prefix length: `podIPs`.
    pub fn pod_ips(&self) -> Vec<IpAddr> {
        self.addresses.iter().map(|a| a.addr()).collect()
    }
}

impl fmt::Display for PortProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
            Self::Sctp => "sctp",
        })
    }
}

impl Pod {
    pub fn new(container_id: &str, namespace: &str, name: &str, uid: &str) -> Self {
        Self {
            container_id: container_id.into(),
            namespace: namespace.into(),
            name: name.into(),
            uid: uid.into(),
            ports: Vec::new(),
        }
    }

    /// `namespace/name`, for messages.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }

    /// The names end up in the arguments of programs, so only the characters
    /// that Kubernetes and the container runtimes use are let through.
    pub(crate) fn check(&self) -> Result<()> {
        check_id(&self.container_id)?;
        for (what, value) in [
            ("namespace", &self.namespace),
            ("name", &self.name),
            ("uid", &self.uid),
        ] {
            if !is_plain(value, 253) {
                return Err(NetworkError::BadPod(format!(
                    "{value:?} is not a {what} of a pod"
                )));
            }
        }
        for (n, port) in self.ports.iter().enumerate() {
            if port.host_port == 0 || port.container_port == 0 {
                return Err(NetworkError::BadPod("port 0 cannot be mapped".into()));
            }
            if port.host_ip.is_some_and(|ip| ip.is_loopback()) {
                return Err(NetworkError::BadPod(format!(
                    "port {} is asked for on a loopback address of the node, which is not supported",
                    port.host_port
                )));
            }
            if self.ports[..n].iter().any(|other| other.clashes_with(port)) {
                return Err(NetworkError::BadPod(format!(
                    "port {}/{} is mapped twice",
                    port.host_port, port.protocol
                )));
            }
        }
        Ok(())
    }
}

impl PortMapping {
    /// The one address of the node this mapping is for, if it is for one.
    pub(crate) fn only_on(&self) -> Option<IpAddr> {
        self.host_ip.filter(|ip| !ip.is_unspecified())
    }

    /// Whether the mapping is for this family of addresses.
    pub(crate) fn covers(&self, ipv4: bool) -> bool {
        self.host_ip.is_none_or(|ip| ip.is_ipv4() == ipv4)
    }

    pub(crate) fn clashes_with(&self, other: &Self) -> bool {
        let one_address = match (self.only_on(), other.only_on()) {
            (Some(a), Some(b)) => a == b,
            _ => [true, false]
                .iter()
                .any(|v4| self.covers(*v4) && other.covers(*v4)),
        };
        one_address && self.host_port == other.host_port && self.protocol == other.protocol
    }
}

pub(crate) fn check_id(id: &str) -> Result<()> {
    let starts_well = id.starts_with(|c: char| c.is_ascii_alphanumeric());
    if starts_well && is_plain(id, 128) {
        return Ok(());
    }
    Err(NetworkError::BadPod(format!(
        "{id:?} is not a container id"
    )))
}

pub(crate) fn is_plain(text: &str, longest: usize) -> bool {
    !text.is_empty()
        && text.len() <= longest
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}
