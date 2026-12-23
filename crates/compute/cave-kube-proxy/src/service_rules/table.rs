// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The table of nftables as a value, and the scripts that load it or lead
//! from one to the next. A script is one transaction: all of it holds, or
//! nothing.

use super::config::ServiceRulesConfig;
use super::plan::{mark, networks};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::net::IpAddr;

/// The chains that are always there.
pub(super) const FIXED_CHAINS: [&str; 8] = [
    "check_prerouting",
    "check_output",
    "check",
    "refuse",
    "nat_prerouting",
    "nat_output",
    "services",
    "nat_postrouting",
];

/// What belongs to the services. The rest of the table is always the same.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Table {
    chains: BTreeMap<String, Vec<String>>,
    /// By set or map and key; in a map with what the key leads to.
    elements: BTreeMap<(String, String), Option<String>>,
    /// Sets with the clients of an endpoint, and whether they are for IPv4.
    clients: BTreeMap<String, bool>,
}

/// A client that belongs to an endpoint, and for how long still.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Client {
    pub(super) set: String,
    pub(super) ip: IpAddr,
    pub(super) timeout: u64,
    pub(super) expires: u64,
}

impl Table {
    /// The first one to say something keeps it: two services can ask for the
    /// same external address.
    pub(super) fn element(&mut self, set: &str, key: String, value: Option<String>) {
        self.elements.entry((set.into(), key)).or_insert(value);
    }

    pub(super) fn chain(&mut self, name: String, rules: Vec<String>) {
        self.chains.entry(name).or_insert(rules);
    }

    pub(super) fn clients(&mut self, name: String, ipv4: bool) {
        self.clients.insert(name, ipv4);
    }

    pub(super) fn has_chain(&self, name: &str) -> bool {
        self.chains.contains_key(name)
    }

    /// Loads all of it in place of whatever is there. `clients` stay with
    /// their endpoints where those still exist.
    pub(super) fn whole(&self, config: &ServiceRulesConfig, clients: &[Client]) -> String {
        let table = &config.table;
        let mut text = remove(table);
        let _ = writeln!(text, "table inet {table} {{");
        for (family, address) in [('4', "ipv4_addr"), ('6', "ipv6_addr")] {
            let by_address = format!("{address} . inet_proto . inet_service");
            let by_port = "inet_proto . inet_service";
            for (kind, name, key) in [
                ("set", "cluster_ips", address),
                ("map", "services", &by_address),
                ("map", "front", &by_address),
                ("map", "node_ports", by_port),
                ("map", "front_ports", by_port),
                ("set", "itself", &format!("{address} . {by_address}")),
            ] {
                let verdict = if kind == "map" { " : verdict" } else { "" };
                let _ = writeln!(text, "{kind} {name}{family} {{\ntype {key}{verdict}\n}}");
            }
        }
        for (name, ipv4) in &self.clients {
            let _ = writeln!(text, "set {name} {{");
            let _ = writeln!(text, "type {}\nflags dynamic,timeout\n}}", address(*ipv4));
        }
        // Rules and elements name chains, so all of those are there first.
        for name in self.names() {
            let _ = writeln!(text, "chain {name} {{\n}}");
        }
        text.push_str("}\n");
        fixed_chains(&mut text, config);
        for (name, rules) in &self.chains {
            add_rules(&mut text, table, name, rules);
        }
        add_elements(&mut text, table, self.elements.iter());
        for client in clients {
            let ipv4 = client.ip.is_ipv4();
            if self.clients.get(&client.set) == Some(&ipv4) && client.expires > 0 {
                let Client {
                    set,
                    ip,
                    timeout,
                    expires,
                } = client;
                let time = format!("timeout {timeout}s expires {expires}s");
                let _ = writeln!(text, "add element inet {table} {set} {{ {ip} {time} }}");
            }
        }
        text
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.chains.keys().map(String::as_str)
    }

    /// Leads from `old`, which is loaded, to this one. Chains that nothing
    /// leads to any more are only emptied: before Linux 6.2 a chain can
    /// count as in use for a moment after the last element that named it.
    pub(super) fn after(&self, old: &Self, table: &str) -> String {
        let mut text = String::new();
        for (name, ipv4) in &self.clients {
            if !old.clients.contains_key(name) {
                let address = address(*ipv4);
                let flags = "flags dynamic,timeout;";
                let set = format!("add set inet {table} {name} {{ type {address}; {flags} }}");
                let _ = writeln!(text, "{set}");
            }
        }
        for name in self.names().filter(|name| !old.has_chain(name)) {
            let _ = writeln!(text, "add chain inet {table} {name}");
        }
        let gone = old
            .elements
            .iter()
            .filter(|(key, value)| self.elements.get(*key) != Some(value));
        for (set, keys) in by_set(gone.map(|((set, key), _)| (set, key.clone()))) {
            let keys = keys.join(", ");
            let _ = writeln!(text, "delete element inet {table} {set} {{ {keys} }}");
        }
        for (name, rules) in &self.chains {
            if old.chains.get(name) != Some(rules) {
                let _ = writeln!(text, "flush chain inet {table} {name}");
                add_rules(&mut text, table, name, rules);
            }
        }
        for name in old.names().filter(|name| !self.has_chain(name)) {
            let _ = writeln!(text, "flush chain inet {table} {name}");
        }
        let new = self
            .elements
            .iter()
            .filter(|(key, value)| old.elements.get(*key) != Some(value));
        add_elements(&mut text, table, new);
        for name in old.clients.keys() {
            if !self.clients.contains_key(name) {
                let _ = writeln!(text, "delete set inet {table} {name}");
            }
        }
        text
    }

