// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The compiled policies against a slow and simple reading of
//! networking.k8s.io/v1.

use super::policy::*;
use super::types::PortProtocol;
use proptest::prelude::*;
use proptest::sample::select;
use serde_json::{json, Value};
use std::net::IpAddr;

/// One end of a connection in the simple model.
#[derive(Clone, Copy)]
struct End<'a> {
    ip: IpAddr,
    pod: Option<&'a PodInfo>,
}

fn selects(selector: &LabelSelector, labels: &std::collections::BTreeMap<String, String>) -> bool {
    selector
        .match_labels
        .iter()
        .all(|(k, v)| labels.get(k) == Some(v))
        && selector.match_expressions.iter().all(|e| {
            let value = labels.get(&e.key);
            match e.operator.as_str() {
                "In" => value.is_some_and(|v| e.values.contains(v)),
                "NotIn" => value.is_none_or(|v| !e.values.contains(v)),
                "Exists" => value.is_some(),
                "DoesNotExist" => value.is_none(),
                other => panic!("{other}"),
            }
        })
}

fn peer_is(
    state: &ClusterState,
    policy: &NetworkPolicy,
    peer: &NetworkPolicyPeer,
    end: End,
) -> bool {
    if let Some(block) = &peer.ip_block {
        let inside = |net: &String| net.parse::<ipnet::IpNet>().unwrap().contains(&end.ip);
        return inside(&block.cidr) && !block.except.iter().any(inside);
    }
    let Some(pod) = end.pod else { return false };
    let namespace = match &peer.namespace_selector {
        None => pod.namespace == policy.metadata.namespace,
        Some(selector) => state
            .namespaces
            .iter()
            .find(|n| n.name == pod.namespace)
            .is_some_and(|n| selects(selector, &n.labels)),
    };
    namespace
        && peer
            .pod_selector
            .as_ref()
            .is_none_or(|s| selects(s, &pod.labels))
}

fn port_is(ports: &[NetworkPolicyPort], to: End, protocol: PortProtocol, port: u16) -> bool {
    ports.is_empty()
        || ports.iter().any(|p| {
            let same = p.protocol.unwrap_or(Protocol::Tcp) == Protocol::from(protocol);
            same && match &p.port {
                None => true,
                Some(PortName::Number(n)) => (*n..=p.end_port.unwrap_or(*n)).contains(&port),
                Some(PortName::Name(name)) => to.pod.is_some_and(|pod| {
                    pod.ports.iter().any(|q| {
                        q.name.as_ref() == Some(name)
                            && q.container_port == port
                            && q.protocol.unwrap_or(Protocol::Tcp) == Protocol::from(protocol)
                    })
                }),
            }
        })
}

fn simple(state: &ClusterState, from: End, to: End, protocol: PortProtocol, port: u16) -> bool {
    let concerned = |pod: Option<&PodInfo>, ingress: bool| -> Vec<&NetworkPolicy> {
        let Some(pod) = pod else { return Vec::new() };
        let policies = state.policies.iter();
        policies
            .filter(|p| {
                p.metadata.namespace == pod.namespace && selects(&p.spec.pod_selector, &pod.labels)
            })
            .filter(|p| match &p.spec.policy_types {
                types if types.is_empty() => ingress || !p.spec.egress.is_empty(),
                types => types
                    .iter()
                    .any(|t| t == if ingress { "Ingress" } else { "Egress" }),
            })
            .collect()
    };
    let egress = concerned(from.pod, false);
    let ingress = concerned(to.pod, true);
    let out = egress.is_empty()
        || egress.iter().any(|p| {
            p.spec.egress.iter().any(|r| {
                (r.to.is_empty() || r.to.iter().any(|peer| peer_is(state, p, peer, to)))
                    && port_is(&r.ports, to, protocol, port)
            })
        });
    let in_ = ingress.is_empty()
        || ingress.iter().any(|p| {
            p.spec.ingress.iter().any(|r| {
                (r.from.is_empty() || r.from.iter().any(|peer| peer_is(state, p, peer, from)))
                    && port_is(&r.ports, to, protocol, port)
            })
        });
    out && in_
}

