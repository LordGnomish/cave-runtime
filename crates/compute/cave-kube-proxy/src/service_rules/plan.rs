// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From services and endpoints to rules.

use super::cluster::{Cluster, Endpoint, Key, Port, Protocol, Service};
use super::config::ServiceRulesConfig;
use super::table::Table;
use ipnet::IpNet;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

/// An address and a port.
pub(super) type Place = (IpAddr, u16);

/// Where datagrams of services arrive, and the endpoints that work.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Datagrams {
    pub(super) by_address: BTreeMap<Place, BTreeSet<Place>>,
    /// By family (true for IPv4) and number, on the addresses of the node.
    pub(super) by_node_port: BTreeMap<(bool, u16), BTreeSet<Place>>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) table: Table,
    pub(super) datagrams: Datagrams,
    /// Port and number of ready endpoints here, for each service with a
    /// health port.
    pub(super) health: BTreeMap<Key, (u16, usize)>,
    /// What services ask for and do not get.
    pub(super) warnings: BTreeSet<String>,
}

/// An endpoint of a service with session affinity is a set of its own, and
/// the time that `nft` takes grows with the square of their number: ten
/// thousand take some ten seconds. This is the limit for one service, and
/// that for all.
const MOST_SETS: usize = 500;
const MOST_SETS_IN_ALL: usize = 4000;

/// Makes the rules for all services but those in `left_out`.
pub(super) fn plan(
    cluster: &Cluster,
    config: &ServiceRulesConfig,
    left_out: &BTreeSet<Key>,
) -> Plan {
    let mut plan = Plan::default();
    let mut fronts = Vec::new();
    let mut sets = 0;
    let services = cluster
        .services()
        .filter(|(key, _)| !left_out.contains(key));
    for (key, service) in services {
        if let Some(port) = service.health_port {
            let count = cluster.ready_here(key, &config.node);
            plan.health.insert(key.clone(), (port, count));
        }
        let first = fronts.len();
        for ipv4 in [true, false] {
            // One address of each family at most.
            let ip = service.cluster_ips.iter().find(|ip| ip.is_ipv4() == ipv4);
            let Some(&ip) = ip else { continue };
            for port in &service.ports {
                let endpoints = cluster.endpoints(key, port, ipv4);
                let mut front = Front {
                    key,
                    service,
                    port,
                    ip,
                    config,
                    usable: Usable::default(),
                    serving: BTreeSet::new(),
                    affinity: service.affinity,
                    node_port: None,
                    outside_ips: Vec::new(),
                };
                front.usable = Usable::choose(&endpoints, &front, cluster.zone());
                let serving = endpoints.iter().filter(|(_, e)| e.serving);
                front.serving = serving.map(|(place, _)| *place).collect();
                fronts.push(front);
            }
        }
        if service.affinity.is_some() {
            let needed = fronts[first..].iter().map(|f| f.usable.count());
            let needed: usize = needed.sum();
            if needed > MOST_SETS || sets + needed > MOST_SETS_IN_ALL {
                plan.warnings.insert(format!(
                    "{}/{}: too many endpoints for session affinity, going on without",
                    key.0, key.1
                ));
                fronts[first..].iter_mut().for_each(|f| f.affinity = None);
            } else {
                sets += needed;
            }
        }
    }
    // Every ClusterIP is that of its service. What a service wants besides is
    // looked at after that, and the first one to ask for it has it.
    let services = cluster.services();
    let cluster_ips: BTreeSet<&IpAddr> = services.flat_map(|(_, s)| &s.cluster_ips).collect();
    let mut taken = BTreeSet::new();
    let mut taken_ports = BTreeSet::new();
    for front in &mut fronts {
        let (protocol, number) = (front.port.protocol, front.port.number);
        let (namespace, name) = front.key;
        let service = front.service;
        let ips = service.external_ips.iter().chain(&service.balancer_ips);
        let ips: BTreeSet<&IpAddr> = ips.filter(|ip| ip.is_ipv4() == front.ipv4()).collect();
        for ip in ips {
            // It has that one anyway.
            if *ip == front.ip {
                continue;
            }
            if cluster_ips.contains(ip) || !taken.insert((*ip, protocol, number)) {
                plan.warnings.insert(format!(
                    "{namespace}/{name}: {ip} belongs to another service, leaving it out"
                ));
            } else {
                front.outside_ips.push(*ip);
            }
        }
        if let Some(port) = front.port.node_port {
            if taken_ports.insert((front.ipv4(), protocol, port)) {
                front.node_port = Some(port);
            } else {
                plan.warnings.insert(format!(
                    "{namespace}/{name}: another service has the node port {port}"
                ));
            }
        }
    }
    for front in fronts {
        front.rules(&mut plan.table);
        if front.port.protocol == Protocol::Udp {
            let number = front.port.number;
            for ip in std::iter::once(&front.ip).chain(&front.outside_ips) {
                let by_address = &mut plan.datagrams.by_address;
                by_address.insert((*ip, number), front.serving.clone());
            }
            if let Some(number) = front.node_port {
                let by_node_port = &mut plan.datagrams.by_node_port;
                by_node_port.insert((front.ipv4(), number), front.serving);
            }
        }
    }
    plan
}