    /// The chains that are left over after the step from `old` to this one.
    pub(super) fn left_over(&self, old: &Self) -> BTreeSet<String> {
        let names = old.names().filter(|name| !self.has_chain(name));
        names.map(String::from).collect()
    }
}

fn address(ipv4: bool) -> &'static str {
    if ipv4 { "ipv4_addr" } else { "ipv6_addr" }
}

fn add_rules(text: &mut String, table: &str, chain: &str, rules: &[String]) {
    for rule in rules {
        let _ = writeln!(text, "add rule inet {table} {chain} {rule}");
    }
}

fn by_set<'a>(
    elements: impl Iterator<Item = (&'a String, String)>,
) -> BTreeMap<&'a String, Vec<String>> {
    let mut sets: BTreeMap<&String, Vec<String>> = BTreeMap::new();
    for (set, element) in elements {
        sets.entry(set).or_default().push(element);
    }
    sets
}

fn add_elements<'a>(
    text: &mut String,
    table: &str,
    elements: impl Iterator<Item = (&'a (String, String), &'a Option<String>)>,
) {
    let elements = elements.map(|((set, key), value)| match value {
        Some(value) => (set, format!("{key} : {value}")),
        None => (set, key.clone()),
    });
    for (set, elements) in by_set(elements) {
        let elements = elements.join(", ");
        let _ = writeln!(text, "add element inet {table} {set} {{ {elements} }}");
    }
}

/// Naming the table before it is deleted makes this work also when it is not
/// there.
pub(super) fn remove(table: &str) -> String {
    format!("table inet {table}\ndelete table inet {table}\n")
}

/// The part that is the same for all services.
///
/// The checks come before the addresses are changed, and those before what
/// others do at the priorities `dstnat` (-100) and `srcnat` (100): the port
/// mappings and the masquerading of the pod network among them. The first
/// change of an address counts, so a service goes before a mapped port.
fn fixed_chains(text: &mut String, config: &ServiceRulesConfig) {
    let mark_bit = config.masquerade_mark;
    let rest = !mark_bit;
    let mut check = Vec::new();
    let mut services = Vec::new();
    for (ipv4, family, n, loopback) in
        [(true, "ip", '4', "127.0.0.0/8"), (false, "ip6", '6', "::1")]
    {
        let place = format!("{family} daddr . meta l4proto . th dport vmap");
        check.push(format!("{place} @front{n}"));
        // A port or a protocol that the service does not have.
        check.push(format!("{family} daddr @cluster_ips{n} goto refuse"));
        if let Some(pods) = networks(&config.pod_ranges, ipv4) {
            let mark = mark(mark_bit);
            let not_a_pod = format!("{family} saddr != {pods}");
            services.push(format!("{family} daddr @cluster_ips{n} {not_a_pod} {mark}"));
        }
        services.push(format!("{place} @services{n}"));
        let only = &config.node_port_addresses;
        let node = match networks(only, ipv4) {
            Some(nets) => format!("{family} daddr {nets}"),
            None if only.is_empty() => String::new(),
            None => continue,
        };
        let node = format!("fib daddr type local {family} daddr != {loopback} {node}");
        let port = "meta l4proto . th dport vmap";
        check.push(format!("{node} {port} @front_ports{n}"));
        services.push(format!("{node} {port} @node_ports{n}"));
    }
    let base = |kind: &str, hook: &str, priority: i32| {
        format!("type {kind} hook {hook} priority {priority}; policy accept;")
    };
    let line = |text: &str| vec![text.to_string()];
    let leaving = vec![
        format!(
            "meta mark & {mark_bit:#x} == {mark_bit:#x} meta mark set meta mark & {rest:#x} \
             masquerade fully-random"
        ),
        // A pod that reached itself has to get the answer from here.
        "ct status dnat ip saddr . ip daddr . meta l4proto . th dport @itself4 \
         masquerade fully-random"
            .into(),
        "ct status dnat ip6 saddr . ip6 daddr . meta l4proto . th dport @itself6 \
         masquerade fully-random"
            .into(),
    ];
    let refuse = vec![
        "meta l4proto tcp reject with tcp reset".to_string(),
        "reject".into(),
    ];
    // A chain comes after those it leads to.
    let chains = [
        ("refuse", String::new(), refuse),
        ("check", String::new(), check),
        ("services", String::new(), services),
        (
            "check_prerouting",
            base("filter", "prerouting", -110),
            line("ct state new jump check"),
        ),
        (
            "check_output",
            base("filter", "output", -110),
            line("ct state new jump check"),
        ),
        (
            "nat_prerouting",
            base("nat", "prerouting", -105),
            line("jump services"),
        ),
        (
            "nat_output",
            base("nat", "output", -105),
            line("jump services"),
        ),
        ("nat_postrouting", base("nat", "postrouting", 95), leaving),
    ];
    let _ = writeln!(text, "table inet {} {{", config.table);
    for (name, base, rules) in chains {
        let _ = writeln!(text, "chain {name} {{\n{base}\n{}\n}}", rules.join("\n"));
    }
    text.push_str("}\n");
}
