// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Network policies on real connections.
//!
//! The cases of `upstream_cases` are ports of those with the same names in
//! kubernetes/kubernetes v1.38.0 test/e2e/network/netpol/network_policy.go
//! (Apache-2.0): three namespaces x, y, z with the pods a, b, c each, and a
//! table of who reaches whom. As there, a pod that calls itself is not looked
//! at. Upstream each case makes the pods it needs; here all nine are there.

use crate::node::{
    self, ask, ask_udp, in_ns, node_tests, try_ask, try_ask_sctp, Family, Node, Server,
};
use crate::{of, pod_with_port};
use cave_net::pod_network::{
    ClusterState, Connection, NodeNetwork, Pod, PodRef, PolicySource, PortProtocol,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const PORTS: [u16; 2] = [80, 81];

struct Cluster {
    net: NodeNetwork,
    family: Family,
    pods: Vec<(String, PathBuf, IpAddr)>,
    state: ClusterState,
    _servers: Vec<Server>,
}

fn state(value: Value) -> ClusterState {
    serde_json::from_value(value).unwrap()
}

impl Cluster {
    async fn new(node: &Node, family: Family) -> Self {
        let net = node.open(&[]).await;
        let mut pods = Vec::new();
        let mut servers = Vec::new();
        let mut described = Vec::new();
        for ns in ["x", "y", "z"] {
            for name in ["a", "b", "c"] {
                let id = format!("{ns}{name}");
                let path = node.namespace(&id);
                let pod = Pod::new(&id, ns, name, &format!("uid-{id}"));
                let ips = net.attach(&pod, &path).await.unwrap().pod_ips();
                for port in PORTS {
                    servers.push(node::serve(&path, family, port));
                }
                described.push(json!({
                    "namespace": ns, "name": name, "labels": {"pod": name}, "ips": ips,
                    "ports": PORTS.iter().flat_map(|p| ["TCP", "UDP", "SCTP"].map(|protocol| json!({
                        "name": format!("serve-{p}-{}", protocol.to_lowercase()),
                        "containerPort": p, "protocol": protocol,
                    }))).collect::<Vec<_>>(),
                }));
                pods.push((format!("{ns}/{name}"), path, of(family, &ips)));
            }
        }
        let namespaces = ["x", "y", "z"]
            .map(|n| json!({"name": n, "labels": {"kubernetes.io/metadata.name": n}}));
        let state = state(json!({"namespaces": namespaces, "pods": described, "policies": []}));
        Self {
            net,
            family,
            pods,
            state,
            _servers: servers,
        }
    }

    fn ip(&self, pod: &str) -> IpAddr {
        self.pods.iter().find(|p| p.0 == pod).unwrap().2
    }

    fn ns(&self, pod: &str) -> &PathBuf {
        &self.pods.iter().find(|p| p.0 == pod).unwrap().1
    }

    /// Puts these policies, all of namespace x, in the place of those before.
    async fn apply(&mut self, policies: Vec<(&str, Value)>) {
        self.state.policies = policies
            .into_iter()
            .map(|(name, spec)| policy("x", name, spec))
            .collect();
        self.apply_state().await;
    }

    async fn apply_state(&self) {
        let problems = self.net.apply_policies(self.state.clone()).await.unwrap();
        assert_eq!(problems, Vec::<String>::new());
    }

    /// Tries every pair of pods and compares with what `expected` says; then
    /// compares with what `check` says without sending anything.
    async fn expect(&self, case: &str, port: u16, expected: impl Fn(&str, &str) -> bool) {
        self.expect_over(PortProtocol::Tcp, case, port, expected)
            .await;
    }

    /// The pods listen on both ports with this protocol, too.
    fn serve(&mut self, protocol: PortProtocol) {
        for (_, ns, _) in &self.pods {
            for port in PORTS {
                self._servers.push(match protocol {
                    PortProtocol::Tcp => node::serve(ns, self.family, port),
                    PortProtocol::Udp => node::serve_udp(ns, self.family, port, "yes"),
                    PortProtocol::Sctp => node::serve_sctp(ns, self.family, port),
                });
            }
        }
    }

    async fn expect_over(
        &self,
        protocol: PortProtocol,
        case: &str,
        port: u16,
        expected: impl Fn(&str, &str) -> bool,
    ) {
        let reaches = |ns: &PathBuf, to: IpAddr| match protocol {
            PortProtocol::Tcp => try_ask(ns, to, port, patience()).is_ok(),
            PortProtocol::Sctp => try_ask_sctp(ns, to, port, patience()).is_ok(),
            PortProtocol::Udp => {
                let client = in_ns(ns, || node::udp_client(self.family));
                ask_udp(&client, to, port).is_ok()
            }
        };
        let reaches = &reaches;
        let mut pairs = Vec::new();
        for from in &self.pods {
            pairs.extend(
                self.pods
                    .iter()
                    .filter(|to| to.0 != from.0)
                    .map(|to| (from, to)),
            );
        }
        let wrong: Vec<String> = std::thread::scope(|scope| {
            let tries: Vec<_> = pairs
                .iter()
                .map(|(from, to)| scope.spawn(move || reaches(&from.1, to.2)))
                .collect();
            pairs
                .iter()
                .zip(tries)
                .filter_map(|((from, to), t)| {
                    let reached = t.join().unwrap();
                    (reached != expected(&from.0, &to.0))
                        .then(|| format!("{} -> {}: {reached}", from.0, to.0))
                })
                .collect()
        });
        assert_eq!(
            wrong,
            Vec::<String>::new(),
            "{case}, {protocol} port {port}, {:?}",
            self.family
        );
        for (from, to) in pairs {
            let connection = Connection {
                from: pod_ref(&from.0),
                to: pod_ref(&to.0),
                protocol,
                port,
            };
            let verdict = self.net.check(connection).await.unwrap();
            let of_family = match self.family {
                Family::V4 => verdict.ipv4,
                Family::V6 => verdict.ipv6,
            };
            assert_eq!(
                of_family,
                Some(expected(&from.0, &to.0)),
                "{case}: {} -> {}",
                from.0,
                to.0
            );
        }
    }
}

fn pod_ref(text: &str) -> PodRef {
    let (namespace, name) = text.split_once('/').unwrap();
    PodRef {
        namespace: namespace.into(),
        name: name.into(),
    }
}

fn policy(ns: &str, name: &str, spec: Value) -> cave_net::pod_network::NetworkPolicy {
    serde_json::from_value(json!({"metadata": {"namespace": ns, "name": name}, "spec": spec}))
        .unwrap()
}

fn in_x(pod: &str) -> bool {
    pod.starts_with("x/")
}

/// A slow machine can be given more time.
fn patience() -> Duration {
    let given = std::env::var("CAVE_NET_TEST_PATIENCE_MS").ok();
    Duration::from_millis(given.and_then(|t| t.parse().ok()).unwrap_or(700))
}

const NS: &str = "kubernetes.io/metadata.name";

async fn upstream_cases_of_ingress(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    c.expect("no policy", 80, |_, _| true).await;

    c.apply(vec![(
        "deny-ingress",
        json!({"podSelector": {}, "policyTypes": ["Ingress"], "ingress": []}),
    )])
    .await;
    c.expect("default-deny-ingress", 80, |_, to| !in_x(to))
        .await;

    let to_a = |from: Value| json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"from": from}]});
    let only = |allowed: &'static [&'static str]| {
        move |from: &str, to: &str| {
            to != "x/a"
                || allowed
                    .iter()
                    .any(|a| from.ends_with(a) || (a.ends_with('/') && from.starts_with(a)))
        }
    };
    c.apply(vec![(
        "x-a-allows-x-b",
        to_a(json!([{"podSelector": {"matchLabels": {"pod": "b"}}}])),
    )])
    .await;
    c.expect(
        "pods within the namespace by PodSelector",
        80,
        only(&["x/b"]),
    )
    .await;

    c.apply(vec![
        ("deny-all", json!({"podSelector": {}, "ingress": []})),
        (
            "allow-all-to-a",
            to_a(json!([{"podSelector": {}, "namespaceSelector": {}}])),
        ),
    ])
    .await;
    c.expect("ingress traffic for a target", 80, |_, to| {
        to == "x/a" || !in_x(to)
    })
    .await;

    c.apply(vec![(
        "ns-y",
        to_a(json!([{"namespaceSelector": {"matchLabels": {NS: "y"}}}])),
    )])
    .await;
    c.expect("only from a different namespace", 80, only(&["y/"]))
        .await;

    c.apply(vec![("expr", to_a(json!([{"podSelector": {"matchExpressions": [{"key": "pod", "operator": "In", "values": ["b"]}]}}])))]).await;
    c.expect("PodSelector with MatchExpressions", 80, only(&["x/b"]))
        .await;

    let not_x = json!({"matchExpressions": [{"key": NS, "operator": "NotIn", "values": ["x"]}]});
    c.apply(vec![(
        "or",
        to_a(json!([{"namespaceSelector": not_x}, {"podSelector": {"matchLabels": {"pod": "b"}}}])),
    )])
    .await;
    c.expect(
        "PodSelector or NamespaceSelector",
        80,
        only(&["x/b", "y/", "z/"]),
    )
    .await;

    c.apply(vec![(
        "and",
        to_a(json!([{"namespaceSelector": not_x, "podSelector": {"matchLabels": {"pod": "b"}}}])),
    )])
    .await;
    c.expect(
        "PodSelector and NamespaceSelector",
        80,
        only(&["y/b", "z/b"]),
    )
    .await;

    let port = |port: Value| {
        json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{
        "from": [{"namespaceSelector": {"matchLabels": {NS: "y"}}}],
        "ports": [{"port": port, "protocol": "TCP"}]}]})
    };
    c.apply(vec![("81", port(json!(81)))]).await;
    c.expect("Ports", 81, only(&["y/"])).await;
    c.expect("Ports", 80, only(&[])).await;
    c.apply(vec![("81", port(json!(81))), ("80", port(json!(80)))])
        .await;
    c.expect("stacked policies", 80, only(&["y/"])).await;
    c.expect("stacked policies", 81, only(&["y/"])).await;

    c.apply(vec![(
        "allow-all",
        json!({"podSelector": {}, "ingress": [{}]}),
    )])
    .await;
    c.expect("allow-all", 80, |_, _| true).await;

    c.apply(vec![(
        "named",
        json!({"podSelector": {}, "ingress": [{"ports": [{"port": "serve-81-tcp"}]}]}),
    )])
    .await;
    c.expect("one named port", 81, |_, _| true).await;
    c.expect("one named port", 80, |_, to| !in_x(to)).await;

    // A policy that is changed, and one that is taken away.
    c.apply(vec![(
        "allow-all",
        json!({"podSelector": {}, "policyTypes": ["Ingress"], "ingress": []}),
    )])
    .await;
    c.expect("updated policy", 81, |_, to| !in_x(to)).await;
    c.apply(vec![]).await;
    c.expect("deleted policies", 81, |_, _| true).await;
}

