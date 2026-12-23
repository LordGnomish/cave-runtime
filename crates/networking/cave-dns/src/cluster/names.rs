// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is known about the cluster, and which addresses belong to a name.

use k8s_openapi::api::core::v1 as core;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::IpAddr;

/// Namespace and name.
type Key = (String, String);

const SERVICE_NAME: &str = "kubernetes.io/service-name";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Port {
    /// Empty for a port without a name.
    name: String,
    /// In lower case.
    protocol: String,
    number: u16,
}

impl Port {
    fn new(name: Option<&String>, protocol: Option<&String>, number: i32) -> Option<Self> {
        Some(Self {
            name: name.map(|n| n.to_ascii_lowercase()).unwrap_or_default(),
            protocol: protocol.map_or("tcp".into(), |p| p.to_ascii_lowercase()),
            number: number.try_into().ok()?,
        })
    }
}

#[derive(Debug)]
enum Kind {
    External(String),
    Headless,
    Addresses(Vec<IpAddr>),
}

#[derive(Debug)]
struct Service {
    kind: Kind,
    ports: Vec<Port>,
    not_ready_too: bool,
}

#[derive(Debug)]
struct Endpoint {
    host: Option<String>,
    addresses: Vec<IpAddr>,
    ready: bool,
}

impl Endpoint {
    /// The name of an address below the name of its service.
    fn host(&self, ip: IpAddr) -> String {
        match &self.host {
            Some(host) => host.clone(),
            None => host_of(ip),
        }
    }
}

/// The name CoreDNS gives an address without a host name.
fn host_of(ip: IpAddr) -> String {
    let mut host = ip.to_string().replace(['.', ':'], "-");
    if host.ends_with('-') {
        host.push('0');
    }
    host
}

/// The address that [`host_of`] made a name from.
fn address_of(host: &str) -> Option<IpAddr> {
    let v4 = host.replace('-', ".").parse().ok().map(IpAddr::V4);
    v4.or_else(|| host.replace('-', ":").parse().ok().map(IpAddr::V6))
}

#[derive(Debug)]
struct Slice {
    service: Key,
    ports: Vec<Port>,
    endpoints: Vec<Endpoint>,
}

/// One address behind a name.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) ip: IpAddr,
    /// Nothing for an endpoint of a service without ports.
    pub(super) port: Option<u16>,
    /// The labels in front of the zone that the address is known by.
    pub(super) name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// No such name.
    Nothing,
    /// The name is there and has no records of its own.
    Empty,
    /// The name stands for another one.
    Alias(String),
    Targets(Vec<Target>),
}

#[derive(Debug, Default)]
pub(super) struct Names {
    namespaces: HashSet<String>,
    services: HashMap<Key, Service>,
    slices: HashMap<Key, Slice>,
    slices_of: HashMap<Key, BTreeSet<Key>>,
    service_ips: HashMap<IpAddr, BTreeSet<Key>>,
    /// The slices an address is in.
    endpoint_ips: HashMap<IpAddr, BTreeSet<Key>>,
    /// Which kinds of objects are known in full.
    known: [bool; 3],
}

/// A kind of object that names are made from.
pub(super) trait Tracked: Sized {
    const NUMBER: usize;
    fn put(self, names: &mut Names);
    fn remove(names: &mut Names, key: &Key);
    fn keys(names: &Names) -> Vec<Key>;
    fn key(&self) -> Key;
}

fn key(metadata: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta) -> Key {
    (
        metadata.namespace.clone().unwrap_or_default(),
        metadata.name.clone().unwrap_or_default(),
    )
}

fn unlink<K: std::hash::Hash + Eq>(index: &mut HashMap<K, BTreeSet<Key>>, at: &K, key: &Key) {
    if let Some(keys) = index.get_mut(at) {
        keys.remove(key);
        if keys.is_empty() {
            index.remove(at);
        }
    }
}

fn addresses<'a>(texts: impl IntoIterator<Item = &'a String>) -> Vec<IpAddr> {
    texts.into_iter().filter_map(|t| t.parse().ok()).collect()
}

