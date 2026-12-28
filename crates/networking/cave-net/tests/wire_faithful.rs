// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Wire-faithful parity tests.
//!
//! These tests pin the *exact bytes* (or close-to-exact field shape)
//! cave-net emits on its observable wire surfaces, and verify each
//! against what upstream Cilium v1.20.6 would produce.
//!
//! Three kinds of wire surface are covered:
//!
//!   1. Prometheus text exposition — every metric name, type tag, and
//!      label-format detail is byte-comparable. The names and types are
//!      compared with those that `cilium/record.py` reads out of
//!      `pkg/metrics/metrics.go`.
//!   2. JSON CRD shape — `CiliumEnvoyConfig` resources serialise with
//!      the upstream `@type` field key (not `type_url`) so an existing
//!      Cilium-formatted CRD instance round-trips.
//!   3. Reserved-identity numeric table — the well-known
//!      `reserved:host`/`reserved:world` etc. identities emit the same
//!      numeric ID Cilium does so cross-cluster identity exchange works.

use cave_net::cilium::cec::{CecSpec, EnvoyResource};
use cave_net::cilium::hubble::DropReason;
use cave_net::cilium::metrics::{registry, render_exposition, Kind, MetricDef};
use cave_net::cilium::reserved_ids::{full_table, ReservedIdentity};
use cave_net::cilium::xds::type_url;
use std::collections::{BTreeMap, BTreeSet};

// ── 1. Prometheus exposition ────────────────────────────────────────────────

/// The values in `cilium/values.txt`, which `cilium/record.py` reads out of the
/// source of Cilium: the words after `what` in each of its lines.
fn upstream(what: &str) -> BTreeSet<(String, String)> {
    let lines = include_str!("cilium/values.txt").lines();
    let found: BTreeSet<_> = lines
        .filter_map(|l| l.strip_prefix(what)?.trim().split_once(' '))
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert!(found.len() > 10, "{what}: {found:?}");
    found
}

#[test]
fn metric_full_names_byte_match_upstream() {
    let ours: BTreeSet<_> = registry()
        .iter()
        .map(|m| (m.full_name(), m.kind.as_prom().to_string()))
        .collect();
    let theirs = upstream("metric");
    let only_ours: Vec<_> = ours.difference(&theirs).collect();
    let only_theirs: Vec<_> = theirs.difference(&ours).collect();
    assert!(
        only_ours.is_empty() && only_theirs.is_empty(),
        "only here: {only_ours:#?}, only in Cilium: {only_theirs:#?}"
    );
}

#[test]
fn drop_reasons_have_the_codes_and_names_of_hubble() {
    let theirs = upstream("drop");
    for (code, name) in &theirs {
        let code = code.parse().unwrap();
        let reason = DropReason::from_code(code);
        if code != 0 && !matches!(reason, DropReason::Unknown(_)) {
            assert_eq!(reason.description(), name, "{code}");
        }
    }
    let known = theirs.iter().filter(|(code, _)| {
        let reason = DropReason::from_code(code.parse().unwrap());
        !matches!(reason, DropReason::None | DropReason::Unknown(_))
    });
    assert_eq!(known.count(), 6);
}