async fn upstream_cases_of_labels_that_change(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    let to_a = |from: Value| json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"from": from}]});
    c.apply(vec![(
        "ns2",
        to_a(json!([{"namespaceSelector": {"matchLabels": {"ns2": "updated"}}}])),
    )])
    .await;
    c.expect("before the namespace is updated", 80, |_, to| to != "x/a")
        .await;
    c.state.namespaces[1]
        .labels
        .insert("ns2".into(), "updated".into());
    c.apply_state().await;
    c.expect("updated namespace", 80, |from, to| {
        to != "x/a" || from.starts_with("y/")
    })
    .await;

    c.apply(vec![(
        "pod2",
        to_a(json!([{"podSelector": {"matchLabels": {"pod": "b", "pod2": "updated"}}}])),
    )])
    .await;
    c.expect("before the pod is updated", 80, |_, to| to != "x/a")
        .await;
    c.state.pods[1]
        .labels
        .insert("pod2".into(), "updated".into());
    c.apply_state().await;
    c.expect("updated pod", 80, |from, to| to != "x/a" || from == "x/b")
        .await;

    // The pod that is protected changes.
    c.apply(vec![(
        "target",
        json!({"podSelector": {"matchLabels": {"target": "isolated"}}, "ingress": []}),
    )])
    .await;
    c.expect("before the target is updated", 80, |_, _| true)
        .await;
    c.state.pods[0]
        .labels
        .insert("target".into(), "isolated".into());
    c.apply_state().await;
    c.expect("deny ingress access to updated pod", 80, |_, to| {
        to != "x/a"
    })
    .await;
}

