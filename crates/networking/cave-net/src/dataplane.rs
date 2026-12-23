// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A model in memory of pods, services, policies and flows. It reaches no
//! kernel: an address from here is on no interface, and a policy filters
//! nothing. The network of real pods is in [`crate::pod_network`].

use crate::models::*;
use chrono::Utc;
use dashmap::DashMap;
use ipnet::IpNet;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Mutex, PoisonError};
use uuid::Uuid;

/// Network data plane state.
pub struct NetState {
    /// Pod IP allocations.
    pub pods: DashMap<String, PodNetwork>,
    /// Service registry (ClusterIP routing).
    pub services: DashMap<String, ServiceEntry>,
    /// Network policies.
    pub policies: DashMap<String, NetworkPolicy>,
    /// Flow records (recent, ring buffer style).
    pub flows: DashMap<Uuid, FlowRecord>,
    /// The place in 10.0.0.0/16 of the address that was given out last.
    last_place: Mutex<u16>,
    /// The network of the real pods of this node, once somebody has opened it.
    #[cfg(target_os = "linux")]
    network: std::sync::OnceLock<crate::pod_network::NodeNetwork>,
    /// Pod CIDR.
    pub pod_cidr: String,
    /// Service CIDR.
    pub service_cidr: String,
}

impl NetState {
    pub fn new() -> Self {
        Self {
            pods: DashMap::new(),
            services: DashMap::new(),
            policies: DashMap::new(),
            flows: DashMap::new(),
            last_place: Mutex::new(0),
            #[cfg(target_os = "linux")]
            network: std::sync::OnceLock::new(),
            pod_cidr: "10.0.0.0/16".into(),
            service_cidr: "10.96.0.0/12".into(),
        }
    }

    /// Makes the pods of the real network visible to the routes. The first
    /// network counts; `false` when there was one already.
    #[cfg(target_os = "linux")]
    pub fn connect(&self, network: crate::pod_network::NodeNetwork) -> bool {
        self.network.set(network).is_ok()
    }

    #[cfg(target_os = "linux")]
    pub fn network(&self) -> Option<&crate::pod_network::NodeNetwork> {
        self.network.get()
    }

    /// Gives a pod of the model an address of 10.0.0.0/16. A pod that has one
    /// keeps it; an address that was released is used again when the others
    /// have had their turn.
    ///
    /// # Panics
    ///
    /// When all 65534 addresses are in use.
    pub fn allocate_pod_ip(
        &self,
        pod_name: &str,
        namespace: &str,
        node_name: &str,
        labels: HashMap<String, String>,
    ) -> PodNetwork {
        const LAST: u16 = u16::MAX - 1;
        let key = format!("{}/{}", namespace, pod_name);
        let mut last = self
            .last_place
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let had = self.pods.get(&key).map(|p| p.pod_ip);
        let ip = had.unwrap_or_else(|| {
            let used: HashSet<IpAddr> = self.pods.iter().map(|p| p.pod_ip).collect();
            let place = (*last + 1..=LAST)
                .chain(1..=*last)
                .find(|place| !used.contains(&address_at(*place)))
                .expect("a free address in the pod range of the model");
            *last = place;
            address_at(place)
        });

        let pn = PodNetwork {
            pod_name: pod_name.to_string(),
            namespace: namespace.to_string(),
            pod_ip: ip,
            node_name: node_name.to_string(),
            labels,
            created_at: Utc::now(),
        };

        self.pods.insert(key, pn.clone());
        tracing::info!(pod = %pod_name, ip = %ip, "pod IP allocated");
        pn
    }

    /// Release a pod IP.
    pub fn release_pod_ip(&self, pod_name: &str, namespace: &str) {
        let key = format!("{}/{}", namespace, pod_name);
        self.pods.remove(&key);
    }

    /// Register a service with ClusterIP.
    pub fn register_service(&self, svc: ServiceEntry) {
        let key = format!("{}/{}", svc.namespace, svc.name);
        self.services.insert(key, svc);
    }

    /// Remove a service.
    pub fn remove_service(&self, name: &str, namespace: &str) {
        let key = format!("{}/{}", namespace, name);
        self.services.remove(&key);
    }

    /// Update service endpoints (when pods change).
    pub fn update_endpoints(&self, svc_name: &str, namespace: &str, endpoints: Vec<Endpoint>) {
        let key = format!("{}/{}", namespace, svc_name);
        if let Some(mut svc) = self.services.get_mut(&key) {
            svc.endpoints = endpoints;
        }
    }

    /// Apply a network policy.
    pub fn apply_policy(&self, policy: NetworkPolicy) {
        let key = format!("{}/{}", policy.namespace, policy.name);
        self.policies.insert(key, policy);
    }