/// One port of a service in one family of addresses.
struct Front<'a> {
    key: &'a Key,
    service: &'a Service,
    port: &'a Port,
    ip: IpAddr,
    config: &'a ServiceRulesConfig,
    usable: Usable,
    /// The endpoints that still work, also for flows from before.
    serving: BTreeSet<Place>,
    /// For how many seconds a client stays with its endpoint.
    affinity: Option<u32>,
    /// What it has besides its ClusterIP.
    node_port: Option<u16>,
    outside_ips: Vec<IpAddr>,
}

/// The endpoints that get traffic (`CategorizeEndpoints` in
/// pkg/proxy/topology.go).
#[derive(Debug, Default)]
struct Usable {
    everywhere: Vec<Place>,
    here: Vec<Place>,
    /// Whether any endpoint works anywhere.
    any: bool,
    /// Those of this node, for the way of a pod to itself.
    of_node: BTreeSet<Place>,
}

impl Usable {
    /// How many endpoints there are to choose from.
    fn count(&self) -> usize {
        let all: BTreeSet<&Place> = self.everywhere.iter().chain(&self.here).collect();
        all.len()
    }

    fn choose(
        endpoints: &BTreeMap<Place, &Endpoint>,
        front: &Front<'_>,
        zone: Option<&str>,
    ) -> Self {
        let node = front.config.node.as_str();
        let is_here = |e: &Endpoint| e.node.as_deref() == Some(node);
        let ready = |e: &Endpoint| e.ready;
        let ending = |e: &Endpoint| e.serving && e.terminating;
        // Those that are ready, or else those that end and still work.
        let choose = |wanted: &dyn Fn(&Endpoint) -> bool| -> Vec<Place> {
            let pick = |state: &dyn Fn(&Endpoint) -> bool| -> Vec<Place> {
                let picked = endpoints.iter().filter(|(_, e)| state(e) && wanted(e));
                picked.map(|(place, _)| *place).collect()
            };
            let places = pick(&ready);
            match places.is_empty() {
                true => pick(&ending),
                false => places,
            }
        };
        // Hints count when every ready endpoint has one and one of them is
        // for this node, or for its zone.
        let is_ready = || endpoints.values().filter(|e| e.ready);
        let for_node = |e: &Endpoint| e.for_nodes.iter().any(|n| n == node);
        let for_zone = |e: &Endpoint| e.for_zones.iter().any(|z| Some(z.as_str()) == zone);
        let everywhere = if is_ready().all(|e| !e.for_nodes.is_empty())
            && is_ready().any(|e| for_node(e))
        {
            choose(&for_node)
        } else if is_ready().all(|e| !e.for_zones.is_empty()) && is_ready().any(|e| for_zone(e)) {
            choose(&for_zone)
        } else {
            choose(&|_| true)
        };
        Self {
            everywhere,
            here: choose(&is_here),
            any: endpoints.values().any(|e| ready(e) || ending(e)),
            of_node: endpoints
                .iter()
                .filter(|(_, e)| is_here(e))
                .map(|(place, _)| *place)
                .collect(),
        }
    }
}