async fn upstream_cases_of_egress(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    c.apply(vec![(
        "deny-all",
        json!({"podSelector": {}, "policyTypes": ["Ingress", "Egress"]}),
    )])
    .await;
    c.expect("default-deny-all", 80, |from, to| !in_x(from) && !in_x(to))
        .await;

    let from_a = |rule: Value| json!({"podSelector": {"matchLabels": {"pod": "a"}}, "policyTypes": ["Egress"], "egress": [rule]});
    c.apply(vec![("deny-a", json!({"podSelector": {"matchLabels": {"pod": "a"}}, "policyTypes": ["Egress"], "egress": []}))]).await;
    c.expect("deny egress by PodSelector", 80, |from, _| from != "x/a")
        .await;

    // The server lets everybody in; the client still may not go there.
    c.apply(vec![
        ("server", json!({"podSelector": {"matchLabels": {"pod": "b"}}, "ingress": [{}]})),
        ("client", json!({"podSelector": {"matchLabels": {"pod": "a"}}, "policyTypes": ["Egress"], "egress": []})),
    ]).await;
    c.expect("denied on the client side", 80, |from, _| from != "x/a")
        .await;

    c.apply(vec![("y-a", from_a(json!({"to": [{
        "namespaceSelector": {"matchLabels": {NS: "y"}}, "podSelector": {"matchLabels": {"pod": "a"}}}]})))]).await;
    c.expect("a server in another namespace", 80, |from, to| {
        from != "x/a" || to == "y/a"
    })
    .await;

    c.apply(vec![(
        "both",
        json!({"podSelector": {"matchLabels": {"pod": "a"}},
        "policyTypes": ["Ingress", "Egress"],
        "ingress": [{"from": [{"podSelector": {"matchLabels": {"pod": "b"}}}]}],
        "egress": [{"ports": [{"port": 80, "protocol": "TCP"}]}]}),
    )])
    .await;
    c.expect("Ingress and Egress together", 80, |from, to| {
        to != "x/a" || from == "x/b"
    })
    .await;
    c.expect("Ingress and Egress together", 81, |from, to| {
        from != "x/a" && (to != "x/a" || from == "x/b")
    })
    .await;

    c.apply(vec![("named", json!({"podSelector": {}, "policyTypes": ["Egress"], "egress": [{"ports": [{"port": "serve-80-tcp"}]}]}))]).await;
    c.expect("egress on one named port", 80, |_, _| true).await;
    c.expect("egress on one named port", 81, |from, _| !in_x(from))
        .await;

    let b = IpAddr::to_string(&c.ip("x/b"));
    let (range, one) = match family {
        Family::V4 => ("10.77.0.0/24", 32),
        Family::V6 => ("fd77::/64", 128),
    };
    let b = format!("{b}/{one}");
    c.apply(vec![(
        "block",
        from_a(json!({"to": [{"ipBlock": {"cidr": b}}]})),
    )])
    .await;
    c.expect("a server in a CIDR block", 80, |from, to| {
        from != "x/a" || to == "x/b"
    })
    .await;
    let except = json!({"to": [{"ipBlock": {"cidr": range, "except": [b]}}]});
    c.apply(vec![("except", from_a(except.clone()))]).await;
    c.expect("the except clause", 80, |from, to| {
        from != "x/a" || to != "x/b"
    })
    .await;
    c.apply(vec![
        ("except", from_a(except)),
        ("block", from_a(json!({"to": [{"ipBlock": {"cidr": b}}]}))),
    ])
    .await;
    c.expect(
        "an IP in both CIDR and Except of two policies",
        80,
        |_, _| true,
    )
    .await;

    for other in ["SCTP", "UDP"] {
        c.apply(vec![("other", json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"ports": [{"port": 80, "protocol": other}]}]}))]).await;
        c.expect("another protocol is not TCP", 80, |_, to| to != "x/a")
            .await;
    }
    c.apply(vec![("range", json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"ports": [{"port": 81, "endPort": 90}]}]}))]).await;
    c.expect("endPort", 81, |_, _| true).await;
    c.expect("endPort", 80, |_, to| to != "x/a").await;
}

