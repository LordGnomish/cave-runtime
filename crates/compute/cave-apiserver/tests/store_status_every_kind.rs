// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `update` and `update_status` on every kind the store knows.
//!
//! `store_status_writes.rs` does the same through the status route.

use cave_apiserver::error::ApiError;
use cave_apiserver::resources::*;
use cave_apiserver::store::ResourceStore;
use serde_json::{json, Value};
use std::collections::HashMap;

/// For each kind that has a status, a field of it and a value that a new
/// object does not have there.
fn changed_statuses() -> HashMap<&'static str, (&'static str, Value)> {
    HashMap::from([
        ("Pod", ("phase", json!("Running"))),
        ("PersistentVolumeClaim", ("phase", json!("Bound"))),
        ("PersistentVolume", ("phase", json!("Bound"))),
        ("Namespace", ("phase", json!("Terminating"))),
        ("Node", ("allocatable", json!({ "cpu": "4" }))),
        ("ResourceQuota", ("used", json!({ "pods": "2" }))),
        ("Deployment", ("readyReplicas", json!(3))),
        ("StatefulSet", ("readyReplicas", json!(3))),
        ("DaemonSet", ("numberReady", json!(3))),
        ("ReplicaSet", ("readyReplicas", json!(3))),
        ("Job", ("succeeded", json!(1))),
        ("PodDisruptionBudget", ("disruptionsAllowed", json!(1))),
        ("ReplicationController", ("readyReplicas", json!(3))),
        (
            "CronJob",
            ("lastScheduleTime", json!("2026-01-01T00:00:00Z")),
        ),
        (
            "Ingress",
            (
                "loadBalancer",
                json!({ "ingress": [{ "ip": "192.0.2.1" }] }),
            ),
        ),
        // `ServiceStatus` in upstream `pkg/apis/core/types.go`.
        (
            "Service",
            (
                "loadBalancer",
                json!({ "ingress": [{ "ip": "192.0.2.1" }] }),
            ),
        ),
    ])
}

macro_rules! object {
    ($kind:ident { $($field:ident: $value:expr),* $(,)? }) => {{
        let mut metadata = ObjectMeta::new("one", "default");
        metadata.resource_version = 0;
        Resource::$kind($kind {
            api_version: "v1".into(),
            kind: stringify!($kind).into(),
            metadata,
            $($field: $value,)*
        })
    }};
}

fn one_of_each_kind() -> Vec<Resource> {
    let role_ref = || RoleRef {
        api_group: "rbac.authorization.k8s.io".into(),
        kind: "Role".into(),
        name: "reader".into(),
    };
    vec![
        object!(Pod {
            spec: PodSpec::default(),
            status: PodStatus::default()
        }),
        object!(Service {
            spec: ServiceSpec {
                service_type: "ClusterIP".into(),
                selector: HashMap::new(),
                ports: vec![],
                cluster_ip: None,
            }
        }),
        object!(ConfigMap {
            data: HashMap::new()
        }),
        object!(Secret {
            data: HashMap::new(),
            secret_type: "Opaque".into()
        }),
        object!(ServiceAccount {
            secrets: vec![],
            image_pull_secrets: vec![],
            automount_service_account_token: None,
        }),
        object!(KubeEvent {
            involved_object: ObjectReference::default(),
            reason: "Started".into(),
            message: String::new(),
            event_type: "Normal".into(),
            count: 1,
            first_timestamp: None,
            last_timestamp: None,
            source: EventSource::default(),
        }),
        object!(Endpoints { subsets: vec![] }),
        object!(ResourceQuota {
            spec: ResourceQuotaSpec::default(),
            status: ResourceQuotaStatus::default(),
        }),
        object!(LimitRange {
            spec: LimitRangeSpec::default()
        }),
        object!(PersistentVolumeClaim {
            spec: PersistentVolumeClaimSpec::default(),
            status: PersistentVolumeClaimStatus::default(),
        }),
        object!(Namespace {
            status: NamespaceStatus::default()
        }),
        object!(Node {
            spec: NodeSpec::default(),
            status: NodeStatus::default()
        }),
        object!(PersistentVolume {
            spec: PersistentVolumeSpec::default(),
            status: PersistentVolumeStatus::default(),
        }),
        object!(Deployment {
            spec: DeploymentSpec::default(),
            status: DeploymentStatus::default(),
        }),
        object!(StatefulSet {
            spec: StatefulSetSpec::default(),
            status: StatefulSetStatus::default(),
        }),
        object!(DaemonSet {
            spec: DaemonSetSpec::default(),
            status: DaemonSetStatus::default(),
        }),
        object!(ReplicaSet {
            spec: ReplicaSetSpec::default(),
            status: ReplicaSetStatus::default(),
        }),
        object!(Job {
            spec: JobSpec::default(),
            status: JobStatus::default()
        }),
        object!(CronJob {
            spec: CronJobSpec::default(),
            status: CronJobStatus::default()
        }),
        object!(Ingress {
            spec: IngressSpec::default(),
            status: IngressStatus::default()
        }),
        object!(NetworkPolicy {
            spec: NetworkPolicySpec::default()
        }),
        object!(StorageClass {
            provisioner: "example.com/disk".into(),
            parameters: HashMap::new(),
            reclaim_policy: None,
            volume_binding_mode: None,
            allow_volume_expansion: false,
        }),
        object!(Role { rules: vec![] }),
        object!(ClusterRole {
            rules: vec![],
            aggregation_rule: None
        }),
        object!(RoleBinding {
            subjects: vec![],
            role_ref: role_ref()
        }),
        object!(ClusterRoleBinding {
            subjects: vec![],
            role_ref: role_ref()
        }),
        object!(Lease {
            spec: LeaseSpec::default()
        }),
        object!(EndpointSlice {
            address_type: "IPv4".into()
        }),
        object!(PodDisruptionBudget {
            status: PodDisruptionBudgetStatus::default()
        }),
        object!(ControllerRevision { revision: 1 }),
        object!(ReplicationController {
            spec: ReplicationControllerSpec::default(),
            status: ReplicationControllerStatus::default()
        }),
        object!(CSINode {}),
    ]
}

