// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The network of the pods of one node.
//!
//! [`NodeNetwork::attach`] gives a network namespace, which the container
//! runtime has made, an address of the pod range of the node, a wire to the
//! bridge `cave0`, a default route and its ports of the node.
//! [`NodeNetwork::detach`] takes all of it away again.
//! [`NodeNetwork::apply_policies`] keeps the network policies of the cluster,
//! and [`NodeNetwork::apply_nodes`] makes the way to the pods of other nodes.
//! Where an operator has configured CNI plugins, these do the work in place of
//! the bridge.
//!
//! No unsafe code and no C library: `ip`, `bridge` and `nft` are run as
//! programs of their own. `docs/pod-network.md` has the whole picture.

#![forbid(unsafe_code)]

mod bridge;
mod cni;
mod config;
mod encryption;
mod error;
mod ledger;
mod netns;
mod node;
mod nodes;
mod policy;
mod range;
mod rules;
mod tools;
mod types;

#[cfg(test)]
mod ledger_tests;
#[cfg(test)]
mod policy_tests;

pub use config::NodeNetworkConfig;
pub use error::{NetworkError, Result};
pub use node::NodeNetwork;
pub use nodes::{ClusterNodes, NodeInfo, NodeSource, Tunnel};
pub use policy::{
    ClusterState, Connection, ContainerPort, EgressRule, IngressRule, IpBlock, LabelExpression,
    LabelSelector, NamespaceInfo, NetworkPolicy, NetworkPolicyPeer, NetworkPolicyPort,
    NetworkPolicySpec, PodInfo, PodRef, PolicyName, PolicySource, PortName, Protocol, Verdict,
};
pub use types::{Attachment, AttachmentState, Pod, PortMapping, PortProtocol, Provider};