/// The rest of them, each with its name.
async fn upstream_cases_of_ingress_by_name(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    let to_a =
        |rule: Value| json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [rule]});
    let from = |peers: Value| to_a(json!({"from": peers}));
    let not_x = json!({"matchExpressions": [{"key": NS, "operator": "NotIn", "values": ["x"]}]});

    c.apply(vec![("all", from(json!([{"namespaceSelector": {}}])))])
        .await;
    c.expect("ingress traffic from pods in all namespaces", 80, |_, _| {
        true
    })
    .await;

    let in_y = json!({"matchExpressions": [{"key": NS, "operator": "In", "values": ["y"]}]});
    c.apply(vec![("in-y", from(json!([{"namespaceSelector": in_y}])))])
        .await;
    c.expect("NamespaceSelector with MatchExpressions", 80, |from, to| {
        to != "x/a" || from.starts_with("y/")
    })
    .await;

    let b_or_c =
        json!({"matchExpressions": [{"key": "pod", "operator": "In", "values": ["b", "c"]}]});
    c.apply(vec![(
        "multiple",
        from(json!([{"namespaceSelector": not_x, "podSelector": b_or_c}])),
    )])
    .await;
    c.expect(
        "Multiple PodSelectors and NamespaceSelectors",
        80,
        |from, to| to != "x/a" || (!in_x(from) && !from.ends_with("/a")),
    )
    .await;

    let labelled = |pod: &str| json!({"podSelector": {"matchLabels": {"pod": pod}}});
    c.apply(vec![("any", from(json!([labelled("b"), labelled("c")])))])
        .await;
    c.expect("any PodSelectors", 80, |from, to| {
        to != "x/a" || ["x/b", "x/c"].contains(&from)
    })
    .await;

    let y = json!({"matchLabels": {NS: "y"}});
    c.apply(vec![(
        "y-a",
        from(json!([{"namespaceSelector": y, "podSelector": {"matchLabels": {"pod": "a"}}}])),
    )])
    .await;
    c.expect(
        "only from a pod in a different namespace",
        80,
        |from, to| to != "x/a" || from == "y/a",
    )
    .await;

    c.apply(vec![(
        "named-y",
        to_a(json!({"from": [{"namespaceSelector": y}],
            "ports": [{"port": "serve-80-tcp", "protocol": "TCP"}]})),
    )])
    .await;
    c.expect("from namespace on one named port", 80, |from, to| {
        to != "x/a" || from.starts_with("y/")
    })
    .await;
    c.expect("from namespace on one named port", 81, |_, to| to != "x/a")
        .await;

    let no_such = json!({"ports": [{"port": "no-such-port", "protocol": "TCP"}]});
    c.apply(vec![("no-such", to_a(no_such))]).await;
    c.expect(
        "not all ports if it cannot limit to the requested port",
        80,
        |_, to| to != "x/a",
    )
    .await;

    c.apply(vec![(
        "own",
        json!({"podSelector": {}, "ingress": [{"from": [{"podSelector": {}}]}]}),
    )])
    .await;
    c.expect(
        "deny ingress from pods on other namespaces",
        80,
        |from, to| !in_x(to) || in_x(from),
    )
    .await;

    let only_80 = json!({"podSelector": {}, "ingress": [{"ports": [{"port": 80}]}]});
    c.apply(vec![("80", only_80.clone())]).await;
    c.expect("before the allow-all policy, ingress", 81, |_, to| {
        !in_x(to)
    })
    .await;
    let all = json!({"podSelector": {}, "ingress": [{}]});
    c.apply(vec![("80", only_80), ("all", all)]).await;
    c.expect("ingress allow-all policy taking precedence", 81, |_, _| {
        true
    })
    .await;

    let over =
        |protocol: &str, port: u16| to_a(json!({"ports": [{"port": port, "protocol": protocol}]}));
    c.apply(vec![
        ("deny", json!({"podSelector": {}, "ingress": []})),
        ("sctp", over("SCTP", 81)),
    ])
    .await;
    c.expect("SCTP is not mistaken for TCP", 81, |_, to| !in_x(to))
        .await;
    c.apply(vec![("sctp", over("SCTP", 80))]).await;
    c.expect("isolated by a policy allowing SCTP", 81, |_, to| {
        to != "x/a"
    })
    .await;
    c.apply(vec![("udp", over("UDP", 81))]).await;
    c.expect("no TCP when only UDP is specified", 81, |_, to| to != "x/a")
        .await;
}

