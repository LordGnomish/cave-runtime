// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The routes say what is so, and the model of network policies follows
//! networking.k8s.io/v1.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use cave_net::dataplane::NetState;
use cave_net::models::*;
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tower::ServiceExt;

async fn ask(
    state: &Arc<NetState>,
    method: Method,
    path: &str,
    body: &str,
) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = cave_net::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn nobody_gets_an_address_over_http() {
    let state = Arc::new(NetState::new());
    let body = r#"{"pod_name":"a","namespace":"b","node_name":"c","labels":{}}"#;
    let (status, _) = ask(&state, Method::POST, "/api/net/pods", body).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _) = ask(&state, Method::DELETE, "/api/net/pods/b/a", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(state.pods.is_empty());
}

#[tokio::test]
async fn without_a_pod_network_the_list_of_pods_is_not_simply_empty() {
    let state = Arc::new(NetState::new());
    let (status, text) = ask(&state, Method::GET, "/api/net/pods", "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(text.contains("pod network"), "{text}");
}

#[tokio::test]
async fn no_verdict_is_given_on_policies_that_nothing_enforces() {
    let state = Arc::new(NetState::new());
    let body = r#"{"src_pod":"a","src_ns":"b","dst_pod":"c","dst_ns":"d","dst_port":80}"#;
    let (status, text) = ask(&state, Method::POST, "/api/net/check", body).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(text.contains("not enforced"), "{text}");
    assert!(!text.contains("verdict"), "{text}");
}

fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn pods(pairs: &[(&str, &str)]) -> PeerSelector {
    PeerSelector {
        pod_selector: Some(labels(pairs)),
        namespace_selector: None,
        ip_block: None,
    }
}

fn policy(
    name: &str,
    ns: &str,
    ingress: Option<Vec<IngressRule>>,
    egress: Option<Vec<EgressRule>>,
) -> NetworkPolicy {
    let mut policy_types = Vec::new();
    policy_types.extend(ingress.is_some().then_some(PolicyType::Ingress));
    policy_types.extend(egress.is_some().then_some(PolicyType::Egress));
    NetworkPolicy {
        name: name.into(),
        namespace: ns.into(),
        pod_selector: HashMap::new(),
        policy_types,
        ingress_rules: ingress.unwrap_or_default(),
        egress_rules: egress.unwrap_or_default(),
        created_at: Utc::now(),
    }
}

fn from(peers: Vec<PeerSelector>, ports: &[u16]) -> IngressRule {
    let ports = ports.iter();
    IngressRule {
        from: peers,
        ports: ports
            .map(|p| PolicyPort {
                port: *p,
                protocol: Protocol::TCP,
            })
            .collect(),
    }
}

/// `web` in `prod`; a client with a label in `prod`, one without, and one
/// with the label in `test`.
fn cluster() -> NetState {
    let state = NetState::new();
    state.allocate_pod_ip("web", "prod", "n", HashMap::new());
    state.allocate_pod_ip("client", "prod", "n", labels(&[("role", "client")]));
    state.allocate_pod_ip("other", "prod", "n", HashMap::new());
    state.allocate_pod_ip("client", "test", "n", labels(&[("role", "client")]));
    state
}

fn allowed(state: &NetState, from: (&str, &str), port: u16) -> bool {
    state.check_policy(from.0, from.1, "web", "prod", port) == FlowVerdict::Allowed
}

#[test]
fn only_the_peers_of_a_rule_are_let_in() {
    let state = cluster();
    let rule = from(vec![pods(&[("role", "client")])], &[]);
    state.apply_policy(policy("p", "prod", Some(vec![rule]), None));
    assert!(allowed(&state, ("client", "prod"), 80));
    assert!(!allowed(&state, ("other", "prod"), 80));
    // A selector of pods alone is about the namespace of the policy.
    assert!(!allowed(&state, ("client", "test"), 80));
    assert!(!allowed(&state, ("nobody-knows", "prod"), 80));
}

#[test]
fn a_selector_of_namespaces_and_one_of_pods_count_together() {
    let state = cluster();
    let mut peer = pods(&[("role", "client")]);
    peer.namespace_selector = Some(labels(&[("kubernetes.io/metadata.name", "test")]));
    state.apply_policy(policy(
        "p",
        "prod",
        Some(vec![from(vec![peer.clone()], &[])]),
        None,
    ));
    assert!(allowed(&state, ("client", "test"), 80));
    assert!(!allowed(&state, ("client", "prod"), 80));
    // An empty selector stands for every namespace.
    peer.namespace_selector = Some(HashMap::new());
    state.apply_policy(policy("p", "prod", Some(vec![from(vec![peer], &[])]), None));
    assert!(allowed(&state, ("client", "prod"), 80));
    assert!(!allowed(&state, ("other", "prod"), 80));
}

#[test]
fn ports_and_blocks_of_addresses_count() {
    let state = cluster();
    let block = PeerSelector {
        pod_selector: None,
        namespace_selector: None,
        ip_block: Some(IpBlock {
            cidr: "10.0.0.0/24".into(),
            except: vec!["10.0.0.3/32".into()],
        }),
    };
    state.apply_policy(policy(
        "p",
        "prod",
        Some(vec![from(vec![block], &[80])]),
        None,
    ));
    assert!(allowed(&state, ("client", "prod"), 80));
    assert!(!allowed(&state, ("client", "prod"), 443));
    assert!(
        !allowed(&state, ("other", "prod"), 80),
        "10.0.0.3 is the exception"
    );
}

#[test]
fn policies_add_up_whatever_their_order() {
    let state = cluster();
    for n in 0..8 {
        state.apply_policy(policy(&format!("deny-{n}"), "prod", Some(vec![]), None));
    }
    assert!(!allowed(&state, ("client", "prod"), 80));
    state.apply_policy(policy(
        "allow",
        "prod",
        Some(vec![from(vec![], &[80])]),
        None,
    ));
    assert!(allowed(&state, ("client", "prod"), 80));
    assert!(!allowed(&state, ("client", "prod"), 81));
}

#[test]
fn the_policies_of_the_sender_count_as_well() {
    let state = cluster();
    state.apply_policy(policy("p", "test", None, Some(vec![])));
    assert!(!allowed(&state, ("client", "test"), 80));
    assert!(allowed(&state, ("client", "prod"), 80));
    let everywhere = EgressRule {
        to: vec![],
        ports: vec![],
    };
    state.apply_policy(policy("q", "test", None, Some(vec![everywhere])));
    assert!(allowed(&state, ("client", "test"), 80));
}

#[test]
fn an_address_of_the_model_belongs_to_one_pod() {
    let state = NetState::new();
    let first = state.allocate_pod_ip("keeps", "ns", "n", HashMap::new());
    assert_eq!(
        state
            .allocate_pod_ip("keeps", "ns", "n", HashMap::new())
            .pod_ip,
        first.pod_ip
    );
    let mut seen = HashSet::from([first.pod_ip]);
    // More than the range has, one at a time.
    for n in 0..70_000 {
        let pod = state.allocate_pod_ip("comes-and-goes", "ns", "n", HashMap::new());
        assert_ne!(pod.pod_ip, first.pod_ip, "round {n}");
        assert!(!pod.pod_ip.to_string().ends_with("10.0.0.0"));
        seen.insert(pod.pod_ip);
        state.release_pod_ip("comes-and-goes", "ns");
    }
    assert_eq!(seen.len(), 65_534);
}
