// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use super::ServiceRulesError;
use ipnet::IpNet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ServiceRulesConfig {
    /// The name of this node, as it is in `nodeName` of the endpoints.
    pub node: String,
    /// The addresses of all pods of the cluster. With them, a pod reaches the
    /// outside addresses of a service with a node-local policy on every node,
    /// and a client that is no pod reaches a ClusterIP under the address of
    /// this node, so that the answer comes back here.
    pub pod_ranges: Vec<IpNet>,
    /// Node ports are open on the addresses of the node in these networks,
    /// or on all but the loopback ones when there are none.
    pub node_port_addresses: Vec<IpNet>,
    /// The table of nftables, in the family `inet`. Nothing else is changed.
    pub table: String,
    /// The bit of the packet mark for what leaves with the address of the
    /// node. It is gone when the packet leaves.
    pub masquerade_mark: u32,
    /// Held while the program runs and while an `nft` of it does, so that
    /// only one at a time changes the table.
    pub lock_file: PathBuf,
    /// How many sockets there are for the health ports of services at most.
    /// A port is one, or one for each address of the node in
    /// `node_port_addresses`. The services of one namespace have at most half
    /// of them. Twice as many connections can come on top, and each of all
    /// these is an open file.
    pub health_sockets: usize,
    /// Address for `/ready` and `/health`.
    pub http_listen: Option<SocketAddr>,
    /// Whether the table goes when the program is told to stop. Without it
    /// the services go on working until the next start.
    pub remove_at_stop: bool,
    /// How often it looks whether the rules are still there.
    pub check_every: Duration,
    /// How long one run of a program can take. A long script has more time: as
    /// much again for every megabyte.
    pub program_timeout: Duration,
}

impl ServiceRulesConfig {
    pub fn new(node: impl Into<String>) -> Self {
        Self {
            node: node.into(),
            pod_ranges: Vec::new(),
            node_port_addresses: Vec::new(),
            table: "cave_services".into(),
            masquerade_mark: 0x4000,
            lock_file: "/run/cave-services.lock".into(),
            health_sockets: 200,
            http_listen: None,
            remove_at_stop: false,
            check_every: Duration::from_secs(10),
            program_timeout: Duration::from_secs(30),
        }
    }

    pub(super) fn check(&self) -> Result<(), ServiceRulesError> {
        let good = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let starts = self.table.starts_with(|c: char| c.is_ascii_alphabetic());
        if !starts || !self.table.chars().all(good) || self.table.len() > 64 {
            return Err(ServiceRulesError::TableName {
                name: self.table.clone(),
            });
        }
        if !self.masquerade_mark.is_power_of_two() {
            return Err(ServiceRulesError::Mark {
                mark: self.masquerade_mark,
            });
        }
        Ok(())
    }
}