async fn upstream_cases_of_egress_by_name(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    let egress = |who: Value, rules: Value| json!({"podSelector": who, "policyTypes": ["Egress"], "egress": rules});
    let a = json!({"matchLabels": {"pod": "a"}});

    c.apply(vec![("none", egress(json!({}), json!([])))]).await;
    c.expect("deny egress from all pods in a namespace", 80, |from, _| {
        !in_x(from)
    })
    .await;

    let only_80 = egress(json!({}), json!([{"ports": [{"port": 80}]}]));
    c.apply(vec![("80", only_80.clone())]).await;
    c.expect("before the allow-all policy, egress", 81, |from, _| {
        !in_x(from)
    })
    .await;
    c.apply(vec![
        ("80", only_80),
        ("all", egress(json!({}), json!([{}]))),
    ])
    .await;
    c.expect("egress allow-all policy taking precedence", 81, |_, _| true)
        .await;

    let allow = egress(a.clone(), json!([{}]));
    c.apply(vec![("allow", allow.clone())]).await;
    c.expect("egress allowed for the target", 80, |_, _| true)
        .await;
    let deny = json!({"podSelector": a, "ingress": []});
    c.apply(vec![("allow", allow), ("deny", deny)]).await;
    c.expect(
        "ingress and egress controlled independently",
        80,
        |_, to| to != "x/a",
    )
    .await;

    let not_y = json!({"matchExpressions": [{"key": NS, "operator": "NotIn", "values": ["y"]}]});
    c.apply(vec![(
        "not-y",
        egress(a.clone(), json!([{"to": [{"namespaceSelector": not_y}]}])),
    )])
    .await;
    c.expect(
        "NamespaceSelector with MatchExpressions using default ns label",
        80,
        |from, to| from != "x/a" || !to.starts_with("y/"),
    )
    .await;

    // The same policy, first with the address among the exceptions and then
    // with nothing else.
    let (wide, one) = match family {
        Family::V4 => ("10.77.0.0/24", 32),
        Family::V6 => ("fd77::/64", 128),
    };
    let b = format!("{}/{one}", c.ip("x/b"));
    let to = |block: Value| egress(a.clone(), json!([{"to": [{"ipBlock": block}]}]));
    c.apply(vec![("cidr", to(json!({"cidr": wide, "except": [b]})))])
        .await;
    c.expect("an IP in IPBlock.Except", 80, |from, to| {
        from != "x/a" || to != "x/b"
    })
    .await;
    c.apply(vec![("cidr", to(json!({"cidr": b})))]).await;
    c.expect("the same IP in IPBlock.CIDR", 80, |from, to| {
        from != "x/a" || to == "x/b"
    })
    .await;
}

/// `udp-network-policy` and `sctp-network-policy` upstream, and the case with
/// any port of one protocol.
async fn upstream_cases_of_other_protocols(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    for (protocol, other) in [
        (PortProtocol::Udp, PortProtocol::Tcp),
        (PortProtocol::Sctp, PortProtocol::Udp),
    ] {
        if protocol == PortProtocol::Sctp && !node::has_sctp() {
            node::leave_out("policies::upstream_cases_of_other_protocols: SCTP was left out: this kernel does not have it");
            continue;
        }
        c.serve(protocol);
        let name = protocol.to_string().to_uppercase();
        c.apply(vec![]).await;
        c.expect_over(protocol, "no policy", 80, |_, _| true).await;

        c.apply(vec![("deny", json!({"podSelector": {}, "ingress": []}))])
            .await;
        c.expect_over(protocol, "default-deny-ingress", 80, |_, to| !in_x(to))
            .await;

        let to_a =
            |rule: Value| json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [rule]});
        let y = json!({"matchLabels": {NS: "y"}});
        c.apply(vec![(
            "81",
            to_a(json!({"from": [{"namespaceSelector": y}],
                "ports": [{"port": 81, "protocol": name}]})),
        )])
        .await;
        c.expect_over(protocol, "Ports", 81, |from, to| {
            to != "x/a" || from.starts_with("y/")
        })
        .await;
        c.expect_over(protocol, "another port", 80, |_, to| to != "x/a")
            .await;

        c.apply(vec![(
            "y-a",
            to_a(json!({"from": [{"namespaceSelector": y, "podSelector": {"matchLabels": {"pod": "a"}}}]})),
        )])
        .await;
        c.expect_over(
            protocol,
            "only from a pod in a different namespace",
            80,
            |from, to| to != "x/a" || from == "y/a",
        )
        .await;

        c.apply(vec![("any", to_a(json!({"ports": [{"protocol": name}]})))])
            .await;
        c.expect_over(protocol, "any port on a specific protocol", 81, |_, _| true)
            .await;
        c.expect_over(other, "any port on another protocol", 80, |_, to| {
            to != "x/a"
        })
        .await;
    }
}

fn deny(ns: &str, name: &str) -> cave_net::pod_network::NetworkPolicy {
    policy(
        ns,
        name,
        json!({"podSelector": {}, "policyTypes": ["Ingress", "Egress"]}),
    )
}

