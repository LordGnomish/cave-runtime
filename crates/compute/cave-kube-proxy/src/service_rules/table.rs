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
        let _ = writeln!(text, "table inet {table} {{");
        for (name, base, rules) in fixed_chains(config) {
            let _ = writeln!(text, "chain {name} {{\n{base}\n{}\n}}", rules.join("\n"));
        }
        text.push_str("}\n");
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

/// Whether a listing of the chains that are always there has all their rules.
/// `nft` writes rules in its own words, so only their number is compared.
pub(super) fn has_fixed_rules(listing: &str, config: &ServiceRulesConfig) -> bool {
    let is_rule = |line: &&str| {
        let rule = line.strip_prefix("\t\t");
        rule.is_some_and(|rule| {
            !rule.starts_with(char::is_whitespace) && !rule.starts_with("type ")
        })
    };
    let expected = fixed_chains(config).into_iter().map(|c| c.2.len());
    listing.lines().filter(is_rule).count() == expected.sum::<usize>()
}

/// Name, definition and rules of the chains that are the same for all
/// services.
///
/// The checks come before the addresses are changed, and those before what
/// others do at the priorities `dstnat` (-100) and `srcnat` (100): the port
/// mappings and the masquerading of the pod network among them. The first
/// change of an address counts, so a service goes before a mapped port.
fn fixed_chains(config: &ServiceRulesConfig) -> [(&'static str, String, Vec<String>); 8] {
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
    [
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
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rule: &str, ip: &str) -> Table {
        let mut table = Table::default();
        table.chain("all4/shop/web/tcp/80".into(), vec![rule.into()]);
        let verdict = Some("goto all4/shop/web/tcp/80".to_string());
        table.element("services4", format!("{ip} . tcp . 80"), verdict);
        table.clients("to4/shop/web/tcp/80/198.51.100.1/80".into(), true);
        table
    }

    #[test]
    fn a_step_names_only_what_is_different() {
        let old = table("a", "192.0.2.1");
        assert_eq!(old.after(&old, "t"), "");
        assert_eq!(
            table("b", "192.0.2.2").after(&old, "t"),
            "delete element inet t services4 { 192.0.2.1 . tcp . 80 }\n\
             flush chain inet t all4/shop/web/tcp/80\n\
             add rule inet t all4/shop/web/tcp/80 b\n\
             add element inet t services4 { 192.0.2.2 . tcp . 80 : goto all4/shop/web/tcp/80 }\n"
        );
        let none = Table::default();
        assert_eq!(
            none.after(&old, "t"),
            "delete element inet t services4 { 192.0.2.1 . tcp . 80 }\n\
             flush chain inet t all4/shop/web/tcp/80\n\
             delete set inet t to4/shop/web/tcp/80/198.51.100.1/80\n"
        );
        assert_eq!(none.left_over(&old).len(), 1);
        assert!(old.left_over(&none).is_empty());
    }

    #[test]
    fn clients_come_back_where_their_endpoint_still_is() {
        let client = |set: &str, expires| Client {
            set: set.into(),
            ip: "203.0.113.9".parse().unwrap(),
            timeout: 100,
            expires,
        };
        let own = "to4/shop/web/tcp/80/198.51.100.1/80";
        let clients = [client(own, 40), client("to4/gone", 40), client(own, 0)];
        let text = table("a", "192.0.2.1").whole(&ServiceRulesConfig::new("n"), &clients);
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("203.0.113.9")).collect();
        let time = "203.0.113.9 timeout 100s expires 40s";
        assert_eq!(
            lines,
            [format!("add element inet cave_services {own} {{ {time} }}")]
        );
    }

    #[test]
    fn a_listing_without_a_rule_is_noticed() {
        let config = ServiceRulesConfig::new("n");
        let mut listing = String::new();
        for (name, base, rules) in fixed_chains(&config) {
            let _ = writeln!(listing, "table inet t {{\n\tchain {name} {{\n\t\t{base}");
            for rule in rules {
                let _ = writeln!(listing, "\t\t{rule}");
            }
            listing.push_str("\t}\n}\n");
        }
        let listing = listing.replace("\n\t\t\n", "\n");
        assert!(has_fixed_rules(&listing, &config));
        assert!(!has_fixed_rules(
            &listing.replacen("\t\tjump services\n", "", 1),
            &config
        ));
        assert!(!has_fixed_rules("", &config));
    }
}