impl Tracked for core::Namespace {
    const NUMBER: usize = 0;

    fn put(self, names: &mut Names) {
        names.namespaces.insert(key(&self.metadata).1);
    }

    fn remove(names: &mut Names, key: &Key) {
        names.namespaces.remove(&key.1);
    }

    fn keys(names: &Names) -> Vec<Key> {
        let names = names.namespaces.iter();
        names.map(|n| (String::new(), n.clone())).collect()
    }

    fn key(&self) -> Key {
        key(&self.metadata)
    }
}

impl Tracked for core::Service {
    const NUMBER: usize = 1;

    fn put(self, names: &mut Names) {
        let key = key(&self.metadata);
        Self::remove(names, &key);
        let spec = self.spec.unwrap_or_default();
        let kind = if spec.type_.as_deref() == Some("ExternalName") {
            Kind::External(spec.external_name.unwrap_or_default())
        } else {
            // `clusterIPs` holds the first one as well; an old object can
            // have `clusterIP` alone.
            let texts = match spec.cluster_ips {
                Some(ips) if !ips.is_empty() => ips,
                _ => spec.cluster_ip.into_iter().collect(),
            };
            if texts.iter().any(|ip| ip == "None") {
                Kind::Headless
            } else {
                Kind::Addresses(addresses(&texts))
            }
        };
        if let Kind::Addresses(ips) = &kind {
            for ip in ips {
                let keys = names.service_ips.entry(*ip).or_default();
                keys.insert(key.clone());
            }
        }
        let ports = spec.ports.unwrap_or_default();
        let ports = ports
            .iter()
            .filter_map(|p| Port::new(p.name.as_ref(), p.protocol.as_ref(), p.port));
        let service = Service {
            kind,
            ports: ports.collect(),
            not_ready_too: spec.publish_not_ready_addresses.unwrap_or(false),
        };
        names.services.insert(key, service);
    }

    fn remove(names: &mut Names, key: &Key) {
        if let Some(Service {
            kind: Kind::Addresses(ips),
            ..
        }) = names.services.remove(key)
        {
            for ip in ips {
                unlink(&mut names.service_ips, &ip, key);
            }
        }
    }

    fn keys(names: &Names) -> Vec<Key> {
        names.services.keys().cloned().collect()
    }

    fn key(&self) -> Key {
        key(&self.metadata)
    }
}

impl Tracked for EndpointSlice {
    const NUMBER: usize = 2;

    fn put(self, names: &mut Names) {
        let key = key(&self.metadata);
        Self::remove(names, &key);
        let labels = self.metadata.labels.unwrap_or_default();
        let Some(service) = labels.get(SERVICE_NAME) else {
            return;
        };
        let service = (key.0.clone(), service.clone());
        let endpoints: Vec<Endpoint> = self
            .endpoints
            .unwrap_or_default()
            .into_iter()
            .map(|endpoint| Endpoint {
                host: endpoint
                    .hostname
                    .filter(|h| !h.is_empty())
                    .map(|h| h.to_ascii_lowercase()),
                addresses: addresses(&endpoint.addresses),
                // Not known is ready (discovery/v1, EndpointConditions).
                ready: endpoint.conditions.and_then(|c| c.ready) != Some(false),
            })
            .collect();
        for ip in endpoints.iter().flat_map(|e| &e.addresses) {
            let keys = names.endpoint_ips.entry(*ip).or_default();
            keys.insert(key.clone());
        }
        let ports = self.ports.unwrap_or_default();
        let ports = ports
            .iter()
            .filter_map(|p| Port::new(p.name.as_ref(), p.protocol.as_ref(), p.port?));
        let slice = Slice {
            service: service.clone(),
            ports: ports.collect(),
            endpoints,
        };
        let slices = names.slices_of.entry(service).or_default();
        slices.insert(key.clone());
        names.slices.insert(key, slice);
    }