async fn the_node_always_reaches_its_pods(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    let _on_node = node::serve(node.own_ns(), family, 9000);
    ask(c.ns("x/a"), node.gateway(family), 9000).unwrap();
    c.state.policies = vec![deny("x", "all")];
    c.apply_state().await;
    ask(node.own_ns(), c.ip("x/a"), 80).unwrap();
    // The other way round it is egress like any other.
    assert!(ask(c.ns("x/a"), node.gateway(family), 9000).is_err());
    assert!(ask(c.ns("x/a"), node.address(family), 9000).is_err());
    ask(c.ns("y/a"), node.gateway(family), 9000).unwrap();
}

async fn a_mapped_port_and_the_outside_obey_policies(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let ns = node.namespace("web");
    let web = pod_with_port("web", 8080, 80, PortProtocol::Tcp);
    let ips = net.attach(&web, &ns).await.unwrap().pod_ips();
    let _server = node::serve(&ns, family, 80);
    let _outside = node::serve(node.outside(), family, 81);
    let client = node.outside_address(family);
    let one = if family == Family::V4 { 32 } else { 128 };
    let mut s = state(json!({
        "namespaces": [{"name": "default", "labels": {}}],
        "pods": [{"namespace": "default", "name": "web", "labels": {}, "ips": ips}],
    }));
    let mut apply = async |block: Value| {
        s.policies = vec![policy(
            "default",
            "p",
            json!({"podSelector": {}, "policyTypes": ["Ingress", "Egress"],
            "ingress": [{"from": [{"ipBlock": block}], "ports": [{"port": 80}]}],
            "egress": [{"to": [{"ipBlock": block}]}]}),
        )];
        net.apply_policies(s.clone()).await.unwrap();
    };
    // The policy sees the client itself, and the port of the pod.
    apply(json!({"cidr": format!("{client}/{one}")})).await;
    ask(node.outside(), node.address(family), 8080).unwrap();
    ask(&ns, client, 81).unwrap();
    let everything = if family == Family::V4 {
        "0.0.0.0/0"
    } else {
        "::/0"
    };
    apply(json!({"cidr": everything, "except": [format!("{client}/{one}")]})).await;
    assert!(ask(node.outside(), node.address(family), 8080).is_err());
    assert!(ask(&ns, client, 81).is_err());
}

async fn datagrams_obey_policies(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    let _server = node::serve_udp(c.ns("x/a"), family, 53, "yes");
    let client = in_ns(c.ns("x/b"), || node::udp_client(family));
    let address = c.ip("x/a");
    assert_eq!(ask_udp(&client, address, 53).unwrap(), "yes");
    let only = |protocol: &str| json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"ports": [{"port": 53, "protocol": protocol}]}]});
    c.apply(vec![("dns", only("UDP"))]).await;
    let client = in_ns(c.ns("x/b"), || node::udp_client(family));
    assert_eq!(ask_udp(&client, address, 53).unwrap(), "yes");
    c.apply(vec![("dns", only("TCP"))]).await;
    let client = in_ns(c.ns("x/b"), || node::udp_client(family));
    assert!(ask_udp(&client, address, 53).is_err());
}

/// More exceptions than one rule of nftables has room for.
async fn a_block_with_many_exceptions(node: &Node, family: Family) {
    let mut c = Cluster::new(node, family).await;
    let (all, one, others) = match family {
        Family::V4 => ("0.0.0.0/0", 32, "198.51.100."),
        Family::V6 => ("::/0", 128, "2001:db8::"),
    };
    let mut except: Vec<String> = (1..=200).map(|n| format!("{others}{n}/{one}")).collect();
    except.push(format!("{}/{one}", c.ip("x/b")));
    let block = json!([{"ipBlock": {"cidr": all, "except": except}}]);
    let spec = |rules: &str, peers: &str| {
        json!({"podSelector": {"matchLabels": {"pod": "a"}}, "policyTypes": [rules],
               rules.to_lowercase(): [{peers: block, "ports": [{"port": 80}]}]})
    };
    c.apply(vec![("in", spec("Ingress", "from"))]).await;
    c.expect("many exceptions, ingress", 80, |from, to| {
        to != "x/a" || from != "x/b"
    })
    .await;
    c.expect("the port with them", 81, |_, to| to != "x/a")
        .await;
    c.apply(vec![("out", spec("Egress", "to"))]).await;
    c.expect("many exceptions, egress", 80, |from, to| {
        from != "x/a" || to != "x/b"
    })
    .await;
}

node_tests! { both families:
    a_block_with_many_exceptions,
    upstream_cases_of_ingress,
    upstream_cases_of_ingress_by_name,
    upstream_cases_of_labels_that_change,
    upstream_cases_of_egress,
    upstream_cases_of_egress_by_name,
    upstream_cases_of_other_protocols,
    the_node_always_reaches_its_pods,
    a_mapped_port_and_the_outside_obey_policies,
    datagrams_obey_policies,
}