fn cluster(labels: &[(usize, usize)], policies: Vec<Value>) -> ClusterState {
    let pods: Vec<Value> = labels
        .iter()
        .enumerate()
        .map(|(n, (app, tier))| {
            json!({
                "namespace": format!("n{}", n % 2), "name": format!("p{n}"),
                "ips": [format!("10.0.0.{}", 10 + n), format!("fd00::{}", 10 + n)],
                "labels": if *tier == 0 { json!({"app": format!("a{app}")}) }
                          else { json!({"app": format!("a{app}"), "tier": format!("t{tier}")}) },
                "ports": [{"name": "web", "containerPort": 80 + n % 2, "protocol": "TCP"},
                          {"name": "dns", "containerPort": 80, "protocol": "UDP"}],
            })
        })
        .collect();
    serde_json::from_value(json!({
        "namespaces": [{"name": "n0", "labels": {"team": "red"}}, {"name": "n1", "labels": {"team": "blue"}}],
        "pods": pods, "policies": policies,
    }))
    .unwrap()
}

fn selector() -> impl Strategy<Value = Value> {
    select(vec![
        json!({}),
        json!({"matchLabels": {"app": "a0"}}),
        json!({"matchLabels": {"app": "a1", "tier": "t1"}}),
        json!({"matchExpressions": [{"key": "app", "operator": "In", "values": ["a0", "a2"]}]}),
        json!({"matchExpressions": [{"key": "tier", "operator": "NotIn", "values": ["t1"]}]}),
        json!({"matchExpressions": [{"key": "tier", "operator": "Exists"}]}),
        json!({"matchExpressions": [{"key": "tier", "operator": "DoesNotExist"}]}),
    ])
}

fn peer() -> impl Strategy<Value = Value> {
    let namespaces = select(vec![
        json!({}),
        json!({"matchLabels": {"team": "red"}}),
        json!({"matchExpressions": [{"key": "team", "operator": "NotIn", "values": ["red"]}]}),
    ]);
    prop_oneof![
        selector().prop_map(|s| json!({"podSelector": s})),
        namespaces
            .clone()
            .prop_map(|n| json!({"namespaceSelector": n})),
        (selector(), namespaces)
            .prop_map(|(s, n)| json!({"podSelector": s, "namespaceSelector": n})),
        select(vec![
            json!({"ipBlock": {"cidr": "10.0.0.0/28"}}),
            json!({"ipBlock": {"cidr": "0.0.0.0/0", "except": ["10.0.0.8/30", "10.0.0.13/32"]}}),
            json!({"ipBlock": {"cidr": "fd00::/64", "except": ["fd00::10/127"]}}),
            json!({"ipBlock": {"cidr": "10.0.0.12/32", "except": ["10.0.0.12/32"]}}),
        ]),
    ]
}

fn port() -> impl Strategy<Value = Value> {
    select(vec![
        json!({"port": 80}),
        json!({"port": 81, "protocol": "TCP"}),
        json!({"port": 80, "protocol": "UDP"}),
        json!({"port": 80, "protocol": "SCTP"}),
        json!({"port": 80, "endPort": 81}),
        json!({"port": "web"}),
        json!({"port": "dns", "protocol": "UDP"}),
        json!({"port": "dns"}),
        json!({"port": "nobody-has-it"}),
        json!({"protocol": "UDP"}),
        json!({}),
    ])
}

fn a_policy() -> impl Strategy<Value = Value> {
    let rule = |peers: &'static str| {
        (
            prop::collection::vec(peer(), 0..3),
            prop::collection::vec(port(), 0..3),
        )
            .prop_map(move |(p, ports)| json!({peers: p, "ports": ports}))
    };
    (
        0..2usize,
        selector(),
        prop::collection::vec(rule("from"), 0..3),
        prop::collection::vec(rule("to"), 0..3),
        select(vec![json!([]), json!(["Ingress"]), json!(["Egress"]), json!(["Ingress", "Egress"])]),
    )
        .prop_map(|(ns, pods, ingress, egress, types)| {
            json!({"metadata": {"namespace": format!("n{ns}"), "name": "p"},
                   "spec": {"podSelector": pods, "ingress": ingress, "egress": egress, "policyTypes": types}})
        })
}