/// An address and a port as nftables writes them.
fn target((ip, port): Place) -> String {
    match ip {
        IpAddr::V4(ip) => format!("{ip}:{port}"),
        IpAddr::V6(ip) => format!("[{ip}]:{port}"),
    }
}

/// The networks of one family, joined where they overlap, as nftables takes
/// them. Nothing when there are none.
pub(super) fn networks(nets: &[IpNet], ipv4: bool) -> Option<String> {
    let nets: Vec<IpNet> = nets
        .iter()
        .filter(|net| net.addr().is_ipv4() == ipv4)
        .copied()
        .collect();
    let nets = IpNet::aggregate(&nets);
    if nets.is_empty() {
        return None;
    }
    let texts: Vec<String> = nets.iter().map(IpNet::to_string).collect();
    Some(format!("{{ {} }}", texts.join(", ")))
}

pub(super) fn mark(mark: u32) -> String {
    format!("meta mark set meta mark | {mark:#x}")
}

impl Front<'_> {
    fn ipv4(&self) -> bool {
        self.ip.is_ipv4()
    }

    fn family(&self) -> (&'static str, char) {
        if self.ipv4() {
            ("ip", '4')
        } else {
            ("ip6", '6')
        }
    }

    /// The name of a chain of this port. Names of Kubernetes have at most 63
    /// characters, those of nftables 255.
    fn chain(&self, kind: &str) -> String {
        let (namespace, name) = self.key;
        let number = self.port.number;
        let protocol = self.port.protocol.name();
        let family = self.family().1;
        format!("{kind}{family}/{namespace}/{name}/{protocol}/{number}")
    }

    fn rules(&self, table: &mut Table) {
        let (service, usable) = (self.service, &self.usable);
        let (_, family) = self.family();
        let protocol = self.port.protocol.name();
        let at = |ip: IpAddr| format!("{ip} . {protocol} . {}", self.port.number);
        let is_outside = self.node_port.is_some() || !self.outside_ips.is_empty();
        let (everywhere, here) = (self.chain("all"), self.chain("here"));
        if !usable.everywhere.is_empty() && (!service.internal_local || is_outside) {
            self.spread(table, &everywhere, &usable.everywhere);
        }
        let uses_here = service.internal_local || service.external_local && is_outside;
        if !usable.here.is_empty() && uses_here {
            self.spread(table, &here, &usable.here);
        }
        for place in &usable.of_node {
            let (ip, port) = place;
            let key = format!("{ip} . {ip} . {protocol} . {port}");
            table.element(&format!("itself{family}"), key, None);
        }

        // From inside.
        table.element(&format!("cluster_ips{family}"), self.ip.to_string(), None);
        let (chain, places) = match service.internal_local {
            true => (&here, &usable.here),
            false => (&everywhere, &usable.everywhere),
        };
        let verdict = if !places.is_empty() {
            table.element(&format!("services{family}"), at(self.ip), goto(chain));
            "accept"
        } else if usable.any {
            "drop"
        } else {
            "goto refuse"
        };
        table.element(&format!("front{family}"), at(self.ip), Some(verdict.into()));

        // From outside.
        if !is_outside {
            return;
        }
        let refuse = (!usable.any).then(|| "goto refuse".to_string());
        let out = self.chain("out");
        if usable.any {
            table.chain(out.clone(), self.outside_rules(&everywhere, &here));
        }
        if let Some(number) = self.node_port {
            let key = format!("{protocol} . {number}");
            match &refuse {
                None => table.element(&format!("node_ports{family}"), key, goto(&out)),
                refuse => table.element(&format!("front_ports{family}"), key, refuse.clone()),
            }
        }
        let sources = self.sources();
        if let Some(sources) = sources.as_ref() {
            let mut rules = Vec::new();
            if let Some(nets) = sources {
                let (family, _) = self.family();
                let verdict = refuse.as_deref().unwrap_or("accept");
                rules.push(format!("{family} saddr {nets} {verdict}"));
            }
            rules.push("drop".into());
            table.chain(self.chain("from"), rules);
        }
        for &ip in &self.outside_ips {
            if usable.any {
                table.element(&format!("services{family}"), at(ip), goto(&out));
            }
            // An address can be both; then the networks count.
            let verdict = match service.balancer_ips.contains(&ip) && sources.is_some() {
                true => goto(&self.chain("from")),
                false => refuse.clone(),
            };
            if verdict.is_some() {
                table.element(&format!("front{family}"), at(ip), verdict);
            }
        }
    }

    /// Whether there are limits on who reaches the balancer, and the networks
    /// of this family that do. As in kube-proxy, limits that are all of the
    /// other family do not count for this one.
    fn sources(&self) -> Option<Option<String>> {
        let sources = self.service.balancer_sources.as_ref()?;
        let ours = networks(sources, self.ipv4());
        let balancer_ips = &self.service.balancer_ips;
        let is_balanced = self.outside_ips.iter().any(|ip| balancer_ips.contains(ip));
        (is_balanced && (ours.is_some() || sources.is_empty())).then_some(ours)
    }

    fn outside_rules(&self, everywhere: &str, here: &str) -> Vec<String> {
        let usable = &self.usable;
        let mark = mark(self.config.masquerade_mark);
        if !self.service.external_local {
            // The answer has to come back here, wherever the endpoint is.
            return match usable.everywhere.is_empty() {
                true => vec!["drop".into()],
                false => vec![mark, format!("goto {everywhere}")],
            };
        }
        let mut rules = Vec::new();
        if !usable.everywhere.is_empty() {
            // Pods and the node itself are not outside; for them it is as if
            // the balancer had sent them to a node with an endpoint.
            if let Some(pods) = networks(&self.config.pod_ranges, self.ipv4()) {
                let (family, _) = self.family();
                rules.push(format!("{family} saddr {pods} goto {everywhere}"));
            }
            rules.push(format!("fib saddr type local {mark}"));
            rules.push(format!("fib saddr type local goto {everywhere}"));
        }
        rules.push(match usable.here.is_empty() {
            true => "drop".into(),
            false => format!("goto {here}"),
        });
        rules
    }

    /// A chain that takes one of the endpoints.
    ///
    /// Its last rule takes the first of them without asking. A packet can be in
    /// the old rules when new ones come: the kernel goes on with the old chain,
    /// but the map in it is empty for everybody from that moment on. Without
    /// another rule the kernel would remember that this connection is led
    /// nowhere, and all its packets would go the same way.
    fn spread(&self, table: &mut Table, chain: &str, places: &[Place]) {
        let (family, _) = self.family();
        let protocol = self.port.protocol.name();
        let to = format!("meta l4proto {protocol} dnat {family} to");
        let Some(seconds) = self.affinity else {
            let mut rules = Vec::new();
            if places.len() > 1 {
                let places = places.iter().enumerate();
                let map: Vec<String> = places
                    .map(|(i, (ip, port))| format!("{i} : {ip} . {port}"))
                    .collect();
                let count = map.len();
                let map = map.join(", ");
                rules.push(format!("{to} numgen random mod {count} map {{ {map} }}"));
            }
            rules.extend(
                places
                    .first()
                    .map(|first| format!("{to} {}", target(*first))),
            );
            return table.chain(chain.into(), rules);
        };
        // Each endpoint has a set of the clients that belong to it.
        let mut rules = Vec::new();
        let mut map = Vec::new();
        for (i, place) in places.iter().enumerate() {
            let (ip, port) = place;
            let ip = ip.to_string().replace(':', ".");
            let own = format!("{}/{ip}/{port}", self.chain("to"));
            rules.push(format!("{family} saddr @{own} goto {own}"));
            map.push(format!("{i} : goto {own}"));
            table.clients(own.clone(), self.ipv4());
            let remember = format!("update @{own} {{ {family} saddr timeout {seconds}s }}");
            table.chain(own, vec![remember, format!("{to} {}", target(*place))]);
        }
        let count = map.len();
        let first = map
            .first()
            .and_then(|first| Some(first.split_once(" : ")?.1.to_string()));
        let map = map.join(", ");
        rules.push(format!("numgen random mod {count} vmap {{ {map} }}"));
        rules.extend(first);
        table.chain(chain.into(), rules);
    }
}