/// While policies change all the time, what is allowed all along stays
/// allowed and what is denied all along stays denied, at every moment.
async fn there_is_no_gap_while_policies_change(node: &Node) {
    let mut c = Cluster::new(node, Family::V4).await;
    let but_c = format!("{}/32", c.ip("x/c"));
    let policies = |n: usize| {
        vec![
            policy(
                "z",
                "a",
                json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"from": [{"ipBlock": {"cidr": "0.0.0.0/0", "except": [but_c, "198.51.100.0/24"]}}]}]}),
            ),
            policy(
                "x",
                "a",
                json!({"podSelector": {"matchLabels": {"pod": "a"}}, "ingress": [{"from": [{"podSelector": {"matchLabels": {"pod": "b"}}}]}]}),
            ),
            policy(
                "y",
                &format!("moving-{}", n % 3),
                json!({"podSelector": {}, "ingress": [{"ports": [{"port": 1000 + n % 7}]}]}),
            ),
        ]
    };
    c.state.policies = policies(0);
    c.apply_state().await;
    // The tables and the chains that packets enter by are the same ones all the
    // time: new ones would stand in front of the old ones, with a moment
    // between them.
    let before = crate::trouble::entries();
    assert!(before.len() >= 10, "{before:?}");
    let stop = AtomicBool::new(false);
    let (good, bad) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (stop, good, bad, cluster) = (&stop, &good, &bad, &c);
    std::thread::scope(|scope| {
        for to in ["x/a", "z/a"] {
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    ask(cluster.ns("x/b"), cluster.ip(to), 80).expect("allowed all along");
                    good.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        for n in 0..16 {
            let to = ["x/a", "z/a"][n % 2];
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let short = Duration::from_millis(3);
                    if try_ask(cluster.ns("x/c"), cluster.ip(to), 80, short).is_ok() {
                        bad.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
        // Each datagram that is denied is looked at anew, so these are many
        // more tries than there can be connections.
        for to in ["x/a", "z/a"] {
            let there = in_ns(cluster.ns(to), || {
                std::net::UdpSocket::bind(("0.0.0.0", 53)).unwrap()
            });
            there.set_nonblocking(true).unwrap();
            scope.spawn(move || {
                let client = in_ns(cluster.ns("x/c"), || node::udp_client(Family::V4));
                while !stop.load(Ordering::Relaxed) {
                    let _ = client.send_to(b"?", (cluster.ip(to), 53));
                    if there.recv_from(&mut [0; 10]).is_ok() {
                        bad.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
        let runtime = tokio::runtime::Handle::current();
        tokio::task::block_in_place(|| {
            runtime.block_on(async {
                let start = Instant::now();
                let mut state = cluster.state.clone();
                for n in 1.. {
                    if start.elapsed() > Duration::from_secs(3) {
                        break;
                    }
                    state.policies = policies(n);
                    cluster.net.apply_policies(state.clone()).await.unwrap();
                }
            })
        });
        stop.store(true, Ordering::Relaxed);
    });
    assert!(good.load(Ordering::Relaxed) > 50);
    assert_eq!(crate::trouble::entries(), before);
    assert_eq!(bad.load(Ordering::Relaxed), 0);
}

/// An open connection that a policy allowed goes on; so does one from before
/// the policy. The answer to an allowed connection needs no rule of its own.
async fn answers_and_open_connections_pass(node: &Node) {
    let mut c = Cluster::new(node, Family::V4).await;
    let open = node::keep_open(c.ns("x/b"), c.ip("x/a"), 80);
    c.apply(vec![(
        "a",
        json!({"podSelector": {"matchLabels": {"pod": "a"}}, "policyTypes": ["Ingress", "Egress"],
               "ingress": [{"from": [{"podSelector": {"matchLabels": {"pod": "b"}}}]}]}),
    )])
    .await;
    ask(c.ns("x/b"), c.ip("x/a"), 80).unwrap();
    open.still_works();
    assert!(ask(c.ns("x/a"), c.ip("x/b"), 80).is_err());
}

/// The policies are kept over a restart, and a pod that is attached before
/// anybody has told its labels is closed where its namespace has policies.
async fn a_restart_and_a_new_pod_leave_nothing_open(node: &Node) {
    let mut c = Cluster::new(node, Family::V4).await;
    c.state.policies = vec![policy(
        "x",
        "none",
        json!({"podSelector": {}, "ingress": []}),
    )];
    c.apply_state().await;
    let running: Vec<String> = c
        .net
        .list()
        .await
        .iter()
        .map(|a| a.pod.container_id.clone())
        .collect();
    let running: Vec<&str> = running.iter().map(|s| s.as_str()).collect();
    let Cluster {
        net,
        pods,
        mut state,
        _servers,
        ..
    } = c;
    drop(net);
    let ask_a = |from: &str| {
        let ns = &pods.iter().find(|p| p.0 == from).unwrap().1;
        ask(ns, pods[0].2, 80)
    };
    assert!(ask_a("y/a").is_err());
    let net = node.open(&running).await;
    assert!(ask_a("y/a").is_err());

    for (id, namespace, closed) in [("new", "x", true), ("free", "y", false)] {
        let ns = node.namespace(id);
        let ip = net
            .attach(&Pod::new(id, namespace, id, id), &ns)
            .await
            .unwrap()
            .pod_ips()[0];
        let _server = node::serve(&ns, Family::V4, 80);
        assert_eq!(ask(&pods[8].1, ip, 80).is_err(), closed, "{id}");
        ask(node.own_ns(), ip, 80).unwrap();
        state.pods.push(
            serde_json::from_value(json!({"namespace": namespace, "name": id, "ips": [ip]}))
                .unwrap(),
        );
    }
    state.policies.clear();
    net.apply_policies(state).await.unwrap();
    ask_a("y/a").unwrap();
}

struct Three(std::collections::VecDeque<ClusterState>);

impl PolicySource for Three {
    async fn next(&mut self) -> Option<ClusterState> {
        self.0.pop_front()
    }
}

async fn a_source_is_followed_to_its_end(node: &Node) {
    let c = Cluster::new(node, Family::V4).await;
    let mut closed = c.state.clone();
    closed.policies = vec![deny("x", "all")];
    c.net
        .follow_policies(Three([c.state.clone(), closed].into()))
        .await
        .unwrap();
    assert!(ask(c.ns("y/a"), c.ip("x/a"), 80).is_err());
}

async fn the_route_answers_from_the_rules(node: &Node) {
    use tower::ServiceExt;
    let c = Cluster::new(node, Family::V4).await;
    let mut closed = c.state.clone();
    closed.policies = vec![deny("x", "all")];
    c.net.apply_policies(closed).await.unwrap();
    let state = cave_net::new_state();
    state.connect(c.net.clone());
    for (dst_ns, dst_pod, status, words) in [
        ("x", "a", 200, r#""verdict":"Denied""#),
        ("z", "a", 200, r#""verdict":"Allowed""#),
        ("z", "nobody", 404, "z/nobody"),
    ] {
        let body = json!({"src_pod": "a", "src_ns": "y", "dst_pod": dst_pod, "dst_ns": dst_ns, "dst_port": 80});
        let request = axum::http::Request::post("/api/net/check")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let response = cave_net::router(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains(words), "{text}");
    }
}

/// What a node with a hundred pods and fifty policies costs.
async fn a_hundred_pods_and_fifty_policies(node: &Node) {
    let net = node.open(&[]).await;
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..100 {
        let id = format!("p{n}");
        let ns = node.namespace(&id);
        let net = net.clone();
        tasks.spawn(async move {
            net.attach(&Pod::new(&id, &format!("n{}", n % 5), &id, &id), &ns)
                .await
                .unwrap()
        });
    }
    let pods = tasks.join_all().await;
    let find = |id: &str| pods.iter().find(|p| p.pod.name == id).unwrap();
    let (from, to) = (find("p0"), find("p5"));
    let _server = node::serve(&to.netns, Family::V4, 80);
    let _sink = node::sink(&to.netns, Family::V4, 82);
    let before = node::throughput(&from.netns, to.pod_ips()[0], 82);

    let described: Vec<Value> = pods
        .iter()
        .enumerate()
        .map(|(n, p)| {
            json!({
                "namespace": p.pod.namespace, "name": p.pod.name, "ips": p.pod_ips(),
                "labels": {"app": format!("app-{}", n % 10), "tier": format!("tier-{}", n % 3)},
            })
        })
        .collect();
    let mut s = state(json!({
        "namespaces": (0..5).map(|n| json!({"name": format!("n{n}"), "labels": {"team": format!("t{}", n % 2)}})).collect::<Vec<_>>(),
        "pods": described,
    }));
    s.policies = (0..50).map(|n| policy(&format!("n{}", n % 5), &format!("policy-{n}"), json!({
        "podSelector": if n % 2 == 0 { json!({}) } else { json!({"matchLabels": {"app": format!("app-{}", n % 10)}}) },
        "policyTypes": ["Ingress", "Egress"],
        "ingress": [{"from": [{"namespaceSelector": {"matchLabels": {"team": format!("t{}", n % 2)}}}, {"podSelector": {}}],
                     "ports": [{"port": 80}, {"port": 82}, {"port": 1000 + n, "endPort": 1100 + n}]}],
        "egress": [{"to": [{"podSelector": {"matchLabels": {"tier": format!("tier-{}", n % 3)}}}, {"ipBlock": {"cidr": "10.77.0.0/16", "except": ["10.77.200.0/24"]}}]}],
    }))).collect();
    let mut times = Vec::new();
    for n in 0..10 {
        s.pods[1].labels.insert("round".into(), n.to_string());
        s.policies[0] = policy(
            "n0",
            "policy-0",
            json!({"podSelector": {}, "ingress": [{"ports": [{"port": 80}, {"port": 82}, {"port": 2000 + n}]}]}),
        );
        let start = Instant::now();
        net.apply_policies(s.clone()).await.unwrap();
        times.push(start.elapsed());
    }
    times.sort();
    let after = node::throughput(&from.netns, to.pod_ips()[0], 82);
    ask(&from.netns, to.pod_ips()[0], 80).unwrap();
    node::say(&format!(
        "100 pods, 50 policies: applied in {:?} (median of 10, at most {:?}); one connection {before:.1} Gbit/s without and {after:.1} Gbit/s with them",
        times[5], times[9]
    ));
    let mut counted = BTreeMap::new();
    for line in run_nft_list().lines() {
        *counted.entry(line.contains("dport")).or_insert(0) += 1;
    }
    node::say(&format!(
        "the rules are {} lines",
        counted.values().sum::<i32>()
    ));
}

fn run_nft_list() -> String {
    node::run("nft", &["list", "table", "inet", "cave0_pods"])
}

node_tests! { once:
    there_is_no_gap_while_policies_change,
    answers_and_open_connections_pass,
    a_restart_and_a_new_pod_leave_nothing_open,
    a_source_is_followed_to_its_end,
    the_route_answers_from_the_rules,
    a_hundred_pods_and_fifty_policies,
}