#[test]
fn render_exposition_matches_prometheus_text_grammar() {
    // Build a small subset and compare to a hand-written golden block.
    let defs: Vec<MetricDef> = vec![
        MetricDef {
            namespace: "cilium",
            subsystem: "agent",
            name: "policy",
            help: "Number of policies currently loaded.",
            kind: Kind::Gauge,
        },
        MetricDef {
            namespace: "cilium",
            subsystem: "agent",
            name: "policy_change_total",
            help: "Number of policy changes by outcome.",
            kind: Kind::Counter,
        },
    ];
    let mut values: BTreeMap<String, (BTreeMap<String, String>, f64)> = BTreeMap::new();
    let no_labels = BTreeMap::new();
    values.insert("cilium_agent_policy".to_string(), (no_labels, 5.0));
    let mut labels = BTreeMap::new();
    labels.insert("outcome".to_string(), "success".to_string());
    labels.insert("source".to_string(), "k8s".to_string());
    values.insert(
        "cilium_agent_policy_change_total".to_string(),
        (labels, 42.0),
    );

    let out = render_exposition(&defs, &values);
    // Golden expectation — what an upstream Prometheus client produces.
    let expected = "\
# HELP cilium_agent_policy Number of policies currently loaded.
# TYPE cilium_agent_policy gauge
cilium_agent_policy 5
# HELP cilium_agent_policy_change_total Number of policy changes by outcome.
# TYPE cilium_agent_policy_change_total counter
cilium_agent_policy_change_total{outcome=\"success\",source=\"k8s\"} 42
";
    assert_eq!(out, expected, "exposition format drift");
}

// ── 2. CiliumEnvoyConfig JSON shape ─────────────────────────────────────────

#[test]
fn cec_resource_uses_upstream_at_type_field() {
    let er = EnvoyResource {
        type_url: type_url::LISTENER.to_string(),
        body: serde_json::json!({"name": "envoy.l1", "address": {"socket_address": {"port_value": 9080}}}),
    };
    let s = serde_json::to_string(&er).unwrap();
    // Upstream serialises Envoy resources with the `@type` JSON pointer
    // (the gRPC Any-message convention). Anything else and an existing
    // CEC manifest would not round-trip.
    assert!(s.contains("\"@type\""), "missing @type field");
    assert!(
        s.contains("\"type.googleapis.com/envoy.config.listener.v3.Listener\""),
        "type URL not preserved verbatim",
    );
}

#[test]
fn cec_round_trips_real_world_listener_json() {
    // Simplified upstream YAML/JSON the user would author. Round-tripping
    // through serde must produce a structurally equivalent value.
    let raw = serde_json::json!({
        "services": [{"name": "echo", "namespace": "default", "listener": "envoy.echo"}],
        "backendServices": [{"name": "echo-backend", "namespace": "default", "number": ["80"]}],
        "resources": [
            {
                "@type": "type.googleapis.com/envoy.config.listener.v3.Listener",
                "name": "envoy.echo"
            }
        ]
    });
    let spec: CecSpec = serde_json::from_value(raw).unwrap();
    assert_eq!(spec.services[0].name, "echo");
    assert_eq!(spec.resources[0].type_url, type_url::LISTENER);
}

// ── 3. Reserved-identity numeric IDs ─────────────────────────────────────────

#[test]
fn reserved_identity_numeric_ids_byte_match_upstream() {
    // The numeric IDs are the wire format for cluster-mesh identity exchange
    // — they appear inside ipcache map entries and Hubble flow logs. Drift
    // here breaks cross-cluster connectivity.
    let pairs: &[(ReservedIdentity, u32)] = &[
        (ReservedIdentity::Unknown, 0),
        (ReservedIdentity::Host, 1),
        (ReservedIdentity::World, 2),
        (ReservedIdentity::Unmanaged, 3),
        (ReservedIdentity::Health, 4),
        (ReservedIdentity::Init, 5),
        (ReservedIdentity::RemoteNode, 6),
        (ReservedIdentity::KubeApiServer, 7),
        (ReservedIdentity::Ingress, 8),
        (ReservedIdentity::WorldIPv4, 9),
        (ReservedIdentity::WorldIPv6, 10),
        (ReservedIdentity::AggregateCluster, 11),
        (ReservedIdentity::AggregateClusterMesh, 12),
        (ReservedIdentity::AggregateWorld, 13),
        (ReservedIdentity::AggregateRemoteNode, 14),
    ];
    for (r, expected) in pairs {
        assert_eq!(r.numeric(), *expected);
    }
    let ours: BTreeSet<_> = full_table()
        .iter()
        .map(|(n, r)| {
            let name = r.label().strip_prefix("reserved:").unwrap();
            (n.to_string(), name.to_string())
        })
        .collect();
    assert_eq!(ours, upstream("identity"));
}

#[test]
fn reserved_identity_label_strings_byte_match_upstream() {
    // The label strings appear in CRD .spec.endpointSelector["matchLabels"]
    // and need to round-trip through the CRD plane unchanged.
    assert_eq!(ReservedIdentity::Host.label(), "reserved:host");
    assert_eq!(ReservedIdentity::World.label(), "reserved:world");
    assert_eq!(
        ReservedIdentity::KubeApiServer.label(),
        "reserved:kube-apiserver"
    );
    assert_eq!(ReservedIdentity::Ingress.label(), "reserved:ingress");
    assert_eq!(ReservedIdentity::WorldIPv4.label(), "reserved:world-ipv4");
    assert_eq!(ReservedIdentity::WorldIPv6.label(), "reserved:world-ipv6");
}
