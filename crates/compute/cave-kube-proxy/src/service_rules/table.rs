// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The table of nftables as a value, and the scripts that load it or lead
//! from one to the next. A script is one transaction: all of it holds, or
//! nothing.

use super::config::ServiceRulesConfig;
use super::plan::{mark, networks};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// How the names of the sets with clients start, and of the chain that fills
/// each, which has the same name.
const CLIENTS: &str = "to";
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

impl Table {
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

    /// Loads all of it in place of whatever is there.
    pub(super) fn whole(&self, config: &ServiceRulesConfig) -> String {
        let table = &config.table;
        let mut text = remove(table);
        frame(&mut text, config);
        text.push_str(&self.after(&Self::default(), table));
        text
    }

    /// Leads from what an earlier run or somebody else left in the table,
    /// which is `old`, to this one. What stays the same is not touched: when a
    /// whole table is replaced, Linux 6.8 now and then refuses a connection
    /// that arrives in that moment, because it looks into one map before the
    /// change and into the next one after it.
    pub(super) fn instead_of(&self, old: &Self, config: &ServiceRulesConfig) -> String {
        let table = &config.table;
        let mut text = String::new();
        frame(&mut text, config);
        // Whether these sets are there is only known from their chains. To
        // add one that is there changes nothing.
        for (name, ipv4) in old.clients.iter().chain(&self.clients) {
            add_clients(&mut text, table, name, *ipv4);
        }
        text.push_str(&self.after(old, table));
        text
    }