    /// Remove a network policy.
    pub fn remove_policy(&self, name: &str, namespace: &str) {
        let key = format!("{}/{}", namespace, name);
        self.policies.remove(&key);
    }

    /// What the policies of the model say about a TCP connection, as
    /// networking.k8s.io/v1 defines it: the policies for ingress of the
    /// receiver and those for egress of the sender both have to let it
    /// through, and the policies for one pod add up.
    ///
    /// Of a namespace the model knows only its name, which is its label
    /// `kubernetes.io/metadata.name`; a selector of other labels matches none.
    pub fn check_policy(
        &self,
        src_pod: &str,
        src_ns: &str,
        dst_pod: &str,
        dst_ns: &str,
        dst_port: u16,
    ) -> FlowVerdict {
        let source = self.end(src_pod, src_ns);
        let destination = self.end(dst_pod, dst_ns);
        let ingress = self.lets_through(&destination, &PolicyType::Ingress, |p| {
            p.ingress_rules.iter().any(|r| {
                peers_match(&r.from, &source, &p.namespace) && ports_match(&r.ports, dst_port)
            })
        });
        let egress = self.lets_through(&source, &PolicyType::Egress, |p| {
            p.egress_rules.iter().any(|r| {
                peers_match(&r.to, &destination, &p.namespace) && ports_match(&r.ports, dst_port)
            })
        });
        if ingress && egress {
            FlowVerdict::Allowed
        } else {
            FlowVerdict::Denied
        }
    }

    fn end(&self, pod: &str, namespace: &str) -> End {
        let known = self.pods.get(&format!("{namespace}/{pod}"));
        End {
            namespace: namespace.to_string(),
            labels: known.as_ref().map(|p| p.labels.clone()),
            ip: known.as_ref().map(|p| p.pod_ip),
        }
    }

    /// Without a policy for the pod everything passes; with some, one of them
    /// has to have a rule for it.
    fn lets_through(
        &self,
        pod: &End,
        direction: &PolicyType,
        has_rule: impl Fn(&NetworkPolicy) -> bool,
    ) -> bool {
        let mut concerned = false;
        for policy in self.policies.iter() {
            let applies = policy.namespace == pod.namespace
                && policy.policy_types.contains(direction)
                && pod.has_labels(&policy.pod_selector);
            if applies {
                if has_rule(&policy) {
                    return true;
                }
                concerned = true;
            }
        }
        !concerned
    }

    /// Record a flow.
    pub fn record_flow(&self, flow: FlowRecord) {
        // Keep last 10000 flows
        if self.flows.len() > 10000 {
            if let Some(oldest) = self.flows.iter().next().map(|r| *r.key()) {
                self.flows.remove(&oldest);
            }
        }
        self.flows.insert(flow.id, flow);
    }
}

/// One end of a connection. A pod the model does not know has no labels and
/// no address.
struct End {
    namespace: String,
    labels: Option<HashMap<String, String>>,
    ip: Option<IpAddr>,
}

impl End {
    fn has_labels(&self, selector: &HashMap<String, String>) -> bool {
        let label = |key: &String| self.labels.as_ref().and_then(|l| l.get(key));
        selector.iter().all(|(k, v)| label(k) == Some(v))
    }

    fn namespace_has_labels(&self, selector: &HashMap<String, String>) -> bool {
        selector
            .iter()
            .all(|(k, v)| k == "kubernetes.io/metadata.name" && *v == self.namespace)
    }
}

/// No peers at all stand for everybody.
fn peers_match(peers: &[PeerSelector], end: &End, policy_namespace: &str) -> bool {
    peers.is_empty() || peers.iter().any(|p| peer_matches(p, end, policy_namespace))
}

fn peer_matches(peer: &PeerSelector, end: &End, policy_namespace: &str) -> bool {
    if let Some(block) = &peer.ip_block {
        let inside = |net: &str| {
            let net = net.parse::<IpNet>().ok();
            net.zip(end.ip).is_some_and(|(net, ip)| net.contains(&ip))
        };
        return inside(&block.cidr) && !block.except.iter().any(|e| inside(e));
    }
    let in_namespace = match &peer.namespace_selector {
        Some(selector) => end.namespace_has_labels(selector),
        None => peer.pod_selector.is_some() && end.namespace == policy_namespace,
    };
    let pods = peer.pod_selector.as_ref();
    in_namespace && pods.is_none_or(|selector| end.has_labels(selector))
}

/// No ports at all stand for every port.
fn ports_match(ports: &[PolicyPort], port: u16) -> bool {
    ports.is_empty()
        || ports
            .iter()
            .any(|p| p.port == port && p.protocol == Protocol::TCP)
}