    fn remove(names: &mut Names, key: &Key) {
        let Some(slice) = names.slices.remove(key) else {
            return;
        };
        unlink(&mut names.slices_of, &slice.service, key);
        for ip in slice.endpoints.iter().flat_map(|e| &e.addresses) {
            unlink(&mut names.endpoint_ips, ip, key);
        }
    }

    fn keys(names: &Names) -> Vec<Key> {
        names.slices.keys().cloned().collect()
    }

    fn key(&self) -> Key {
        key(&self.metadata)
    }
}

impl Names {
    /// Takes these objects for all there are of the kind.
    pub(super) fn replace<T: Tracked>(&mut self, objects: Vec<T>) {
        let there: HashSet<Key> = objects.iter().map(T::key).collect();
        for key in T::keys(self) {
            if !there.contains(&key) {
                T::remove(self, &key);
            }
        }
        for object in objects {
            object.put(self);
        }
        self.known[T::NUMBER] = true;
    }

    pub(super) fn knows_everything(&self) -> bool {
        self.known.iter().all(|known| *known)
    }

    /// Looks up a name by its labels in front of the zone, in lower case.
    pub(super) fn find(&self, labels: &[&str], pods_by_address: bool) -> Found {
        match labels {
            ["svc" | "pod"] => Found::Empty,
            [rest @ .., namespace, "svc"] if self.namespaces.contains(*namespace) => {
                self.find_service(rest, namespace)
            }
            [rest @ .., namespace, "pod"]
                if pods_by_address && self.namespaces.contains(*namespace) =>
            {
                match rest {
                    [] => Found::Empty,
                    [host] => match address_of(host) {
                        Some(ip) => Found::Targets(vec![Target {
                            ip,
                            port: None,
                            name: format!("{host}.{namespace}.pod"),
                        }]),
                        None => Found::Nothing,
                    },
                    _ => Found::Nothing,
                }
            }
            _ => Found::Nothing,
        }
    }

    fn find_service(&self, labels: &[&str], namespace: &str) -> Found {
        let Some((name, rest)) = labels.split_last() else {
            return Found::Empty;
        };
        let key = (namespace.to_string(), name.to_string());
        let Some(service) = self.services.get(&key) else {
            return Found::Nothing;
        };
        // Which endpoint, and which port and protocol.
        let (host, port) = match rest {
            [] => (None, None),
            [protocol] if protocol.starts_with('_') => {
                // `_http._tcp.web` makes `_tcp.web` a name without records.
                let mut ports = service.ports.iter().filter(|p| !p.name.is_empty());
                return match ports.any(|p| p.protocol == protocol[1..]) {
                    true => Found::Empty,
                    false => Found::Nothing,
                };
            }
            [host] => (Some(*host), None),
            [port, protocol] => match (port.strip_prefix('_'), protocol.strip_prefix('_')) {
                (Some(port), Some(protocol)) if !port.is_empty() => (None, Some((port, protocol))),
                _ => return Found::Nothing,
            },
            _ => return Found::Nothing,
        };
        let wanted = |p: &Port| port.is_none_or(|(n, proto)| p.name == n && p.protocol == proto);
        let mut targets = Vec::new();
        match &service.kind {
            Kind::External(name) => {
                return match rest {
                    // An address is not a name another one can stand for.
                    [] if name.parse::<IpAddr>().is_err() => Found::Alias(name.clone()),
                    _ => Found::Nothing,
                };
            }
            Kind::Addresses(ips) if host.is_none() => {
                for port in service.ports.iter().filter(|p| wanted(p)) {
                    targets.extend(ips.iter().map(|ip| Target {
                        ip: *ip,
                        port: Some(port.number),
                        name: format!("{name}.{namespace}.svc"),
                    }));
                }
            }
            _ => {
                for (slice, endpoint) in self.endpoints(&key, service.not_ready_too) {
                    for ip in &endpoint.addresses {
                        let its = endpoint.host(*ip);
                        if host.is_some_and(|host| host != its) {
                            continue;
                        }
                        let target = |port| Target {
                            ip: *ip,
                            port,
                            name: format!("{its}.{name}.{namespace}.svc"),
                        };
                        let ports = slice.ports.iter().filter(|p| wanted(p));
                        targets.extend(ports.map(|p| target(Some(p.number))));
                        if slice.ports.is_empty() && port.is_none() {
                            targets.push(target(None));
                        }
                    }
                }
            }
        }
        if targets.is_empty() {
            return Found::Nothing;
        }
        Found::Targets(targets)
    }