/// Every pod of the state as if it were on this node.
fn everywhere(state: &ClusterState) -> Vec<LocalPod> {
    state
        .pods
        .iter()
        .map(|p| LocalPod {
            namespace: p.namespace.clone(),
            name: p.name.clone(),
            ips: p.ips.clone(),
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

    #[test]
    fn the_compiled_policies_say_what_the_simple_reading_says(
        labels in prop::collection::vec((0..3usize, 0..3usize), 6),
        policies in prop::collection::vec(a_policy(), 0..5),
    ) {
        let state = cluster(&labels, policies);
        let compiled = Compiled::new(&state, &everywhere(&state));
        prop_assert_eq!(&compiled.problems, &Vec::<String>::new());
        for family in [0, 1] {
            let mut ends: Vec<End> = state.pods.iter().map(|p| End { ip: p.ips[family], pod: Some(p) }).collect();
            ends.push(End { ip: ["10.0.0.200", "fd00::200"][family].parse().unwrap(), pod: None });
            for from in &ends {
                for to in ends.iter().filter(|to| to.ip != from.ip) {
                    for protocol in [PortProtocol::Tcp, PortProtocol::Udp, PortProtocol::Sctp] {
                        for port in [80, 81, 82] {
                            let packet = Packet { from: from.ip, to: to.ip, protocol, port };
                            prop_assert_eq!(
                                compiled.lets_through(&packet),
                                simple(&state, *from, *to, protocol, port),
                                "{:?}", packet
                            );
                        }
                    }
                }
            }
        }
    }
}

fn one_policy(spec: Value) -> ClusterState {
    cluster(
        &[(0, 0), (1, 0), (2, 0)],
        vec![json!({"metadata": {"namespace": "n0", "name": "p"}, "spec": spec})],
    )
}

fn packet(from: u8, to: u8) -> Packet {
    let ip = |n: u8| IpAddr::from([10, 0, 0, 10 + n]);
    Packet {
        from: ip(from),
        to: ip(to),
        protocol: PortProtocol::Tcp,
        port: 80,
    }
}

#[test]
fn a_part_that_makes_no_sense_opens_nothing_and_is_named() {
    for (peer, words) in [
        (json!({"ipBlock": {"cidr": "10.0.0.0/99"}}), "10.0.0.0/99"),
        (
            json!({"ipBlock": {"cidr": "10.0.0.0/8", "except": ["nonsense"]}}),
            "nonsense",
        ),
        (
            json!({"podSelector": {"matchExpressions": [{"key": "app", "operator": "Like", "values": []}]}}),
            "Like",
        ),
        (json!({}), "peer"),
    ] {
        let state = one_policy(json!({"podSelector": {}, "ingress": [{"from": [peer]}]}));
        let compiled = Compiled::new(&state, &everywhere(&state));
        assert!(!compiled.lets_through(&packet(1, 0)), "{words}");
        assert_eq!(compiled.problems.len(), 1, "{:?}", compiled.problems);
        assert!(
            compiled.problems[0].contains("n0/p") && compiled.problems[0].contains(words),
            "{:?}",
            compiled.problems
        );
    }
    // A policy whose own selector makes no sense is for every pod.
    let state = one_policy(
        json!({"podSelector": {"matchExpressions": [{"key": "a", "operator": "Like"}]}, "ingress": []}),
    );
    assert!(!Compiled::new(&state, &everywhere(&state)).lets_through(&packet(1, 0)));
}

#[test]
fn a_pod_nobody_has_told_of_is_closed_where_there_are_policies() {
    let state =
        one_policy(json!({"podSelector": {"matchLabels": {"app": "other"}}, "ingress": []}));
    let pod = |ns: &str| LocalPod {
        namespace: ns.into(),
        name: "new".into(),
        ips: vec!["10.0.0.10".parse().unwrap()],
    };
    let mut state = state;
    state.pods.remove(0);
    assert!(!Compiled::new(&state, &[pod("n0")]).lets_through(&packet(1, 0)));
    // The policy says nothing about egress, and nothing about n1.
    assert!(Compiled::new(&state, &[pod("n0")]).lets_through(&packet(0, 1)));
    assert!(Compiled::new(&state, &[pod("n1")]).lets_through(&packet(1, 0)));
}

#[test]
fn addresses_that_are_not_those_of_a_pod_match_no_selector() {
    let mut state =
        one_policy(json!({"podSelector": {}, "ingress": [{"from": [{"namespaceSelector": {}}]}]}));
    let local = everywhere(&state);
    assert!(Compiled::new(&state, &local).lets_through(&packet(1, 0)));
    // On the network of its node, or at its end and the address free again.
    state.pods[1].host_network = true;
    assert!(!Compiled::new(&state, &local[..1]).lets_through(&packet(1, 0)));
    state.pods[1].host_network = false;
    state.pods[1].finished = true;
    assert!(!Compiled::new(&state, &local[..1]).lets_through(&packet(1, 0)));
}

#[test]
fn a_pod_reaches_itself() {
    let state = one_policy(json!({"podSelector": {}, "policyTypes": ["Ingress", "Egress"]}));
    let compiled = Compiled::new(&state, &everywhere(&state));
    assert!(compiled.lets_through(&packet(0, 0)));
    assert!(!compiled.lets_through(&packet(1, 0)));
}

/// A block with exceptions is written as the ranges that are left of it.
#[test]
fn what_is_left_of_a_block_is_written_as_ranges() {
    let written = |cidr: &str, except: &[&str], ip: &str| {
        let mut both = String::new();
        for (direction, peers) in [("ingress", "from"), ("egress", "to")] {
            let state = one_policy(
                json!({"podSelector": {}, "policyTypes": ["Ingress", "Egress"], direction: [{peers: [
                {"ipBlock": {"cidr": cidr, "except": except}}]}]}),
            );
            let mut text = String::new();
            let local: Vec<IpAddr> = vec![ip.parse().unwrap()];
            Compiled::new(&state, &everywhere(&state)).write(&mut text, "cave0", &local);
            both.push_str(&text);
        }
        assert!(!both.contains("!= {"), "{both}");
        both
    };
    let twice = |text: &str, ranges: &str| {
        let line = format!("elements = {{ {ranges} }}");
        assert_eq!(text.matches(&line).count(), 2, "{ranges} in {text}");
    };
    let v4 = |except: &[&str]| written("10.0.0.0/8", except, "10.0.0.10");
    twice(
        &v4(&["10.2.0.0/16", "10.0.0.0/16", "10.2.3.0/24", "10.9.9.9/32"]),
        "10.1.0.0-10.1.255.255, 10.3.0.0-10.9.9.8, 10.9.9.10-10.255.255.255",
    );
    twice(&v4(&["10.128.0.0/9"]), "10.0.0.0-10.127.255.255");
    twice(
        &written(
            "0.0.0.0/0",
            &["10.0.0.1/32", "255.255.255.255/32"],
            "10.0.0.10",
        ),
        "0.0.0.0-10.0.0.0, 10.0.0.2-255.255.255.254",
    );
    twice(
        &written("::/0", &["fd00::/8"], "fd77::2"),
        "::-fcff:ffff:ffff:ffff:ffff:ffff:ffff:ffff, fe00::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
    );
    // One address that is left alone, and nothing at all.
    twice(
        &written("10.0.0.0/31", &["10.0.0.0/32"], "10.0.0.10"),
        "10.0.0.1",
    );
    for nothing in [v4(&["10.0.0.0/8"]), v4(&["10.0.0.0/9", "10.128.0.0/9"])] {
        assert!(!nothing.contains("pods_"), "{nothing}");
    }
}

/// Policies of namespaces without a pod on this node are the business of
/// others.
#[test]
fn policies_are_read_where_there_is_a_pod() {
    let state = one_policy(json!({"podSelector": {}, "ingress": [{"from": [
        {"ipBlock": {"cidr": "nonsense"}}]}]}));
    let at = |ns: &str| {
        let pod = LocalPod {
            namespace: ns.into(),
            name: "p".into(),
            ips: vec!["10.0.0.10".parse().unwrap()],
        };
        Compiled::new(&state, &[pod]).problems.len()
    };
    assert_eq!((at("n0"), at("n1")), (1, 0));
}