    /// Reads what `nft -j list` says about the chains and the sets of the
    /// table with this name. Nothing when it has no chains. The rules are not
    /// read, so every chain counts as different from any other.
    pub(super) fn read(name: &str, parts: &[Vec<u8>]) -> Option<Self> {
        let parse = |json: &Vec<u8>| serde_json::from_slice(json).unwrap_or_default();
        let answers: Vec<Value> = parts.iter().map(parse).collect();
        let objects = answers.iter().filter_map(|a| a["nftables"].as_array());
        let mut table = Self::default();
        let mut is_there = false;
        for object in objects.flatten() {
            let named = |kind: &str| {
                let is_ours = object[kind]["table"] == name;
                let name = object[kind]["name"].as_str();
                name.filter(|_| is_ours).map(String::from)
            };
            let elements = |kind: &str| object[kind]["elem"].as_array().into_iter().flatten();
            if let Some(chain) = named("chain") {
                is_there = true;
                if let Some(rest) = chain.strip_prefix(CLIENTS) {
                    let ipv4 = rest.starts_with('4');
                    table.clients.insert(chain.clone(), ipv4);
                }
                if !FIXED_CHAINS.contains(&chain.as_str()) {
                    table.chains.insert(chain, Vec::new());
                }
            } else if let Some(set) = named("set") {
                for key in elements("set").filter_map(read_key) {
                    table.elements.insert((set.clone(), key), None);
                }
            } else if let Some(map) = named("map") {
                for element in elements("map") {
                    if let Some(key) = read_key(&element[0]) {
                        let verdict = read_verdict(&element[1]);
                        table.elements.insert((map.clone(), key), verdict);
                    }
                }
            }
        }
        is_there.then_some(table)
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
                add_clients(&mut text, table, name, *ipv4);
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

/// `192.0.2.1`, or `{"concat": ["192.0.2.1", "tcp", 80]}`.
fn read_key(key: &Value) -> Option<String> {
    let part = |part: &Value| match part {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    };
    match key["concat"].as_array() {
        Some(parts) => {
            let parts: Option<Vec<String>> = parts.iter().map(part).collect();
            Some(parts?.join(" . "))
        }
        None => part(key),
    }
}

/// `{"accept": null}`, or `{"goto": {"target": "refuse"}}`.
fn read_verdict(verdict: &Value) -> Option<String> {
    let (word, value) = verdict.as_object()?.iter().next()?;
    Some(match value["target"].as_str() {
        Some(target) => format!("{word} {target}"),
        None => word.clone(),
    })
}

fn address(ipv4: bool) -> &'static str {
    if ipv4 { "ipv4_addr" } else { "ipv6_addr" }
}

fn add_clients(text: &mut String, table: &str, name: &str, ipv4: bool) {
    let address = address(ipv4);
    let kind = format!("{{ type {address}; flags dynamic,timeout; }}");
    let _ = writeln!(text, "add set inet {table} {name} {kind}");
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

/// The sets that are always there, and the types of their keys.
fn fixed_sets() -> Vec<(String, String)> {
    let of_family = |(family, address): (char, &str)| {
        let itself = format!("{address} . {address} . inet_proto . inet_service");
        [
            (format!("cluster_ips{family}"), address.to_string()),
            (format!("itself{family}"), itself),
        ]
    };
    let families = [('4', address(true)), ('6', address(false))];
    families.into_iter().flat_map(of_family).collect()
}

/// The maps that are always there, and the types of their keys.
fn fixed_maps() -> Vec<(String, String)> {
    let of_family = |(family, address): (char, &str)| {
        let by_port = "inet_proto . inet_service";
        let by_address = format!("{address} . {by_port}");
        [
            (format!("services{family}"), by_address.clone()),
            (format!("front{family}"), by_address),
            (format!("node_ports{family}"), by_port.to_string()),
            (format!("front_ports{family}"), by_port.to_string()),
        ]
    };
    let families = [('4', address(true)), ('6', address(false))];
    families.into_iter().flat_map(of_family).collect()
}

/// The names of the sets and of the maps that are always there.
pub(super) fn fixed_names() -> [Vec<String>; 2] {
    let names = |all: Vec<(String, String)>| all.into_iter().map(|(name, _)| name).collect();
    [names(fixed_sets()), names(fixed_maps())]
}

/// Everything that is the same for all services. What is there already stays,
/// and the chains get their rules anew.
fn frame(text: &mut String, config: &ServiceRulesConfig) {
    let table = &config.table;
    let _ = writeln!(text, "table inet {table} {{");
    for (name, key) in fixed_sets() {
        let _ = writeln!(text, "set {name} {{\ntype {key}\n}}");
    }
    for (name, key) in fixed_maps() {
        let _ = writeln!(text, "map {name} {{\ntype {key} : verdict\n}}");
    }
    text.push_str("}\n");
    for (name, base, rules) in fixed_chains(config) {
        let _ = writeln!(text, "add chain inet {table} {name}{base}");
        let _ = writeln!(text, "flush chain inet {table} {name}");
        add_rules(text, table, name, &rules);
    }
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
        format!(" {{ type {kind} hook {hook} priority {priority}; policy accept; }}")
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
    fn a_table_is_read_as_it_was_loaded() {
        let own = "to4/shop/web/tcp/80/198.51.100.1/80";
        let chains = serde_json::json!({ "nftables": [
            { "metainfo": { "version": "1.0.9" } },
            { "chain": { "table": "other", "name": "theirs" } },
            { "chain": { "table": "t", "name": "check" } },
            { "chain": { "table": "t", "name": "all4/shop/web/tcp/80" } },
            { "chain": { "table": "t", "name": own } },
        ] });
        let elements = serde_json::json!({ "nftables": [
            { "set": { "table": "t", "name": "cluster_ips4", "elem": ["192.0.2.1"] } },
            { "map": { "table": "t", "name": "services4", "map": "verdict", "elem": [
                [{ "concat": ["192.0.2.1", "tcp", 80] },
                 { "goto": { "target": "all4/shop/web/tcp/80" } }],
            ] } },
            { "map": { "table": "t", "name": "front4", "elem": [
                [{ "concat": ["192.0.2.1", "tcp", 80] }, { "accept": null }],
            ] } },
            { "map": { "table": "t", "name": "front6" } },
        ] });
        let parts = [chains, elements].map(|json| json.to_string().into_bytes());
        let read = Table::read("t", &parts).unwrap();
        let mut loaded = table("a", "192.0.2.1");
        loaded.chain(own.into(), vec!["b".into()]);
        loaded.element("cluster_ips4", "192.0.2.1".into(), None);
        let at = "192.0.2.1 . tcp . 80".to_string();
        loaded.element("front4", at, Some("accept".into()));
        // Only the rules of the chains are written again.
        assert_eq!(
            loaded.after(&read, "t"),
            format!(
                "flush chain inet t all4/shop/web/tcp/80\n\
                 add rule inet t all4/shop/web/tcp/80 a\n\
                 flush chain inet t {own}\n\
                 add rule inet t {own} b\n"
            )
        );
        // A set can be missing next to its chain, so it is made before it
        // goes.
        let gone = Table::default().instead_of(&read, &ServiceRulesConfig::new("n"));
        let [add, delete] = ["add", "delete"].map(|word| {
            gone.find(&format!("{word} set inet cave_services {own}"))
                .unwrap()
        });
        assert!(add < delete);
        assert_eq!(Table::read("none", &parts), None);
    }

    #[test]
    fn a_listing_without_a_rule_is_noticed() {
        let config = ServiceRulesConfig::new("n");
        let mut listing = String::new();
        for (name, base, rules) in fixed_chains(&config) {
            let base = base.trim_matches([' ', '{', '}']);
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