    fn endpoints(
        &self,
        service: &Key,
        not_ready_too: bool,
    ) -> impl Iterator<Item = (&Slice, &Endpoint)> {
        let slices = self.slices_of.get(service).into_iter().flatten();
        slices
            .filter_map(|key| self.slices.get(key))
            .flat_map(|slice| slice.endpoints.iter().map(move |e| (slice, e)))
            .filter(move |(_, endpoint)| endpoint.ready || not_ready_too)
    }

    /// The names of an address, as labels in front of the zone.
    pub(super) fn of_address(&self, ip: IpAddr) -> Vec<String> {
        let services = self.service_ips.get(&ip).and_then(BTreeSet::first);
        if let Some((namespace, name)) = services {
            return vec![format!("{name}.{namespace}.svc")];
        }
        let mut names = BTreeSet::new();
        for key in self.endpoint_ips.get(&ip).into_iter().flatten() {
            let Some(slice) = self.slices.get(key) else {
                continue;
            };
            let (namespace, name) = &slice.service;
            let service = self.services.get(&slice.service);
            let not_ready_too = service.is_some_and(|s| s.not_ready_too);
            for endpoint in &slice.endpoints {
                if endpoint.addresses.contains(&ip) && (endpoint.ready || not_ready_too) {
                    let host = endpoint.host(ip);
                    names.insert(format!("{host}.{name}.{namespace}.svc"));
                }
            }
        }
        names.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn put<T: Tracked + serde::de::DeserializeOwned>(names: &mut Names, object: Value) {
        serde_json::from_value::<T>(object).unwrap().put(names);
    }

    fn slice(name: &str, service: &str, ip: &str) -> Value {
        json!({
            "metadata": {
                "namespace": "shop", "name": name, "labels": { SERVICE_NAME: service },
            },
            "addressType": "IPv4", "endpoints": [{ "addresses": [ip] }],
        })
    }

    #[test]
    fn a_slice_can_move_to_another_service() {
        let mut names = Names::default();
        put::<core::Namespace>(&mut names, json!({ "metadata": { "name": "shop" } }));
        for name in ["a", "b"] {
            let metadata = json!({ "namespace": "shop", "name": name });
            let spec = json!({ "clusterIP": "None" });
            put::<core::Service>(&mut names, json!({ "metadata": metadata, "spec": spec }));
        }
        put::<EndpointSlice>(&mut names, slice("s", "a", "198.51.100.1"));
        assert_ne!(names.find(&["a", "shop", "svc"], false), Found::Nothing);
        put::<EndpointSlice>(&mut names, slice("s", "b", "198.51.100.2"));
        assert_eq!(names.find(&["a", "shop", "svc"], false), Found::Nothing);
        assert_ne!(names.find(&["b", "shop", "svc"], false), Found::Nothing);
        assert!(names.of_address("198.51.100.1".parse().unwrap()).is_empty());
        let of = names.of_address("198.51.100.2".parse().unwrap());
        assert_eq!(of, ["198-51-100-2.b.shop.svc"]);

        names.replace::<EndpointSlice>(Vec::new());
        assert_eq!(names.find(&["b", "shop", "svc"], false), Found::Nothing);
        assert!(names.slices_of.is_empty() && names.endpoint_ips.is_empty());
        assert!(!names.knows_everything());
    }

    #[test]
    fn names_of_addresses_lead_back_to_them() {
        for ip in ["192.0.2.1", "2001:db8::1", "2001:db8::"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!(address_of(&host_of(ip)), Some(ip));
        }
        assert_eq!(address_of("web"), None);
    }
}