fn address_at(place: u16) -> IpAddr {
    let [third, fourth] = place.to_be_bytes();
    Ipv4Addr::new(10, 0, third, fourth).into()
}

impl Default for NetState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_allocate_pod_ip() {
        let state = NetState::new();
        let pn = state.allocate_pod_ip("nginx", "default", "node1", HashMap::new());
        assert_eq!(pn.pod_ip.to_string(), "10.0.0.1");

        let pn2 = state.allocate_pod_ip("api", "default", "node1", HashMap::new());
        assert_eq!(pn2.pod_ip.to_string(), "10.0.0.2");
    }

    #[test]
    fn test_release_pod_ip() {
        let state = NetState::new();
        state.allocate_pod_ip("temp", "ns", "node1", HashMap::new());
        assert_eq!(state.pods.len(), 1);
        state.release_pod_ip("temp", "ns");
        assert_eq!(state.pods.len(), 0);
    }

    #[test]
    fn test_service_registration() {
        let state = NetState::new();
        state.register_service(ServiceEntry {
            name: "api".into(),
            namespace: "default".into(),
            cluster_ip: IpAddr::V4(Ipv4Addr::new(10, 96, 0, 1)),
            service_type: ServiceType::ClusterIP,
            ports: vec![],
            selector: HashMap::new(),
            endpoints: vec![],
            created_at: Utc::now(),
        });
        assert_eq!(state.services.len(), 1);
    }

    #[test]
    fn test_default_allow_no_policies() {
        let state = NetState::new();
        let verdict = state.check_policy("src", "ns1", "dst", "ns2", 80);
        assert_eq!(verdict, FlowVerdict::Allowed);
    }

    #[test]
    fn test_default_deny_with_empty_ingress() {
        let state = NetState::new();
        state.allocate_pod_ip("dst", "prod", "node1", HashMap::new());
        state.apply_policy(NetworkPolicy {
            name: "deny-all".into(),
            namespace: "prod".into(),
            pod_selector: HashMap::new(),
            policy_types: vec![PolicyType::Ingress],
            ingress_rules: vec![],
            egress_rules: vec![],
            created_at: Utc::now(),
        });
        let verdict = state.check_policy("src", "other", "dst", "prod", 80);
        assert_eq!(verdict, FlowVerdict::Denied);
    }

    #[test]
    fn test_flow_recording() {
        let state = NetState::new();
        state.record_flow(FlowRecord {
            id: Uuid::new_v4(),
            timestamp: Utc::now(),
            source_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            source_pod: Some("src".into()),
            destination_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
            destination_pod: Some("dst".into()),
            destination_port: 80,
            protocol: Protocol::TCP,
            verdict: FlowVerdict::Allowed,
            bytes: 1500,
            direction: FlowDirection::Forward,
        });
        assert_eq!(state.flows.len(), 1);
    }

    #[test]
    fn test_pod_ip_allocation_crosses_third_octet() {
        // The IPAM splits the 16-bit counter into the third+fourth octets
        // (10.0.<third>.<fourth>); the 257th allocation must roll into 10.0.1.x.
        let state = NetState::new();
        for i in 0..257 {
            let _ = state.allocate_pod_ip(&format!("p{i}"), "ns", "n", HashMap::new());
        }
        // Counter started at 1, so 257th call had counter value 257 -> 10.0.1.1.
        let last = state.pods.get("ns/p256").unwrap();
        assert_eq!(last.pod_ip.to_string(), "10.0.1.1");
        // First two allocations remain at 10.0.0.1 / 10.0.0.2.
        let first = state.pods.get("ns/p0").unwrap();
        assert_eq!(first.pod_ip.to_string(), "10.0.0.1");
    }

    #[test]
    fn test_remove_service_drops_entry() {
        let state = NetState::new();
        state.register_service(ServiceEntry {
            name: "api".into(),
            namespace: "default".into(),
            cluster_ip: IpAddr::V4(Ipv4Addr::new(10, 96, 0, 1)),
            service_type: ServiceType::ClusterIP,
            ports: vec![],
            selector: HashMap::new(),
            endpoints: vec![],
            created_at: Utc::now(),
        });
        assert_eq!(state.services.len(), 1);
        state.remove_service("api", "default");
        assert_eq!(state.services.len(), 0);
    }

    #[test]
    fn test_update_endpoints_replaces_set() {
        // update_endpoints must replace the service's endpoint list in place,
        // not append to it (so endpoint slices stay consistent on pod churn).
        let state = NetState::new();
        let key = "default/web";
        state.register_service(ServiceEntry {
            name: "web".into(),
            namespace: "default".into(),
            cluster_ip: IpAddr::V4(Ipv4Addr::new(10, 96, 0, 2)),
            service_type: ServiceType::ClusterIP,
            ports: vec![],
            selector: HashMap::new(),
            endpoints: vec![Endpoint {
                ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
                port: 80,
                pod_name: "web-0".into(),
                ready: true,
            }],
            created_at: Utc::now(),
        });
        state.update_endpoints(
            "web",
            "default",
            vec![
                Endpoint {
                    ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
                    port: 80,
                    pod_name: "web-1".into(),
                    ready: true,
                },
                Endpoint {
                    ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 6)),
                    port: 80,
                    pod_name: "web-2".into(),
                    ready: false,
                },
            ],
        );
        let svc = state.services.get(key).unwrap();
        assert_eq!(svc.endpoints.len(), 2);
        assert_eq!(svc.endpoints[0].ip.to_string(), "10.0.0.5");
        assert!(svc.endpoints[0].ready);
        assert!(!svc.endpoints[1].ready);
    }

    #[test]
    fn test_apply_then_remove_policy_round_trip() {
        let state = NetState::new();
        state.apply_policy(NetworkPolicy {
            name: "deny-all".into(),
            namespace: "ns1".into(),
            pod_selector: HashMap::new(),
            policy_types: vec![PolicyType::Ingress],
            ingress_rules: vec![],
            egress_rules: vec![],
            created_at: Utc::now(),
        });
        assert_eq!(state.policies.len(), 1);
        state.remove_policy("deny-all", "ns1");
        assert_eq!(state.policies.len(), 0);
    }

    #[test]
    fn test_check_policy_pod_selector_scopes_match() {
        // A policy with pod_selector={app:web} must NOT apply to a pod that
        // lacks that label; check_policy then falls through to "Allowed".
        let state = NetState::new();
        // dst pod has no matching labels.
        state.allocate_pod_ip("api", "prod", "n1", HashMap::new());
        // policy targets only pods labelled app=web.
        let mut sel = HashMap::new();
        sel.insert("app".into(), "web".into());
        state.apply_policy(NetworkPolicy {
            name: "web-only".into(),
            namespace: "prod".into(),
            pod_selector: sel,
            policy_types: vec![PolicyType::Ingress],
            ingress_rules: vec![],
            egress_rules: vec![],
            created_at: Utc::now(),
        });

        let v = state.check_policy("client", "other", "api", "prod", 80);
        assert_eq!(
            v,
            FlowVerdict::Allowed,
            "policy with non-matching selector must not apply"
        );
    }

    #[test]
    fn test_check_policy_pod_selector_match_denies() {
        // Same setup, but this time the dst pod DOES have app=web; the empty
        // ingress rule list then denies traffic.
        let state = NetState::new();
        let mut labels = HashMap::new();
        labels.insert("app".into(), "web".into());
        state.allocate_pod_ip("frontend", "prod", "n1", labels);
        let mut sel = HashMap::new();
        sel.insert("app".into(), "web".into());
        state.apply_policy(NetworkPolicy {
            name: "web-only".into(),
            namespace: "prod".into(),
            pod_selector: sel,
            policy_types: vec![PolicyType::Ingress],
            ingress_rules: vec![],
            egress_rules: vec![],
            created_at: Utc::now(),
        });

        let v = state.check_policy("client", "other", "frontend", "prod", 80);
        assert_eq!(
            v,
            FlowVerdict::Denied,
            "matching selector + empty ingress = deny"
        );
    }

    #[test]
    fn test_check_policy_isolated_per_namespace() {
        // A policy in ns A must not affect traffic destined to ns B.
        let state = NetState::new();
        state.allocate_pod_ip("svc", "B", "n1", HashMap::new());
        state.apply_policy(NetworkPolicy {
            name: "deny".into(),
            namespace: "A".into(),
            pod_selector: HashMap::new(),
            policy_types: vec![PolicyType::Ingress],
            ingress_rules: vec![],
            egress_rules: vec![],
            created_at: Utc::now(),
        });
        let v = state.check_policy("c", "X", "svc", "B", 80);
        assert_eq!(v, FlowVerdict::Allowed);
    }

    #[test]
    fn test_release_pod_ip_is_namespace_scoped() {
        // Releasing pod foo in ns A must not remove pod foo in ns B.
        let state = NetState::new();
        state.allocate_pod_ip("foo", "A", "n1", HashMap::new());
        state.allocate_pod_ip("foo", "B", "n1", HashMap::new());
        assert_eq!(state.pods.len(), 2);
        state.release_pod_ip("foo", "A");
        assert_eq!(state.pods.len(), 1);
        assert!(state.pods.get("B/foo").is_some());
        assert!(state.pods.get("A/foo").is_none());
    }
}