fn goto(chain: &str) -> Option<String> {
    Some(format!("goto {chain}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1 as core;
    use k8s_openapi::api::discovery::v1::EndpointSlice;
    use serde_json::{Value, json};

    fn script(services: Value, slices: Value) -> String {
        let mut cluster = Cluster::default();
        cluster.replace::<core::Service>(serde_json::from_value(services).unwrap());
        cluster.replace::<EndpointSlice>(serde_json::from_value(slices).unwrap());
        let config = ServiceRulesConfig::new("node-a");
        plan(&cluster, &config, &BTreeSet::new())
            .table
            .whole(&config)
    }

    fn service(name: &str, spec: Value) -> Value {
        json!({ "metadata": { "namespace": "shop", "name": name }, "spec": spec })
    }

    fn slice(kind: &str, ips: &[&str]) -> Value {
        let ip = |ip: &&str| json!({ "addresses": [ip], "nodeName": "node-b" });
        let labels = json!({ "kubernetes.io/service-name": "web" });
        json!({
            "metadata": { "namespace": "shop", "name": kind, "labels": labels },
            "addressType": kind, "ports": [{ "name": "http", "port": 8080 }],
            "endpoints": ips.iter().map(ip).collect::<Vec<_>>(),
        })
    }

    #[test]
    fn each_family_has_its_own_rules() {
        let spec = json!({
            "clusterIP": "192.0.2.1", "clusterIPs": ["192.0.2.1", "2001:db8::1"],
            "ports": [{ "name": "http", "port": 80 }],
        });
        let slices = json!([
            slice("IPv4", &["198.51.100.1"]),
            slice("IPv6", &["2001:db8:2::1", "2001:db8:2::2"]),
        ]);
        let text = script(json!([service("web", spec)]), slices);
        for line in [
            "add rule inet cave_services all4/shop/web/tcp/80 \
             meta l4proto tcp dnat ip to 198.51.100.1:8080",
            "add rule inet cave_services all6/shop/web/tcp/80 \
             meta l4proto tcp dnat ip6 to numgen random mod 2 \
             map { 0 : 2001:db8:2::1 . 8080, 1 : 2001:db8:2::2 . 8080 }",
            "add element inet cave_services services6 \
             { 2001:db8::1 . tcp . 80 : goto all6/shop/web/tcp/80 }",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }

    /// While rules are exchanged, a packet in the old rule can find its map
    /// empty already. It has to go somewhere all the same.
    #[test]
    fn a_packet_that_finds_no_endpoint_in_the_map_still_gets_one() {
        let ips = ["198.51.100.1", "198.51.100.2"];
        let rules = |spec: Value| {
            let text = script(json!([service("web", spec)]), json!([slice("IPv4", &ips)]));
            let of_chain = "add rule inet cave_services all4/shop/web/tcp/80 ";
            let rules = text.lines().filter_map(|l| l.strip_prefix(of_chain));
            rules.map(String::from).collect::<Vec<_>>()
        };
        let ports = json!([{ "name": "http", "port": 80 }]);
        let plain = rules(json!({ "clusterIP": "192.0.2.1", "ports": ports }));
        assert_eq!(plain.len(), 2, "{plain:?}");
        assert_eq!(plain[1], "meta l4proto tcp dnat ip to 198.51.100.1:8080");
        let affinity = rules(json!({
            "clusterIP": "192.0.2.1", "ports": ports, "sessionAffinity": "ClientIP",
        }));
        let last = affinity.last().unwrap();
        assert_eq!(last, "goto to4/shop/web/tcp/80/198.51.100.1/8080");
    }

    #[test]
    fn limits_for_the_values_of_a_service() {
        let spec = |seconds: i64| {
            json!({
                "clusterIP": "192.0.2.1", "ports": [{ "name": "http", "port": 80 }],
                "sessionAffinity": "ClientIP",
                "sessionAffinityConfig": { "clientIP": { "timeoutSeconds": seconds } },
            })
        };
        let one = json!([slice("IPv4", &["198.51.100.1"])]);
        for (seconds, expected) in [(1, 1), (86_400, 86_400), (100_000_000, 86_400)] {
            let text = script(json!([service("web", spec(seconds))]), one.clone());
            let timeout = format!("ip saddr timeout {expected}s }}");
            assert!(text.contains(&timeout), "{seconds}");
        }
        // Each endpoint with affinity is a set, and nft is slow with many.
        let ips = |count: usize| -> Vec<String> {
            let ip = |i: usize| format!("10.77.{}.{}", i / 250, i % 250 + 1);
            (0..count).map(ip).collect()
        };
        for (count, sets) in [(MOST_SETS, MOST_SETS), (MOST_SETS + 1, 0)] {
            let ips = ips(count);
            let ips: Vec<&str> = ips.iter().map(String::as_str).collect();
            let services = json!([service("web", spec(60))]);
            let text = script(services, json!([slice("IPv4", &ips)]));
            assert_eq!(text.matches("add set ").count(), sets);
            assert!(text.contains("goto all4/shop/web/tcp/80"));
        }
    }

    #[test]
    fn limits_for_all_services_together() {
        let spec = |i: usize| {
            json!({
                "clusterIP": format!("192.0.2.{i}"), "sessionAffinity": "ClientIP",
                "ports": [{ "name": "http", "port": 80 }],
            })
        };
        let ips: Vec<String> = (0..400)
            .map(|i| format!("10.77.{}.{}", i / 250, i % 250 + 1))
            .collect();
        let ips: Vec<&str> = ips.iter().map(String::as_str).collect();
        let (mut services, mut slices) = (Vec::new(), Vec::new());
        for i in 1..=12 {
            let name = format!("web{i}");
            services.push(service(&name, spec(i)));
            let mut slice = slice("IPv4", &ips);
            slice["metadata"]["name"] = json!(name);
            slice["metadata"]["labels"]["kubernetes.io/service-name"] = json!(name);
            slices.push(slice);
        }
        let text = script(json!(services), json!(slices));
        // Ten services with 400 endpoints each, and two go on without.
        assert_eq!(text.matches("add set ").count(), MOST_SETS_IN_ALL);
        assert_eq!(text.matches("goto all4/shop/web").count(), 12);
    }

    #[test]
    fn a_service_can_name_its_own_address() {
        let mut cluster = Cluster::default();
        let spec = json!({
            "clusterIP": "192.0.2.1", "externalIPs": ["192.0.2.1"],
            "ports": [{ "name": "http", "port": 80 }],
        });
        let services = json!([service("web", spec)]);
        cluster.replace::<core::Service>(serde_json::from_value(services).unwrap());
        let plan = plan(
            &cluster,
            &ServiceRulesConfig::new("node-a"),
            &BTreeSet::new(),
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn an_address_belongs_to_one_service() {
        let mut other = service(
            "aaa",
            json!({
                "clusterIP": "192.0.2.9", "externalIPs": ["192.0.2.1", "203.0.113.7"],
                "ports": [{ "name": "http", "port": 80, "nodePort": 30080 }],
            }),
        );
        let ingress = json!([{ "ip": "192.0.2.1" }]);
        other["status"] = json!({ "loadBalancer": { "ingress": ingress } });
        let web = json!({
            "clusterIP": "192.0.2.1", "externalIPs": ["203.0.113.7"],
            "ports": [{ "name": "http", "port": 80, "nodePort": 30080 }],
        });
        // `web` has endpoints and `aaa` has none.
        let slices = json!([slice("IPv4", &["198.51.100.1"])]);
        let text = script(json!([other, service("web", web)]), slices);
        let line = |set: &str| {
            let start = format!("add element inet cave_services {set} ");
            let line = text.lines().find(|l| l.starts_with(&start));
            line.unwrap_or_default().to_string()
        };
        // A ClusterIP is that of its service.
        let own = "192.0.2.1 . tcp . 80 : goto all4/shop/web/tcp/80";
        assert_eq!(
            line("services4"),
            format!("add element inet cave_services services4 {{ {own} }}")
        );
        assert!(line("front4").contains("192.0.2.1 . tcp . 80 : accept"));
        // The first one has the other address and the port of the node, with
        // all that belongs to them.
        assert!(line("front4").contains("203.0.113.7 . tcp . 80 : goto refuse"));
        assert!(line("front_ports4").contains("tcp . 30080 : goto refuse"));
        assert_eq!(line("node_ports4"), "");
    }

    #[test]
    fn a_name_that_kubernetes_does_not_allow_is_left_out() {
        let spec = json!({ "clusterIP": "192.0.2.7", "ports": [{ "port": 80 }] });
        for name in ["web } }", "web\nflush ruleset", "Web", ""] {
            let text = script(json!([service(name, spec.clone())]), json!([]));
            assert!(!text.contains("192.0.2.7"), "{name:?}: {text}");
        }
        let text = script(json!([service("web", spec)]), json!([]));
        assert!(
            text.contains("192.0.2.7 . tcp . 80 : goto refuse"),
            "{text}"
        );
    }

    #[test]
    fn networks_that_overlap_are_joined() {
        let nets: Vec<IpNet> = [
            "192.0.2.0/25",
            "192.0.2.128/25",
            "192.0.2.5/32",
            "2001:db8::/32",
        ]
        .map(|n| n.parse().unwrap())
        .into();
        assert_eq!(networks(&nets, true).unwrap(), "{ 192.0.2.0/24 }");
        assert_eq!(networks(&nets, false).unwrap(), "{ 2001:db8::/32 }");
        assert_eq!(networks(&nets[..3], false), None);
    }

    #[test]
    fn limits_of_a_balancer() {
        let text = |ranges: Value| {
            let mut service = service(
                "web",
                json!({
                    "type": "LoadBalancer", "clusterIP": "192.0.2.1",
                    "loadBalancerSourceRanges": ranges,
                    "ports": [{ "name": "http", "port": 80 }],
                }),
            );
            let ingress = json!([{ "ip": "203.0.113.5" }]);
            service["status"] = json!({ "loadBalancer": { "ingress": ingress } });
            script(json!([service]), json!([slice("IPv4", &["198.51.100.1"])]))
        };
        let from = "add rule inet cave_services from4/shop/web/tcp/80";
        let some = text(json!([" 192.0.2.0/24", "2001:db8::/32"]));
        assert!(some.contains(&format!(
            "{from} ip saddr {{ 192.0.2.0/24 }} accept\n{from} drop"
        )));
        // None that can be read: nobody, and not everybody.
        let none = text(json!(["192.0.2.0"]));
        assert!(
            none.contains(&format!("{from} drop")) && !none.contains(" saddr {"),
            "{none}"
        );
        // Only for the other family, or no limits.
        for ranges in [json!(["2001:db8::/32"]), json!([])] {
            assert!(!text(ranges).contains(from));
        }
    }
}