/// How many kinds there are. The match has no arm for "all the others", so a
/// new kind does not compile here until it is counted, and listed above.
fn number_of_kinds(any: &Resource) -> usize {
    match any {
        Resource::Pod(_)
        | Resource::Service(_)
        | Resource::ConfigMap(_)
        | Resource::Secret(_)
        | Resource::ServiceAccount(_)
        | Resource::KubeEvent(_)
        | Resource::Endpoints(_)
        | Resource::ResourceQuota(_)
        | Resource::LimitRange(_)
        | Resource::PersistentVolumeClaim(_)
        | Resource::Namespace(_)
        | Resource::Node(_)
        | Resource::PersistentVolume(_)
        | Resource::Deployment(_)
        | Resource::StatefulSet(_)
        | Resource::DaemonSet(_)
        | Resource::ReplicaSet(_)
        | Resource::Job(_)
        | Resource::CronJob(_)
        | Resource::Ingress(_)
        | Resource::NetworkPolicy(_)
        | Resource::StorageClass(_)
        | Resource::Role(_)
        | Resource::ClusterRole(_)
        | Resource::RoleBinding(_)
        | Resource::ClusterRoleBinding(_)
        | Resource::Lease(_)
        | Resource::EndpointSlice(_)
        | Resource::PodDisruptionBudget(_)
        | Resource::ControllerRevision(_)
        | Resource::ReplicationController(_)
        | Resource::CSINode(_) => 32,
    }
}

fn as_json(resource: &Resource) -> Value {
    serde_json::to_value(resource).unwrap()
}

fn from_json(json: Value) -> Resource {
    serde_json::from_value(json).unwrap()
}

#[test]
fn every_kind_is_covered_and_the_ones_with_a_status_are_the_ones_in_the_table() {
    let objects = one_of_each_kind();
    let mut kinds: Vec<&str> = objects.iter().map(Resource::kind).collect();
    kinds.sort_unstable();
    kinds.dedup();
    assert_eq!(kinds.len(), number_of_kinds(&objects[0]));

    let statuses = changed_statuses();
    for object in &objects {
        let has_one = as_json(object).get("status").is_some();
        let listed = statuses.contains_key(object.kind());
        assert_eq!(has_one, listed, "{}", object.kind());
    }
}

#[test]
fn an_update_keeps_the_status_and_a_status_write_changes_nothing_else() {
    let statuses = changed_statuses();
    for object in one_of_each_kind() {
        let kind = object.kind().to_string();
        let store = ResourceStore::new();
        let created = as_json(&store.create(object).unwrap());

        // The same object with another label and, where there is one, another status.
        let mut sent = created.clone();
        sent["metadata"]["resourceVersion"] = json!("0");
        sent["metadata"]["labels"] = json!({ "changed": "yes" });
        if let Some((field, value)) = statuses.get(kind.as_str()) {
            assert_ne!(&sent["status"][field], value, "{kind}");
            sent["status"][field] = value.clone();
        }

        let updated = as_json(&store.update(from_json(sent.clone())).unwrap());
        assert_eq!(updated["metadata"]["labels"]["changed"], "yes", "{kind}");
        assert_eq!(updated.get("status"), created.get("status"), "{kind}");

        sent["metadata"]["labels"] = json!({});
        let reported = store.update_status(from_json(sent.clone()));
        if statuses.contains_key(kind.as_str()) {
            let reported = as_json(&reported.unwrap());
            assert_eq!(reported["status"], sent["status"], "{kind}");
            let mut expected = updated.clone();
            expected["status"] = reported["status"].clone();
            expected["metadata"]["resourceVersion"] =
                reported["metadata"]["resourceVersion"].clone();
            assert_eq!(reported, expected, "{kind}");
            let stored = store.get(&kind, "default", "one").unwrap();
            assert_eq!(as_json(&stored), reported, "{kind}");
        } else {
            let refused = reported.unwrap_err();
            assert!(matches!(refused, ApiError::Invalid(_)), "{refused:?}");
            let stored = store.get(&kind, "default", "one").unwrap();
            assert_eq!(as_json(&stored), updated, "{kind}");
        }
    }
}

#[test]
fn a_status_write_follows_the_same_rule_for_versions_as_an_update() {
    let store = ResourceStore::new();
    let pod = || {
        object!(Pod {
            spec: PodSpec::default(),
            status: PodStatus::default()
        })
    };
    let refused = store.update_status(pod()).unwrap_err();
    assert!(matches!(refused, ApiError::NotFound { .. }), "{refused:?}");

    let read = store.create(pod()).unwrap();
    let written = store.update_status(read.clone()).unwrap();
    assert!(read.metadata().resource_version < written.metadata().resource_version);
    let refused = store.update_status(read).unwrap_err();
    assert!(matches!(refused, ApiError::Conflict(_)), "{refused:?}");
    store.update_status(pod()).unwrap();
}
