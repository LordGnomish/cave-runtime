// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The fields of the Kubernetes objects that the program itself works with.
//!
//! The types here are views. An object that a client has sent can have many
//! more fields than its type here, and none of them gets lost: a [`Resource`]
//! carries the whole object along, and what is written of it is that object
//! with the changes that were made to the view. So a controller can read a pod
//! from the store, change one field and write it back.
//!
//! The JSON of a [`Resource`] is the one of Kubernetes. It is also read in the
//! form the program wrote until 2026, with the Rust names of the fields
//! (`api_version`, `resource_version`), because files on the disk have it.
//! The types alone, without `Resource` around them, write only the fields they
//! have.
//!
//! ## Why neither these types nor those of `k8s-openapi` are what is stored
//!
//! The store and the wire hold the JSON itself, checked against the schema of
//! Kubernetes 1.34 ([`crate::api::schema`]). `k8s-openapi` has all fields, but
//! not what a server needs to know about them: which are written when they are
//! empty, by which key a list is merged, what an apply owns. It drops unknown
//! fields without a word, and its version would decide which Kubernetes this
//! server is. The server needs the schema for patches and applies anyway, so
//! it is the one description there is; `k8s-openapi` and `kube` are the clients
//! that the tests check it with.

use crate::api::{decode, defaults, json, kinds, schema, wire};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

/// Common metadata for all K8s resources.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ObjectMeta {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub generate_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    #[serde(with = "wire::uid", skip_serializing_if = "Uuid::is_nil")]
    pub uid: Uuid,
    /// Given by the store with every write; 0 where there is none, as in an
    /// object that was never stored. A writer sends back the one it has read.
    #[serde(
        alias = "resource_version",
        with = "wire::version",
        skip_serializing_if = "wire::is_zero"
    )]
    pub resource_version: u64,
    /// Counts the changes of the spec, for the kinds that Kubernetes counts
    /// them for. Given by the store.
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub generation: u64,
    #[serde(
        alias = "creation_timestamp",
        with = "wire::time",
        skip_serializing_if = "wire::is_no_time"
    )]
    pub creation_timestamp: DateTime<Utc>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub annotations: HashMap<String, String>,
    #[serde(alias = "owner_references", skip_serializing_if = "Vec::is_empty")]
    pub owner_references: Vec<OwnerReference>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub finalizers: Vec<String>,
    /// When the object may go. It is there until its finalizers are gone and,
    /// for a pod, until its containers have ended.
    #[serde(
        alias = "deletion_timestamp",
        with = "wire::optional_time",
        skip_serializing_if = "Option::is_none"
    )]
    pub deletion_timestamp: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletion_grace_period_seconds: Option<i64>,
    /// The object that this is the metadata of.
    #[serde(skip)]
    pub whole: Whole,
}

/// An object with all its fields, as it was read; nothing for one that was
/// made here. It goes along with the metadata, so that a view that is written
/// back does not lose what it does not have.
#[derive(Clone, Default)]
pub struct Whole(Option<Arc<Value>>);

impl std::fmt::Debug for Whole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Whole(..)"
        } else {
            "Whole(none)"
        })
    }
}

impl ObjectMeta {
    pub fn new(name: &str, namespace: &str) -> Self {
        Self {
            name: name.to_string(),
            namespace: namespace.to_string(),
            uid: Uuid::new_v4(),
            creation_timestamp: Utc::now(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OwnerReference {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(with = "wire::uid")]
    pub uid: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ObjectReference {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    #[serde(alias = "api_version", skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "wire::optional_uid"
    )]
    pub uid: Option<Uuid>,
}

impl Default for ObjectReference {
    fn default() -> Self {
        Self {
            kind: String::new(),
            name: String::new(),
            namespace: String::new(),
            api_version: None,
            uid: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalObjectReference {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
}

// ── Shared selector ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelSelector {
    #[serde(alias = "match_labels", skip_serializing_if = "HashMap::is_empty")]
    pub match_labels: HashMap<String, String>,
    #[serde(alias = "match_expressions", skip_serializing_if = "Vec::is_empty")]
    pub match_expressions: Vec<LabelSelectorRequirement>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelSelectorRequirement {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub operator: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

// ── Pod / Container primitives ───────────────────────────────────────────────

/// Pod resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Pod {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: PodSpec,
    pub status: PodStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodSpec {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<ContainerDef>,
    #[serde(alias = "init_containers", skip_serializing_if = "Vec::is_empty")]
    pub init_containers: Vec<ContainerDef>,
    #[serde(alias = "restart_policy", skip_serializing_if = "String::is_empty")]
    pub restart_policy: String,
    #[serde(
        alias = "service_account_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub service_account_name: Option<String>,
    #[serde(alias = "node_name", skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    #[serde(alias = "node_selector", skip_serializing_if = "HashMap::is_empty")]
    pub node_selector: HashMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tolerations: Vec<Toleration>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Volume>,
}

impl Default for PodSpec {
    fn default() -> Self {
        Self {
            containers: vec![],
            init_containers: vec![],
            restart_policy: "Always".into(),
            service_account_name: None,
            node_name: None,
            node_selector: HashMap::new(),
            tolerations: vec![],
            volumes: vec![],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContainerDef {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvVar>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<ContainerPort>,
    pub resources: ResourceRequirements,
    #[serde(alias = "volume_mounts", skip_serializing_if = "Vec::is_empty")]
    pub volume_mounts: Vec<VolumeMount>,
    #[serde(alias = "liveness_probe", skip_serializing_if = "Option::is_none")]
    pub liveness_probe: Option<Probe>,
    #[serde(alias = "readiness_probe", skip_serializing_if = "Option::is_none")]
    pub readiness_probe: Option<Probe>,
    #[serde(alias = "image_pull_policy", skip_serializing_if = "String::is_empty")]
    pub image_pull_policy: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvVar {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(alias = "value_from", skip_serializing_if = "Option::is_none")]
    pub value_from: Option<EnvVarSource>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvVarSource {
    #[serde(alias = "config_map_key_ref", skip_serializing_if = "Option::is_none")]
    pub config_map_key_ref: Option<KeyRef>,
    #[serde(alias = "secret_key_ref", skip_serializing_if = "Option::is_none")]
    pub secret_key_ref: Option<KeyRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyRef {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContainerPort {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(alias = "container_port", deserialize_with = "wire::port")]
    pub container_port: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub protocol: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceRequirements {
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub requests: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub limits: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VolumeMount {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(alias = "mount_path", skip_serializing_if = "String::is_empty")]
    pub mount_path: String,
    #[serde(alias = "read_only")]
    pub read_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Probe {
    #[serde(alias = "http_get", skip_serializing_if = "Option::is_none")]
    pub http_get: Option<HttpGetAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec: Option<ExecAction>,
    #[serde(alias = "tcp_socket", skip_serializing_if = "Option::is_none")]
    pub tcp_socket: Option<TcpSocketAction>,
    #[serde(alias = "initial_delay_seconds")]
    pub initial_delay_seconds: u32,
    #[serde(alias = "period_seconds")]
    pub period_seconds: u32,
    #[serde(alias = "timeout_seconds")]
    pub timeout_seconds: u32,
    #[serde(alias = "failure_threshold")]
    pub failure_threshold: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HttpGetAction {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(deserialize_with = "wire::port")]
    pub port: u16,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecAction {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TcpSocketAction {
    #[serde(deserialize_with = "wire::port")]
    pub port: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Toleration {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub operator: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Volume {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(alias = "config_map", skip_serializing_if = "Option::is_none")]
    pub config_map: Option<ConfigMapVolumeSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretVolumeSource>,
    #[serde(alias = "empty_dir", skip_serializing_if = "Option::is_none")]
    pub empty_dir: Option<EmptyDirVolumeSource>,
    #[serde(alias = "host_path", skip_serializing_if = "Option::is_none")]
    pub host_path: Option<HostPathVolumeSource>,
    #[serde(
        alias = "persistent_volume_claim",
        skip_serializing_if = "Option::is_none"
    )]
    pub persistent_volume_claim: Option<PersistentVolumeClaimVolumeSource>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigMapVolumeSource {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SecretVolumeSource {
    #[serde(alias = "secret_name", skip_serializing_if = "String::is_empty")]
    pub secret_name: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EmptyDirVolumeSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub medium: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostPathVolumeSource {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolumeClaimVolumeSource {
    #[serde(alias = "claim_name", skip_serializing_if = "String::is_empty")]
    pub claim_name: String,
    #[serde(alias = "read_only")]
    pub read_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodStatus {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phase: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<PodCondition>,
    #[serde(
        rename = "hostIP",
        alias = "host_ip",
        skip_serializing_if = "Option::is_none"
    )]
    pub host_ip: Option<String>,
    #[serde(
        rename = "podIP",
        alias = "pod_ip",
        skip_serializing_if = "Option::is_none"
    )]
    pub pod_ip: Option<String>,
    #[serde(alias = "container_statuses", skip_serializing_if = "Vec::is_empty")]
    pub container_statuses: Vec<ContainerStatus>,
    #[serde(
        alias = "start_time",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub start_time: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodCondition {
    #[serde(
        rename = "type",
        alias = "condition_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub condition_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(alias = "last_transition_time", with = "wire::time")]
    pub last_transition_time: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContainerStatus {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub ready: bool,
    #[serde(alias = "restart_count")]
    pub restart_count: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image: String,
    pub started: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodTemplateSpec {
    #[serde(serialize_with = "wire::template_metadata")]
    pub metadata: ObjectMeta,
    pub spec: PodSpec,
}

impl Default for PodTemplateSpec {
    fn default() -> Self {
        Self {
            metadata: ObjectMeta::new("", ""),
            spec: PodSpec::default(),
        }
    }
}

// ── Deployment ───────────────────────────────────────────────────────────────

/// Deployment resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Deployment {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: DeploymentSpec,
    pub status: DeploymentStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeploymentSpec {
    pub replicas: u32,
    pub selector: LabelSelector,
    pub template: PodTemplateSpec,
    pub strategy: DeploymentStrategy,
}

impl Default for DeploymentSpec {
    fn default() -> Self {
        Self {
            replicas: 1,
            selector: LabelSelector::default(),
            template: PodTemplateSpec::default(),
            strategy: DeploymentStrategy {
                strategy_type: "RollingUpdate".into(),
                rolling_update: None,
            },
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeploymentStrategy {
    #[serde(
        rename = "type",
        alias = "strategy_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub strategy_type: String,
    #[serde(alias = "rolling_update", skip_serializing_if = "Option::is_none")]
    pub rolling_update: Option<RollingUpdateDeployment>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RollingUpdateDeployment {
    #[serde(
        alias = "max_unavailable",
        skip_serializing_if = "String::is_empty",
        with = "wire::number_or_text"
    )]
    pub max_unavailable: String,
    #[serde(
        alias = "max_surge",
        skip_serializing_if = "String::is_empty",
        with = "wire::number_or_text"
    )]
    pub max_surge: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeploymentStatus {
    pub replicas: u32,
    #[serde(alias = "ready_replicas")]
    pub ready_replicas: u32,
    #[serde(alias = "available_replicas")]
    pub available_replicas: u32,
    #[serde(alias = "updated_replicas")]
    pub updated_replicas: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<DeploymentCondition>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeploymentCondition {
    #[serde(
        rename = "type",
        alias = "condition_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub condition_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(alias = "last_transition_time", with = "wire::time")]
    pub last_transition_time: DateTime<Utc>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

// ── Scale (status subresource) ────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Scale {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: ScaleSpec,
    pub status: ScaleStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScaleSpec {
    pub replicas: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScaleStatus {
    pub replicas: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
}

// ── StatefulSet ───────────────────────────────────────────────────────────────

/// StatefulSet resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StatefulSet {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: StatefulSetSpec,
    pub status: StatefulSetStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StatefulSetSpec {
    pub replicas: u32,
    pub selector: LabelSelector,
    pub template: PodTemplateSpec,
    #[serde(alias = "service_name", skip_serializing_if = "String::is_empty")]
    pub service_name: String,
    #[serde(
        alias = "volume_claim_templates",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub volume_claim_templates: Vec<PersistentVolumeClaim>,
}

impl Default for StatefulSetSpec {
    fn default() -> Self {
        Self {
            replicas: 1,
            selector: LabelSelector::default(),
            template: PodTemplateSpec::default(),
            service_name: String::new(),
            volume_claim_templates: vec![],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StatefulSetStatus {
    pub replicas: u32,
    #[serde(alias = "ready_replicas")]
    pub ready_replicas: u32,
    #[serde(alias = "current_replicas")]
    pub current_replicas: u32,
    #[serde(alias = "updated_replicas")]
    pub updated_replicas: u32,
    #[serde(alias = "current_revision", skip_serializing_if = "String::is_empty")]
    pub current_revision: String,
    #[serde(alias = "update_revision", skip_serializing_if = "String::is_empty")]
    pub update_revision: String,
}

// ── DaemonSet ─────────────────────────────────────────────────────────────────

/// DaemonSet resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonSet {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: DaemonSetSpec,
    pub status: DaemonSetStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonSetSpec {
    pub selector: LabelSelector,
    pub template: PodTemplateSpec,
    #[serde(alias = "update_strategy")]
    pub update_strategy: DaemonSetUpdateStrategy,
}

impl Default for DaemonSetSpec {
    fn default() -> Self {
        Self {
            selector: LabelSelector::default(),
            template: PodTemplateSpec::default(),
            update_strategy: DaemonSetUpdateStrategy {
                update_strategy_type: "RollingUpdate".into(),
            },
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonSetUpdateStrategy {
    #[serde(
        rename = "type",
        alias = "update_strategy_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub update_strategy_type: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonSetStatus {
    #[serde(alias = "desired_number_scheduled")]
    pub desired_number_scheduled: u32,
    #[serde(alias = "current_number_scheduled")]
    pub current_number_scheduled: u32,
    #[serde(alias = "number_ready")]
    pub number_ready: u32,
    #[serde(alias = "number_available")]
    pub number_available: u32,
    #[serde(alias = "number_unavailable")]
    pub number_unavailable: u32,
}

// ── ReplicaSet ────────────────────────────────────────────────────────────────

/// ReplicaSet resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplicaSet {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: ReplicaSetSpec,
    pub status: ReplicaSetStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplicaSetSpec {
    pub replicas: u32,
    pub selector: LabelSelector,
    pub template: PodTemplateSpec,
}

impl Default for ReplicaSetSpec {
    fn default() -> Self {
        Self {
            replicas: 1,
            selector: LabelSelector::default(),
            template: PodTemplateSpec::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplicaSetStatus {
    pub replicas: u32,
    #[serde(alias = "ready_replicas")]
    pub ready_replicas: u32,
    #[serde(alias = "available_replicas")]
    pub available_replicas: u32,
}

// ── Job / CronJob ─────────────────────────────────────────────────────────────

/// Job resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Job {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: JobSpec,
    pub status: JobStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobSpec {
    pub template: PodTemplateSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallelism: Option<u32>,
    #[serde(
        alias = "backoff_limit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub backoff_limit: Option<u32>,
    #[serde(
        alias = "active_deadline_seconds",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub active_deadline_seconds: Option<u64>,
}

impl Default for JobSpec {
    fn default() -> Self {
        Self {
            template: PodTemplateSpec::default(),
            completions: Some(1),
            parallelism: Some(1),
            backoff_limit: Some(6),
            active_deadline_seconds: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobStatus {
    pub active: u32,
    pub succeeded: u32,
    pub failed: u32,
    #[serde(
        alias = "completion_time",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub completion_time: Option<DateTime<Utc>>,
    #[serde(
        alias = "start_time",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub start_time: Option<DateTime<Utc>>,
}

/// CronJob resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CronJob {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: CronJobSpec,
    pub status: CronJobStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CronJobSpec {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub schedule: String,
    #[serde(alias = "job_template")]
    pub job_template: JobTemplateSpec,
    #[serde(alias = "concurrency_policy", skip_serializing_if = "String::is_empty")]
    pub concurrency_policy: String,
    pub suspend: bool,
    #[serde(
        alias = "successful_jobs_history_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub successful_jobs_history_limit: Option<u32>,
    #[serde(
        alias = "failed_jobs_history_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub failed_jobs_history_limit: Option<u32>,
}

impl Default for CronJobSpec {
    fn default() -> Self {
        Self {
            schedule: "0 * * * *".into(),
            job_template: JobTemplateSpec::default(),
            concurrency_policy: "Allow".into(),
            suspend: false,
            successful_jobs_history_limit: Some(3),
            failed_jobs_history_limit: Some(1),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobTemplateSpec {
    #[serde(serialize_with = "wire::template_metadata")]
    pub metadata: ObjectMeta,
    pub spec: JobSpec,
}

impl Default for JobTemplateSpec {
    fn default() -> Self {
        Self {
            metadata: ObjectMeta::new("", ""),
            spec: JobSpec::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CronJobStatus {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub active: Vec<ObjectReference>,
    #[serde(
        alias = "last_schedule_time",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub last_schedule_time: Option<DateTime<Utc>>,
    #[serde(
        alias = "last_successful_time",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub last_successful_time: Option<DateTime<Utc>>,
}

// ── Ingress ───────────────────────────────────────────────────────────────────

/// Ingress resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ingress {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: IngressSpec,
    pub status: IngressStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressSpec {
    #[serde(alias = "ingress_class_name", skip_serializing_if = "Option::is_none")]
    pub ingress_class_name: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<IngressRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tls: Vec<IngressTLS>,
    #[serde(alias = "default_backend", skip_serializing_if = "Option::is_none")]
    pub default_backend: Option<IngressBackend>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<HTTPIngressRuleValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HTTPIngressRuleValue {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<HTTPIngressPath>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HTTPIngressPath {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(alias = "path_type", skip_serializing_if = "String::is_empty")]
    pub path_type: String,
    pub backend: IngressBackend,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressBackend {
    pub service: IngressServiceBackend,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressServiceBackend {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub port: ServiceBackendPort,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceBackendPort {
    #[serde(deserialize_with = "wire::port")]
    pub number: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressTLS {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    #[serde(alias = "secret_name", skip_serializing_if = "Option::is_none")]
    pub secret_name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressStatus {
    #[serde(alias = "load_balancer")]
    pub load_balancer: IngressLoadBalancerStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressLoadBalancerStatus {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ingress: Vec<IngressLoadBalancerIngress>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IngressLoadBalancerIngress {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

// ── NetworkPolicy ─────────────────────────────────────────────────────────────

/// NetworkPolicy resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicy {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: NetworkPolicySpec,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicySpec {
    #[serde(alias = "pod_selector")]
    pub pod_selector: LabelSelector,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ingress: Vec<NetworkPolicyIngressRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<NetworkPolicyEgressRule>,
    #[serde(alias = "policy_types", skip_serializing_if = "Vec::is_empty")]
    pub policy_types: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicyIngressRule {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<NetworkPolicyPeer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<NetworkPolicyPort>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicyEgressRule {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<NetworkPolicyPeer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<NetworkPolicyPort>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicyPeer {
    #[serde(alias = "pod_selector", skip_serializing_if = "Option::is_none")]
    pub pod_selector: Option<LabelSelector>,
    #[serde(alias = "namespace_selector", skip_serializing_if = "Option::is_none")]
    pub namespace_selector: Option<LabelSelector>,
    #[serde(alias = "ip_block", skip_serializing_if = "Option::is_none")]
    pub ip_block: Option<IPBlock>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IPBlock {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cidr: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPolicyPort {
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "wire::optional_port"
    )]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

// ── Storage ───────────────────────────────────────────────────────────────────

/// PersistentVolume resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolume {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: PersistentVolumeSpec,
    pub status: PersistentVolumeStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolumeSpec {
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub capacity: HashMap<String, String>,
    #[serde(alias = "access_modes", skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<String>,
    #[serde(
        rename = "persistentVolumeReclaimPolicy",
        alias = "reclaim_policy",
        skip_serializing_if = "String::is_empty"
    )]
    pub reclaim_policy: String,
    #[serde(alias = "storage_class_name", skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    #[serde(alias = "volume_mode", skip_serializing_if = "Option::is_none")]
    pub volume_mode: Option<String>,
    #[serde(alias = "claim_ref", skip_serializing_if = "Option::is_none")]
    pub claim_ref: Option<ObjectReference>,
}

impl Default for PersistentVolumeSpec {
    fn default() -> Self {
        Self {
            capacity: HashMap::new(),
            access_modes: vec!["ReadWriteOnce".into()],
            reclaim_policy: "Retain".into(),
            storage_class_name: None,
            volume_mode: Some("Filesystem".into()),
            claim_ref: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolumeStatus {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Default for PersistentVolumeStatus {
    fn default() -> Self {
        Self {
            phase: "Available".into(),
            reason: None,
            message: None,
        }
    }
}

/// PersistentVolumeClaim resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolumeClaim {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: PersistentVolumeClaimSpec,
    pub status: PersistentVolumeClaimStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolumeClaimSpec {
    #[serde(alias = "access_modes", skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<String>,
    pub resources: ResourceRequirements,
    #[serde(alias = "storage_class_name", skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    #[serde(alias = "volume_name", skip_serializing_if = "Option::is_none")]
    pub volume_name: Option<String>,
    #[serde(alias = "volume_mode", skip_serializing_if = "Option::is_none")]
    pub volume_mode: Option<String>,
}

impl Default for PersistentVolumeClaimSpec {
    fn default() -> Self {
        Self {
            access_modes: vec!["ReadWriteOnce".into()],
            resources: ResourceRequirements::default(),
            storage_class_name: None,
            volume_name: None,
            volume_mode: Some("Filesystem".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistentVolumeClaimStatus {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phase: String,
    #[serde(alias = "access_modes", skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub capacity: HashMap<String, String>,
}

impl Default for PersistentVolumeClaimStatus {
    fn default() -> Self {
        Self {
            phase: "Pending".into(),
            access_modes: vec![],
            capacity: HashMap::new(),
        }
    }
}

/// StorageClass resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StorageClass {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provisioner: String,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub parameters: HashMap<String, String>,
    #[serde(alias = "reclaim_policy", skip_serializing_if = "Option::is_none")]
    pub reclaim_policy: Option<String>,
    #[serde(alias = "volume_binding_mode", skip_serializing_if = "Option::is_none")]
    pub volume_binding_mode: Option<String>,
    #[serde(alias = "allow_volume_expansion")]
    pub allow_volume_expansion: bool,
}

// ── RBAC ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PolicyRule {
    #[serde(alias = "api_groups", skip_serializing_if = "Vec::is_empty")]
    pub api_groups: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub verbs: Vec<String>,
    #[serde(alias = "resource_names", skip_serializing_if = "Vec::is_empty")]
    pub resource_names: Vec<String>,
    /// Paths that are no resource, `nonResourceURLs` in Kubernetes. An object
    /// from before this field has none.
    #[serde(
        rename = "nonResourceURLs",
        alias = "non_resource_urls",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub non_resource_urls: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoleRef {
    #[serde(alias = "api_group", skip_serializing_if = "String::is_empty")]
    pub api_group: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Subject {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(alias = "api_group", skip_serializing_if = "Option::is_none")]
    pub api_group: Option<String>,
}

/// Role resource (namespaced).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Role {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<PolicyRule>,
}

/// ClusterRole resource (cluster-scoped).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClusterRole {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<PolicyRule>,
    #[serde(alias = "aggregation_rule", skip_serializing_if = "Option::is_none")]
    pub aggregation_rule: Option<AggregationRule>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AggregationRule {
    #[serde(
        alias = "cluster_role_selectors",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub cluster_role_selectors: Vec<LabelSelector>,
}

/// RoleBinding resource (namespaced).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoleBinding {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subjects: Vec<Subject>,
    #[serde(alias = "role_ref")]
    pub role_ref: RoleRef,
}

/// ClusterRoleBinding resource (cluster-scoped).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClusterRoleBinding {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subjects: Vec<Subject>,
    #[serde(alias = "role_ref")]
    pub role_ref: RoleRef,
}

// ── Core v1 resources ─────────────────────────────────────────────────────────

/// Service resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Service {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: ServiceSpec,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceSpec {
    #[serde(
        rename = "type",
        alias = "service_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub service_type: String,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub selector: HashMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<ServicePort>,
    #[serde(
        rename = "clusterIP",
        alias = "cluster_ip",
        skip_serializing_if = "Option::is_none"
    )]
    pub cluster_ip: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServicePort {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(deserialize_with = "wire::port")]
    pub port: u16,
    #[serde(alias = "target_port", deserialize_with = "wire::port")]
    pub target_port: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub protocol: String,
}

/// ConfigMap resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigMap {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub data: HashMap<String, String>,
}

/// Secret resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Secret {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub data: HashMap<String, String>,
    #[serde(
        rename = "type",
        alias = "secret_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub secret_type: String,
}

/// Namespace resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Namespace {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub status: NamespaceStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NamespaceStatus {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phase: String,
}

/// ServiceAccount resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceAccount {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<ObjectReference>,
    #[serde(alias = "image_pull_secrets", skip_serializing_if = "Vec::is_empty")]
    pub image_pull_secrets: Vec<LocalObjectReference>,
    #[serde(
        alias = "automount_service_account_token",
        skip_serializing_if = "Option::is_none"
    )]
    pub automount_service_account_token: Option<bool>,
}

/// Node resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Node {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: NodeSpec,
    pub status: NodeStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeSpec {
    #[serde(
        rename = "podCIDR",
        alias = "pod_cidr",
        skip_serializing_if = "Option::is_none"
    )]
    pub pod_cidr: Option<String>,
    #[serde(
        rename = "providerID",
        alias = "provider_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider_id: Option<String>,
    pub unschedulable: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taints: Vec<Taint>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Taint {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub effect: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeStatus {
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub capacity: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub allocatable: HashMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<NodeCondition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<NodeAddress>,
    #[serde(alias = "node_info")]
    pub node_info: NodeSystemInfo,
}

impl Default for NodeStatus {
    fn default() -> Self {
        Self {
            capacity: HashMap::new(),
            allocatable: HashMap::new(),
            conditions: vec![],
            addresses: vec![],
            node_info: NodeSystemInfo::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeCondition {
    #[serde(
        rename = "type",
        alias = "condition_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub condition_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(alias = "last_transition_time", with = "wire::time")]
    pub last_transition_time: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeAddress {
    #[serde(
        rename = "type",
        alias = "address_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub address_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub address: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeSystemInfo {
    #[serde(
        rename = "machineID",
        alias = "machine_id",
        skip_serializing_if = "String::is_empty"
    )]
    pub machine_id: String,
    #[serde(alias = "kernel_version", skip_serializing_if = "String::is_empty")]
    pub kernel_version: String,
    #[serde(alias = "os_image", skip_serializing_if = "String::is_empty")]
    pub os_image: String,
    #[serde(
        alias = "container_runtime_version",
        skip_serializing_if = "String::is_empty"
    )]
    pub container_runtime_version: String,
    #[serde(alias = "kubelet_version", skip_serializing_if = "String::is_empty")]
    pub kubelet_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub architecture: String,
    #[serde(alias = "operating_system", skip_serializing_if = "String::is_empty")]
    pub operating_system: String,
}

/// Event resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KubeEvent {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(alias = "involved_object")]
    pub involved_object: ObjectReference,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(
        rename = "type",
        alias = "event_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub event_type: String,
    pub count: u32,
    #[serde(
        alias = "first_timestamp",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub first_timestamp: Option<DateTime<Utc>>,
    #[serde(
        alias = "last_timestamp",
        skip_serializing_if = "Option::is_none",
        with = "wire::optional_time"
    )]
    pub last_timestamp: Option<DateTime<Utc>>,
    pub source: EventSource,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EventSource {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub component: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// Endpoints resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Endpoints {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subsets: Vec<EndpointSubset>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EndpointSubset {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<EndpointAddress>,
    #[serde(alias = "not_ready_addresses", skip_serializing_if = "Vec::is_empty")]
    pub not_ready_addresses: Vec<EndpointAddress>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<EndpointPort>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EndpointAddress {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(alias = "target_ref", skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<ObjectReference>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EndpointPort {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(deserialize_with = "wire::port")]
    pub port: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub protocol: String,
}

/// ResourceQuota resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceQuota {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: ResourceQuotaSpec,
    pub status: ResourceQuotaStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceQuotaSpec {
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub hard: HashMap<String, String>,
    #[serde(alias = "scope_selector", skip_serializing_if = "Option::is_none")]
    pub scope_selector: Option<ScopeSelector>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScopeSelector {
    #[serde(alias = "match_expressions", skip_serializing_if = "Vec::is_empty")]
    pub match_expressions: Vec<ScopedResourceSelectorRequirement>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScopedResourceSelectorRequirement {
    #[serde(alias = "scope_name", skip_serializing_if = "String::is_empty")]
    pub scope_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub operator: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceQuotaStatus {
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub hard: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub used: HashMap<String, String>,
}

/// LimitRange resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitRange {
    #[serde(alias = "api_version", skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: LimitRangeSpec,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitRangeSpec {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<LimitRangeItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitRangeItem {
    #[serde(
        rename = "type",
        alias = "limit_type",
        skip_serializing_if = "String::is_empty"
    )]
    pub limit_type: String,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub max: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub min: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub default: HashMap<String, String>,
    #[serde(alias = "default_request", skip_serializing_if = "HashMap::is_empty")]
    pub default_request: HashMap<String, String>,
}

// ── Kinds of the controllers ──────────────────────────────────────────────────

/// `coordination.k8s.io/v1`: who leads, or that a node is alive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Lease {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: LeaseSpec,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LeaseSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder_identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_duration_seconds: Option<i32>,
}

/// `discovery.k8s.io/v1`: the addresses behind a service.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EndpointSlice {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub address_type: String,
}

/// `policy/v1`: how many pods may be missing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodDisruptionBudget {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub status: PodDisruptionBudgetStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodDisruptionBudgetStatus {
    pub disruptions_allowed: i32,
    pub current_healthy: i32,
    pub desired_healthy: i32,
    pub expected_pods: i32,
}

/// `apps/v1`: a former template of a daemon set or a stateful set.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ControllerRevision {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub revision: i64,
}

/// `v1`: what replica sets have replaced.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplicationController {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
    pub spec: ReplicationControllerSpec,
    pub status: ReplicationControllerStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplicationControllerSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replicas: Option<i32>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub selector: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplicationControllerStatus {
    pub replicas: i32,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub ready_replicas: u64,
}

/// `storage.k8s.io/v1`: the CSI drivers of a node.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CSINode {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(skip)]
    pub kind: String,
    pub metadata: ObjectMeta,
}

// ── Generic resource wrapper ──────────────────────────────────────────────────

/// All resource types as a single enum for the store.
///
/// Its JSON is the whole object in the form of Kubernetes, see the
/// [module](self).
#[derive(Debug, Clone)]
pub enum Resource {
    // Core v1 — namespaced
    Pod(Pod),
    Service(Service),
    ConfigMap(ConfigMap),
    Secret(Secret),
    ServiceAccount(ServiceAccount),
    KubeEvent(KubeEvent),
    Endpoints(Endpoints),
    ResourceQuota(ResourceQuota),
    LimitRange(LimitRange),
    PersistentVolumeClaim(PersistentVolumeClaim),
    // Core v1 — cluster-scoped
    Namespace(Namespace),
    Node(Node),
    PersistentVolume(PersistentVolume),
    // apps/v1
    Deployment(Deployment),
    StatefulSet(StatefulSet),
    DaemonSet(DaemonSet),
    ReplicaSet(ReplicaSet),
    // batch/v1
    Job(Job),
    CronJob(CronJob),
    // networking.k8s.io/v1
    Ingress(Ingress),
    NetworkPolicy(NetworkPolicy),
    // storage.k8s.io/v1
    StorageClass(StorageClass),
    // rbac.authorization.k8s.io/v1
    Role(Role),
    ClusterRole(ClusterRole),
    RoleBinding(RoleBinding),
    ClusterRoleBinding(ClusterRoleBinding),
    // Those of the controllers, the scheduler and the nodes
    Lease(Lease),
    EndpointSlice(EndpointSlice),
    PodDisruptionBudget(PodDisruptionBudget),
    ControllerRevision(ControllerRevision),
    ReplicationController(ReplicationController),
    CSINode(CSINode),
}

impl Resource {
    pub fn kind(&self) -> &str {
        match self {
            Resource::Pod(_) => "Pod",
            Resource::Service(_) => "Service",
            Resource::ConfigMap(_) => "ConfigMap",
            Resource::Secret(_) => "Secret",
            Resource::ServiceAccount(_) => "ServiceAccount",
            Resource::KubeEvent(_) => "KubeEvent",
            Resource::Endpoints(_) => "Endpoints",
            Resource::ResourceQuota(_) => "ResourceQuota",
            Resource::LimitRange(_) => "LimitRange",
            Resource::PersistentVolumeClaim(_) => "PersistentVolumeClaim",
            Resource::Namespace(_) => "Namespace",
            Resource::Node(_) => "Node",
            Resource::PersistentVolume(_) => "PersistentVolume",
            Resource::Deployment(_) => "Deployment",
            Resource::StatefulSet(_) => "StatefulSet",
            Resource::DaemonSet(_) => "DaemonSet",
            Resource::ReplicaSet(_) => "ReplicaSet",
            Resource::Job(_) => "Job",
            Resource::CronJob(_) => "CronJob",
            Resource::Ingress(_) => "Ingress",
            Resource::NetworkPolicy(_) => "NetworkPolicy",
            Resource::StorageClass(_) => "StorageClass",
            Resource::Role(_) => "Role",
            Resource::ClusterRole(_) => "ClusterRole",
            Resource::RoleBinding(_) => "RoleBinding",
            Resource::ClusterRoleBinding(_) => "ClusterRoleBinding",
            Resource::Lease(_) => "Lease",
            Resource::EndpointSlice(_) => "EndpointSlice",
            Resource::PodDisruptionBudget(_) => "PodDisruptionBudget",
            Resource::ControllerRevision(_) => "ControllerRevision",
            Resource::ReplicationController(_) => "ReplicationController",
            Resource::CSINode(_) => "CSINode",
        }
    }

    pub fn metadata(&self) -> &ObjectMeta {
        match self {
            Resource::Pod(r) => &r.metadata,
            Resource::Service(r) => &r.metadata,
            Resource::ConfigMap(r) => &r.metadata,
            Resource::Secret(r) => &r.metadata,
            Resource::ServiceAccount(r) => &r.metadata,
            Resource::KubeEvent(r) => &r.metadata,
            Resource::Endpoints(r) => &r.metadata,
            Resource::ResourceQuota(r) => &r.metadata,
            Resource::LimitRange(r) => &r.metadata,
            Resource::PersistentVolumeClaim(r) => &r.metadata,
            Resource::Namespace(r) => &r.metadata,
            Resource::Node(r) => &r.metadata,
            Resource::PersistentVolume(r) => &r.metadata,
            Resource::Deployment(r) => &r.metadata,
            Resource::StatefulSet(r) => &r.metadata,
            Resource::DaemonSet(r) => &r.metadata,
            Resource::ReplicaSet(r) => &r.metadata,
            Resource::Job(r) => &r.metadata,
            Resource::CronJob(r) => &r.metadata,
            Resource::Ingress(r) => &r.metadata,
            Resource::NetworkPolicy(r) => &r.metadata,
            Resource::StorageClass(r) => &r.metadata,
            Resource::Role(r) => &r.metadata,
            Resource::ClusterRole(r) => &r.metadata,
            Resource::RoleBinding(r) => &r.metadata,
            Resource::ClusterRoleBinding(r) => &r.metadata,
            Resource::Lease(r) => &r.metadata,
            Resource::EndpointSlice(r) => &r.metadata,
            Resource::PodDisruptionBudget(r) => &r.metadata,
            Resource::ControllerRevision(r) => &r.metadata,
            Resource::ReplicationController(r) => &r.metadata,
            Resource::CSINode(r) => &r.metadata,
        }
    }

    pub fn metadata_mut(&mut self) -> &mut ObjectMeta {
        match self {
            Resource::Pod(r) => &mut r.metadata,
            Resource::Service(r) => &mut r.metadata,
            Resource::ConfigMap(r) => &mut r.metadata,
            Resource::Secret(r) => &mut r.metadata,
            Resource::ServiceAccount(r) => &mut r.metadata,
            Resource::KubeEvent(r) => &mut r.metadata,
            Resource::Endpoints(r) => &mut r.metadata,
            Resource::ResourceQuota(r) => &mut r.metadata,
            Resource::LimitRange(r) => &mut r.metadata,
            Resource::PersistentVolumeClaim(r) => &mut r.metadata,
            Resource::Namespace(r) => &mut r.metadata,
            Resource::Node(r) => &mut r.metadata,
            Resource::PersistentVolume(r) => &mut r.metadata,
            Resource::Deployment(r) => &mut r.metadata,
            Resource::StatefulSet(r) => &mut r.metadata,
            Resource::DaemonSet(r) => &mut r.metadata,
            Resource::ReplicaSet(r) => &mut r.metadata,
            Resource::Job(r) => &mut r.metadata,
            Resource::CronJob(r) => &mut r.metadata,
            Resource::Ingress(r) => &mut r.metadata,
            Resource::NetworkPolicy(r) => &mut r.metadata,
            Resource::StorageClass(r) => &mut r.metadata,
            Resource::Role(r) => &mut r.metadata,
            Resource::ClusterRole(r) => &mut r.metadata,
            Resource::RoleBinding(r) => &mut r.metadata,
            Resource::ClusterRoleBinding(r) => &mut r.metadata,
            Resource::Lease(r) => &mut r.metadata,
            Resource::EndpointSlice(r) => &mut r.metadata,
            Resource::PodDisruptionBudget(r) => &mut r.metadata,
            Resource::ControllerRevision(r) => &mut r.metadata,
            Resource::ReplicationController(r) => &mut r.metadata,
            Resource::CSINode(r) => &mut r.metadata,
        }
    }

    pub fn name(&self) -> &str {
        &self.metadata().name
    }
    pub fn namespace(&self) -> &str {
        &self.metadata().namespace
    }
}

/// Calls a macro with the name of every kind in [`Resource`].
macro_rules! for_every_kind {
    ($call:ident) => {
        $call!(
            Pod Service ConfigMap Secret ServiceAccount KubeEvent Endpoints ResourceQuota
            LimitRange PersistentVolumeClaim Namespace Node PersistentVolume Deployment
            StatefulSet DaemonSet ReplicaSet Job CronJob Ingress NetworkPolicy StorageClass Role
            ClusterRole RoleBinding ClusterRoleBinding
            Lease EndpointSlice PodDisruptionBudget ControllerRevision ReplicationController
            CSINode
        )
    };
}

impl Resource {
    /// What the table of kinds says about this one.
    pub fn api_kind(&self) -> &'static kinds::Kind {
        kinds::by_kind(self.kind()).expect("`every_kind_is_in_the_table` holds")
    }

    /// The view on a whole object, which it carries along.
    ///
    /// Fails if `kind` is none of these, or if a value does not fit a type
    /// here. An object that was decoded with the schema fits.
    pub fn from_object(object: Arc<Value>) -> Result<Self, String> {
        let kind = json::text(&object, &["kind"]);
        let kind = kinds::by_kind(kind).ok_or_else(|| format!("there is no kind {kind:?}"))?;
        let mut resource = Self::view(wire::without_nulls(&object), kind)?;
        resource.metadata_mut().whole = Whole(Some(object));
        Ok(resource)
    }

    fn view(object: Value, kind: &kinds::Kind) -> Result<Self, String> {
        macro_rules! read {
            ($($kind:ident)*) => {
                match kind.stored {
                    $(stringify!($kind) => {
                        let mut read: $kind =
                            serde_json::from_value(object).map_err(|e| e.to_string())?;
                        read.kind = kind.kind.to_string();
                        read.api_version = kind.api_version();
                        Self::$kind(read)
                    })*
                    other => return Err(format!("there is no kind {other:?}")),
                }
            };
        }
        Ok(for_every_kind!(read))
    }

    /// The fields that the view has.
    fn fields(&self) -> Value {
        macro_rules! write {
            ($($kind:ident)*) => {
                match self {
                    $(Self::$kind(one) => serde_json::to_value(one),)*
                }
            };
        }
        // A map with text for keys can always be written.
        for_every_kind!(write).unwrap_or_default()
    }

    /// The whole object: the one this was read from with the changes that were
    /// made since, or what the view has if it was made here.
    pub fn to_object(&self) -> Arc<Value> {
        let kind = self.api_kind();
        let now = self.fields();
        let whole = self.metadata().whole.0.as_ref();
        let mut object = match whole {
            Some(whole) => {
                let before = Self::view(wire::without_nulls(whole), kind).map(|r| r.fields());
                match before {
                    Ok(before) if before == now => return whole.clone(),
                    Ok(before) => wire::carry_over(whole, &before, &now),
                    Err(_) => now,
                }
            }
            None => now,
        };
        let fields = json::fields(&mut object);
        fields.insert("kind".into(), kind.kind.into());
        fields.insert("apiVersion".into(), kind.api_version().into());
        if whole.is_none() {
            let node = schema::root(kind.object);
            decode::normalise(&mut object, &node);
        }
        Arc::new(object)
    }

    /// Reads an object of the kind `kind` from the JSON that a client sends:
    /// like the routes, with the names the API has and no others.
    pub(crate) fn from_body(body: &[u8], kind: &kinds::Kind) -> Result<Self, String> {
        let (sent, _) = json::parse(body).map_err(|e| e.to_string())?;
        if !sent.is_object() {
            return Err("it is no object".into());
        }
        let node = schema::root(kind.object);
        let mut object = decode::decode(sent, &node, &mut Vec::new())?;
        json::fields(&mut object).insert("kind".into(), kind.kind.into());
        decode::normalise(&mut object, &node);
        defaults::set_defaults(&mut object, kind);
        decode::normalise(&mut object, &node);
        Self::from_object(Arc::new(object))
    }

    /// Reads the JSON of an object, in the form of Kubernetes or in the old
    /// one of this program. A value that is stored is there, whatever a client
    /// may send now, so one that Kubernetes would refuse stays as it is.
    fn from_json(object: Value) -> Result<Self, String> {
        let name = json::text(&object, &["kind"]);
        let kind = kinds::by_kind(name).ok_or_else(|| format!("there is no kind {name:?}"))?;
        let node = schema::root(kind.object);
        let mut object = if object.get("api_version").is_some() {
            let mut old = Self::view(wire::without_nulls(&object), kind)?;
            if let Self::Secret(secret) = &mut old {
                secret.data.values_mut().for_each(wire::make_base64);
            }
            Arc::unwrap_or_clone(old.to_object())
        } else {
            object
        };
        if let Ok(decoded) = decode::decode(object.clone(), &node, &mut Vec::new()) {
            object = decoded;
        }
        decode::normalise(&mut object, &node);
        defaults::set_defaults(&mut object, kind);
        decode::normalise(&mut object, &node);
        Self::from_object(Arc::new(object))
    }
}

impl Serialize for Resource {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.to_object().serialize(to)
    }
}

impl<'de> Deserialize<'de> for Resource {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        Self::from_json(Value::deserialize(from)?).map_err(serde::de::Error::custom)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_object_meta_new() {
        let m = ObjectMeta::new("nginx", "default");
        assert_eq!(m.name, "nginx");
        assert_eq!(m.namespace, "default");
        assert_eq!(m.resource_version, 0);
    }

    #[test]
    fn test_resource_kind_configmap() {
        let cm = Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new("test", "default"),
            data: HashMap::new(),
        });
        assert_eq!(cm.kind(), "ConfigMap");
        assert_eq!(cm.name(), "test");
    }

    #[test]
    fn test_resource_kind_all_variants() {
        let meta = || ObjectMeta::new("x", "default");
        let cluster_meta = || ObjectMeta::new("x", "");
        let role_ref = || RoleRef {
            api_group: "rbac.authorization.k8s.io".into(),
            kind: "Role".into(),
            name: "r".into(),
        };

        assert_eq!(
            Resource::StatefulSet(StatefulSet {
                api_version: "apps/v1".into(),
                kind: "StatefulSet".into(),
                metadata: meta(),
                spec: StatefulSetSpec::default(),
                status: StatefulSetStatus::default()
            })
            .kind(),
            "StatefulSet"
        );
        assert_eq!(
            Resource::DaemonSet(DaemonSet {
                api_version: "apps/v1".into(),
                kind: "DaemonSet".into(),
                metadata: meta(),
                spec: DaemonSetSpec::default(),
                status: DaemonSetStatus::default()
            })
            .kind(),
            "DaemonSet"
        );
        assert_eq!(
            Resource::ReplicaSet(ReplicaSet {
                api_version: "apps/v1".into(),
                kind: "ReplicaSet".into(),
                metadata: meta(),
                spec: ReplicaSetSpec::default(),
                status: ReplicaSetStatus::default()
            })
            .kind(),
            "ReplicaSet"
        );
        assert_eq!(
            Resource::Job(Job {
                api_version: "batch/v1".into(),
                kind: "Job".into(),
                metadata: meta(),
                spec: JobSpec::default(),
                status: JobStatus::default()
            })
            .kind(),
            "Job"
        );
        assert_eq!(
            Resource::CronJob(CronJob {
                api_version: "batch/v1".into(),
                kind: "CronJob".into(),
                metadata: meta(),
                spec: CronJobSpec::default(),
                status: CronJobStatus::default()
            })
            .kind(),
            "CronJob"
        );
        assert_eq!(
            Resource::Ingress(Ingress {
                api_version: "networking.k8s.io/v1".into(),
                kind: "Ingress".into(),
                metadata: meta(),
                spec: IngressSpec::default(),
                status: IngressStatus::default()
            })
            .kind(),
            "Ingress"
        );
        assert_eq!(
            Resource::NetworkPolicy(NetworkPolicy {
                api_version: "networking.k8s.io/v1".into(),
                kind: "NetworkPolicy".into(),
                metadata: meta(),
                spec: NetworkPolicySpec::default()
            })
            .kind(),
            "NetworkPolicy"
        );
        assert_eq!(
            Resource::Node(Node {
                api_version: "v1".into(),
                kind: "Node".into(),
                metadata: cluster_meta(),
                spec: NodeSpec::default(),
                status: NodeStatus::default()
            })
            .kind(),
            "Node"
        );
        assert_eq!(
            Resource::Role(Role {
                api_version: "rbac.authorization.k8s.io/v1".into(),
                kind: "Role".into(),
                metadata: meta(),
                rules: vec![]
            })
            .kind(),
            "Role"
        );
        assert_eq!(
            Resource::ClusterRole(ClusterRole {
                api_version: "rbac.authorization.k8s.io/v1".into(),
                kind: "ClusterRole".into(),
                metadata: cluster_meta(),
                rules: vec![],
                aggregation_rule: None
            })
            .kind(),
            "ClusterRole"
        );
        assert_eq!(
            Resource::RoleBinding(RoleBinding {
                api_version: "rbac.authorization.k8s.io/v1".into(),
                kind: "RoleBinding".into(),
                metadata: meta(),
                subjects: vec![],
                role_ref: role_ref()
            })
            .kind(),
            "RoleBinding"
        );
        assert_eq!(
            Resource::ClusterRoleBinding(ClusterRoleBinding {
                api_version: "rbac.authorization.k8s.io/v1".into(),
                kind: "ClusterRoleBinding".into(),
                metadata: cluster_meta(),
                subjects: vec![],
                role_ref: role_ref()
            })
            .kind(),
            "ClusterRoleBinding"
        );
    }
}

// ── Extended resource field tests ─────────────────────────────────────────────
// upstream: kubernetes/kubernetes pkg/apis/core/types.go

#[cfg(test)]
mod tests_fields {
    use super::*;
    use std::collections::HashMap;

    const TENANT: &str = "tenant-fields";

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectMeta
    #[test]
    fn test_objectmeta_labels() {
        let mut m = ObjectMeta::new("obj", TENANT);
        m.labels.insert("app".into(), "nginx".into());
        m.labels.insert("tenant".into(), TENANT.into());
        assert_eq!(m.labels["app"], "nginx");
        assert_eq!(m.labels["tenant"], TENANT);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectMeta
    #[test]
    fn test_objectmeta_annotations() {
        let mut m = ObjectMeta::new("obj", TENANT);
        m.annotations
            .insert("deployment.kubernetes.io/revision".into(), "3".into());
        assert_eq!(m.annotations.len(), 1);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectMeta
    #[test]
    fn test_objectmeta_owner_references() {
        let mut m = ObjectMeta::new("rs-abc", TENANT);
        m.owner_references.push(OwnerReference {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            name: "web".into(),
            uid: uuid::Uuid::new_v4(),
        });
        assert_eq!(m.owner_references.len(), 1);
        assert_eq!(m.owner_references[0].kind, "Deployment");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectMeta
    #[test]
    fn test_objectmeta_finalizers() {
        let mut m = ObjectMeta::new("obj", TENANT);
        m.finalizers.push("kubernetes.io/pvc-protection".into());
        m.finalizers.push("custom.io/finalizer".into());
        assert_eq!(m.finalizers.len(), 2);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectMeta
    #[test]
    fn test_objectmeta_deletion_timestamp_none_by_default() {
        let m = ObjectMeta::new("obj", TENANT);
        assert!(m.deletion_timestamp.is_none());
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectMeta
    #[test]
    fn test_objectmeta_has_no_resource_version_before_it_is_stored() {
        let m = ObjectMeta::new("obj", TENANT);
        assert_eq!(m.resource_version, 0);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PodSpec
    #[test]
    fn test_pod_spec_default_restart_policy() {
        let spec = PodSpec::default();
        assert_eq!(spec.restart_policy, "Always");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PodSpec
    #[test]
    fn test_pod_spec_containers() {
        let spec = PodSpec {
            containers: vec![ContainerDef {
                name: "main".into(),
                image: "nginx:1.25".into(),
                command: vec!["/bin/sh".into()],
                args: vec!["-c".into(), "echo hello".into()],
                env: vec![],
                ports: vec![ContainerPort {
                    name: Some("http".into()),
                    container_port: 80,
                    protocol: "TCP".into(),
                }],
                resources: ResourceRequirements::default(),
                volume_mounts: vec![],
                liveness_probe: None,
                readiness_probe: None,
                image_pull_policy: "IfNotPresent".into(),
            }],
            ..PodSpec::default()
        };
        assert_eq!(spec.containers.len(), 1);
        assert_eq!(spec.containers[0].image, "nginx:1.25");
        assert_eq!(spec.containers[0].ports[0].container_port, 80);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PodSpec
    #[test]
    fn test_pod_spec_init_containers() {
        let spec = PodSpec {
            init_containers: vec![ContainerDef {
                name: "init".into(),
                image: "busybox".into(),
                command: vec!["sh".into()],
                args: vec!["-c".into(), "echo init".into()],
                env: vec![],
                ports: vec![],
                resources: ResourceRequirements::default(),
                volume_mounts: vec![],
                liveness_probe: None,
                readiness_probe: None,
                image_pull_policy: "Always".into(),
            }],
            ..PodSpec::default()
        };
        assert_eq!(spec.init_containers.len(), 1);
        assert_eq!(spec.init_containers[0].name, "init");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::EnvVar
    #[test]
    fn test_env_var_literal() {
        let env = EnvVar {
            name: "DATABASE_URL".into(),
            value: Some("postgres://localhost/db".into()),
            value_from: None,
        };
        assert_eq!(env.value.as_deref(), Some("postgres://localhost/db"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::EnvVar
    #[test]
    fn test_env_var_from_secret() {
        let env = EnvVar {
            name: "PASSWORD".into(),
            value: None,
            value_from: Some(EnvVarSource {
                config_map_key_ref: None,
                secret_key_ref: Some(KeyRef {
                    name: "db-secret".into(),
                    key: "password".into(),
                }),
            }),
        };
        let vf = env.value_from.unwrap();
        assert_eq!(vf.secret_key_ref.as_ref().unwrap().name, "db-secret");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::EnvVar
    #[test]
    fn test_env_var_from_configmap() {
        let env = EnvVar {
            name: "CONFIG_VAL".into(),
            value: None,
            value_from: Some(EnvVarSource {
                config_map_key_ref: Some(KeyRef {
                    name: "app-config".into(),
                    key: "setting".into(),
                }),
                secret_key_ref: None,
            }),
        };
        let vf = env.value_from.unwrap();
        assert_eq!(vf.config_map_key_ref.as_ref().unwrap().key, "setting");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ResourceRequirements
    #[test]
    fn test_resource_requirements() {
        let mut rr = ResourceRequirements::default();
        rr.requests.insert("cpu".into(), "100m".into());
        rr.requests.insert("memory".into(), "128Mi".into());
        rr.limits.insert("cpu".into(), "500m".into());
        rr.limits.insert("memory".into(), "256Mi".into());
        assert_eq!(rr.requests["cpu"], "100m");
        assert_eq!(rr.limits["memory"], "256Mi");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Volume
    #[test]
    fn test_volume_configmap_source() {
        let vol = Volume {
            name: "config-vol".into(),
            config_map: Some(ConfigMapVolumeSource {
                name: "app-config".into(),
            }),
            secret: None,
            empty_dir: None,
            host_path: None,
            persistent_volume_claim: None,
        };
        assert_eq!(vol.config_map.as_ref().unwrap().name, "app-config");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Volume
    #[test]
    fn test_volume_secret_source() {
        let vol = Volume {
            name: "secret-vol".into(),
            config_map: None,
            secret: Some(SecretVolumeSource {
                secret_name: "tls-certs".into(),
            }),
            empty_dir: None,
            host_path: None,
            persistent_volume_claim: None,
        };
        assert_eq!(vol.secret.as_ref().unwrap().secret_name, "tls-certs");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Volume
    #[test]
    fn test_volume_empty_dir() {
        let vol = Volume {
            name: "cache".into(),
            config_map: None,
            secret: None,
            empty_dir: Some(EmptyDirVolumeSource {
                medium: Some("Memory".into()),
            }),
            host_path: None,
            persistent_volume_claim: None,
        };
        assert_eq!(
            vol.empty_dir.as_ref().unwrap().medium.as_deref(),
            Some("Memory")
        );
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Volume
    #[test]
    fn test_volume_pvc_source() {
        let vol = Volume {
            name: "data".into(),
            config_map: None,
            secret: None,
            empty_dir: None,
            host_path: None,
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: "data-pvc".into(),
                read_only: false,
            }),
        };
        assert_eq!(
            vol.persistent_volume_claim.as_ref().unwrap().claim_name,
            "data-pvc"
        );
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Toleration
    #[test]
    fn test_toleration() {
        let tol = Toleration {
            key: Some("node.kubernetes.io/not-ready".into()),
            operator: "Exists".into(),
            value: None,
            effect: Some("NoExecute".into()),
        };
        assert_eq!(tol.operator, "Exists");
        assert_eq!(tol.effect.as_deref(), Some("NoExecute"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::DeploymentSpec
    #[test]
    fn test_deployment_spec_default_replicas() {
        let spec = DeploymentSpec::default();
        assert_eq!(spec.replicas, 1);
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::DeploymentStrategy
    #[test]
    fn test_deployment_strategy_rolling_update() {
        let spec = DeploymentSpec {
            strategy: DeploymentStrategy {
                strategy_type: "RollingUpdate".into(),
                rolling_update: Some(RollingUpdateDeployment {
                    max_unavailable: "25%".into(),
                    max_surge: "25%".into(),
                }),
            },
            ..DeploymentSpec::default()
        };
        assert_eq!(spec.strategy.strategy_type, "RollingUpdate");
        let ru = spec.strategy.rolling_update.unwrap();
        assert_eq!(ru.max_unavailable, "25%");
        assert_eq!(ru.max_surge, "25%");
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::DeploymentStrategy
    #[test]
    fn test_deployment_strategy_recreate() {
        let spec = DeploymentSpec {
            strategy: DeploymentStrategy {
                strategy_type: "Recreate".into(),
                rolling_update: None,
            },
            ..DeploymentSpec::default()
        };
        assert_eq!(spec.strategy.strategy_type, "Recreate");
        assert!(spec.strategy.rolling_update.is_none());
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::DeploymentStatus
    #[test]
    fn test_deployment_status_defaults() {
        let status = DeploymentStatus::default();
        assert_eq!(status.replicas, 0);
        assert_eq!(status.ready_replicas, 0);
        assert!(status.conditions.is_empty());
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ServiceSpec
    #[test]
    fn test_service_spec_clusterip() {
        let spec = ServiceSpec {
            service_type: "ClusterIP".into(),
            selector: HashMap::from([("app".into(), "web".into())]),
            ports: vec![ServicePort {
                name: Some("http".into()),
                port: 80,
                target_port: 8080,
                protocol: "TCP".into(),
            }],
            cluster_ip: Some("10.96.100.1".into()),
        };
        assert_eq!(spec.service_type, "ClusterIP");
        assert_eq!(spec.ports[0].port, 80);
        assert_eq!(spec.cluster_ip.as_deref(), Some("10.96.100.1"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ServiceSpec
    #[test]
    fn test_service_spec_nodeport() {
        let spec = ServiceSpec {
            service_type: "NodePort".into(),
            selector: HashMap::new(),
            ports: vec![ServicePort {
                name: None,
                port: 80,
                target_port: 8080,
                protocol: "TCP".into(),
            }],
            cluster_ip: None,
        };
        assert_eq!(spec.service_type, "NodePort");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ServiceSpec
    #[test]
    fn test_service_multi_port() {
        let spec = ServiceSpec {
            service_type: "ClusterIP".into(),
            selector: HashMap::new(),
            ports: vec![
                ServicePort {
                    name: Some("http".into()),
                    port: 80,
                    target_port: 8080,
                    protocol: "TCP".into(),
                },
                ServicePort {
                    name: Some("https".into()),
                    port: 443,
                    target_port: 8443,
                    protocol: "TCP".into(),
                },
            ],
            cluster_ip: None,
        };
        assert_eq!(spec.ports.len(), 2);
        assert_eq!(spec.ports[1].port, 443);
    }

    // upstream: kubernetes/kubernetes pkg/apis/networking/types.go::NetworkPolicySpec
    #[test]
    fn test_networkpolicy_ingress_rule() {
        let spec = NetworkPolicySpec {
            pod_selector: LabelSelector::default(),
            ingress: vec![NetworkPolicyIngressRule {
                from: vec![NetworkPolicyPeer {
                    pod_selector: Some(LabelSelector {
                        match_labels: HashMap::from([("app".into(), "frontend".into())]),
                        match_expressions: vec![],
                    }),
                    namespace_selector: None,
                    ip_block: None,
                }],
                ports: vec![NetworkPolicyPort {
                    port: Some(8080),
                    protocol: Some("TCP".into()),
                }],
            }],
            egress: vec![],
            policy_types: vec!["Ingress".into()],
        };
        assert_eq!(spec.ingress.len(), 1);
        assert_eq!(spec.ingress[0].ports[0].port, Some(8080));
    }

    // upstream: kubernetes/kubernetes pkg/apis/networking/types.go::NetworkPolicySpec
    #[test]
    fn test_networkpolicy_egress_rule() {
        let spec = NetworkPolicySpec {
            pod_selector: LabelSelector::default(),
            ingress: vec![],
            egress: vec![NetworkPolicyEgressRule {
                to: vec![],
                ports: vec![NetworkPolicyPort {
                    port: Some(5432),
                    protocol: Some("TCP".into()),
                }],
            }],
            policy_types: vec!["Egress".into()],
        };
        assert_eq!(spec.egress.len(), 1);
        assert_eq!(spec.egress[0].ports[0].port, Some(5432));
    }

    // upstream: kubernetes/kubernetes pkg/apis/networking/types.go::NetworkPolicySpec
    #[test]
    fn test_networkpolicy_ipblock() {
        let spec = NetworkPolicySpec {
            pod_selector: LabelSelector::default(),
            ingress: vec![NetworkPolicyIngressRule {
                from: vec![NetworkPolicyPeer {
                    pod_selector: None,
                    namespace_selector: None,
                    ip_block: Some(IPBlock {
                        cidr: "192.168.0.0/16".into(),
                        except: vec!["192.168.1.0/24".into()],
                    }),
                }],
                ports: vec![],
            }],
            egress: vec![],
            policy_types: vec!["Ingress".into()],
        };
        let block = spec.ingress[0].from[0].ip_block.as_ref().unwrap();
        assert_eq!(block.cidr, "192.168.0.0/16");
        assert_eq!(block.except.len(), 1);
    }

    // upstream: kubernetes/kubernetes pkg/apis/rbac/types.go::PolicyRule
    #[test]
    fn test_policy_rule_pods_get_list() {
        let rule = PolicyRule {
            api_groups: vec!["".into()],
            resources: vec!["pods".into()],
            verbs: vec!["get".into(), "list".into(), "watch".into()],
            resource_names: vec![],
            non_resource_urls: vec![],
        };
        assert!(rule.verbs.contains(&"get".to_string()));
        assert!(rule.verbs.contains(&"list".to_string()));
        assert_eq!(rule.api_groups[0], "");
    }

    // upstream: kubernetes/kubernetes pkg/apis/rbac/types.go::PolicyRule
    #[test]
    fn test_policy_rule_all_verbs() {
        let rule = PolicyRule {
            api_groups: vec!["apps".into()],
            resources: vec!["deployments".into()],
            verbs: vec![
                "get".into(),
                "list".into(),
                "watch".into(),
                "create".into(),
                "update".into(),
                "patch".into(),
                "delete".into(),
            ],
            resource_names: vec![],
            non_resource_urls: vec![],
        };
        assert_eq!(rule.verbs.len(), 7);
        assert_eq!(rule.api_groups[0], "apps");
    }

    // upstream: kubernetes/kubernetes pkg/apis/rbac/types.go::Subject
    #[test]
    fn test_subject_user() {
        let s = Subject {
            kind: "User".into(),
            name: "alice".into(),
            namespace: None,
            api_group: Some("rbac.authorization.k8s.io".into()),
        };
        assert_eq!(s.kind, "User");
        assert_eq!(s.name, "alice");
    }

    // upstream: kubernetes/kubernetes pkg/apis/rbac/types.go::Subject
    #[test]
    fn test_subject_service_account() {
        let s = Subject {
            kind: "ServiceAccount".into(),
            name: "default".into(),
            namespace: Some(TENANT.into()),
            api_group: None,
        };
        assert_eq!(s.kind, "ServiceAccount");
        assert_eq!(s.namespace.as_deref(), Some(TENANT));
    }

    // upstream: kubernetes/kubernetes pkg/apis/rbac/types.go::AggregationRule
    #[test]
    fn test_aggregation_rule() {
        let ar = AggregationRule {
            cluster_role_selectors: vec![LabelSelector {
                match_labels: HashMap::from([(
                    "rbac.authorization.k8s.io/aggregate-to-admin".into(),
                    "true".into(),
                )]),
                match_expressions: vec![],
            }],
        };
        assert_eq!(ar.cluster_role_selectors.len(), 1);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PersistentVolumeSpec
    #[test]
    fn test_pv_spec_capacity() {
        let mut spec = PersistentVolumeSpec::default();
        spec.capacity.insert("storage".into(), "10Gi".into());
        spec.storage_class_name = Some("standard".into());
        assert_eq!(spec.capacity["storage"], "10Gi");
        assert_eq!(spec.reclaim_policy, "Retain");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PersistentVolumeClaimSpec
    #[test]
    fn test_pvc_spec_access_modes() {
        let spec = PersistentVolumeClaimSpec {
            access_modes: vec!["ReadWriteMany".into()],
            resources: ResourceRequirements {
                requests: HashMap::from([("storage".into(), "5Gi".into())]),
                limits: HashMap::new(),
            },
            storage_class_name: Some("fast".into()),
            volume_name: None,
            volume_mode: Some("Filesystem".into()),
        };
        assert_eq!(spec.access_modes[0], "ReadWriteMany");
        assert_eq!(spec.resources.requests["storage"], "5Gi");
        assert_eq!(spec.storage_class_name.as_deref(), Some("fast"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::NodeSpec
    #[test]
    fn test_node_spec_taint() {
        let spec = NodeSpec {
            pod_cidr: Some("10.0.1.0/24".into()),
            provider_id: Some("aws:///us-east-1a/i-abc123".into()),
            unschedulable: false,
            taints: vec![Taint {
                key: "node-role.kubernetes.io/master".into(),
                value: None,
                effect: "NoSchedule".into(),
            }],
        };
        assert_eq!(spec.taints.len(), 1);
        assert_eq!(spec.taints[0].effect, "NoSchedule");
        assert_eq!(spec.pod_cidr.as_deref(), Some("10.0.1.0/24"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::NodeStatus
    #[test]
    fn test_node_status_conditions() {
        let mut status = NodeStatus::default();
        status.conditions.push(NodeCondition {
            condition_type: "Ready".into(),
            status: "True".into(),
            last_transition_time: chrono::Utc::now(),
            reason: Some("KubeletReady".into()),
            message: Some("kubelet is posting ready status".into()),
        });
        status.capacity.insert("cpu".into(), "4".into());
        status.capacity.insert("memory".into(), "16Gi".into());
        assert_eq!(status.conditions.len(), 1);
        assert_eq!(status.conditions[0].condition_type, "Ready");
        assert_eq!(status.capacity["cpu"], "4");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::LimitRangeItem
    #[test]
    fn test_limit_range_item() {
        let item = LimitRangeItem {
            limit_type: "Container".into(),
            max: HashMap::from([("cpu".into(), "2".into()), ("memory".into(), "1Gi".into())]),
            min: HashMap::from([
                ("cpu".into(), "100m".into()),
                ("memory".into(), "64Mi".into()),
            ]),
            default: HashMap::from([("cpu".into(), "500m".into())]),
            default_request: HashMap::from([("cpu".into(), "100m".into())]),
        };
        assert_eq!(item.limit_type, "Container");
        assert_eq!(item.max["cpu"], "2");
        assert_eq!(item.min["memory"], "64Mi");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ResourceQuotaSpec
    #[test]
    fn test_resource_quota_spec() {
        let mut spec = ResourceQuotaSpec::default();
        spec.hard.insert("pods".into(), "10".into());
        spec.hard.insert("services".into(), "5".into());
        spec.hard.insert("requests.cpu".into(), "4".into());
        spec.hard.insert("requests.memory".into(), "8Gi".into());
        assert_eq!(spec.hard.len(), 4);
        assert_eq!(spec.hard["pods"], "10");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::EndpointSubset
    #[test]
    fn test_endpoints_with_subsets() {
        let ep = Endpoints {
            api_version: "v1".into(),
            kind: "Endpoints".into(),
            metadata: ObjectMeta::new("my-svc", TENANT),
            subsets: vec![EndpointSubset {
                addresses: vec![
                    EndpointAddress {
                        ip: "10.0.1.5".into(),
                        hostname: Some("pod-a".into()),
                        target_ref: None,
                    },
                    EndpointAddress {
                        ip: "10.0.1.6".into(),
                        hostname: Some("pod-b".into()),
                        target_ref: None,
                    },
                ],
                not_ready_addresses: vec![],
                ports: vec![EndpointPort {
                    name: Some("http".into()),
                    port: 8080,
                    protocol: "TCP".into(),
                }],
            }],
        };
        assert_eq!(ep.subsets[0].addresses.len(), 2);
        assert_eq!(ep.subsets[0].ports[0].port, 8080);
    }

    // upstream: kubernetes/kubernetes pkg/apis/batch/types.go::JobSpec
    #[test]
    fn test_job_spec_completions_parallelism() {
        let spec = JobSpec {
            completions: Some(5),
            parallelism: Some(2),
            backoff_limit: Some(3),
            active_deadline_seconds: Some(3600),
            template: PodTemplateSpec::default(),
        };
        assert_eq!(spec.completions, Some(5));
        assert_eq!(spec.parallelism, Some(2));
        assert_eq!(spec.active_deadline_seconds, Some(3600));
    }

    // upstream: kubernetes/kubernetes pkg/apis/batch/types.go::CronJobSpec
    #[test]
    fn test_cronjob_spec_schedule() {
        let spec = CronJobSpec {
            schedule: "*/5 * * * *".into(),
            concurrency_policy: "Forbid".into(),
            suspend: true,
            successful_jobs_history_limit: Some(5),
            failed_jobs_history_limit: Some(3),
            job_template: JobTemplateSpec::default(),
        };
        assert_eq!(spec.schedule, "*/5 * * * *");
        assert_eq!(spec.concurrency_policy, "Forbid");
        assert!(spec.suspend);
    }

    // upstream: kubernetes/kubernetes pkg/apis/networking/types.go::IngressSpec
    #[test]
    fn test_ingress_spec_rules() {
        let spec = IngressSpec {
            ingress_class_name: Some("nginx".into()),
            rules: vec![IngressRule {
                host: Some("example.com".into()),
                http: Some(HTTPIngressRuleValue {
                    paths: vec![HTTPIngressPath {
                        path: "/".into(),
                        path_type: "Prefix".into(),
                        backend: IngressBackend {
                            service: IngressServiceBackend {
                                name: "web".into(),
                                port: ServiceBackendPort {
                                    number: 80,
                                    name: None,
                                },
                            },
                        },
                    }],
                }),
            }],
            tls: vec![IngressTLS {
                hosts: vec!["example.com".into()],
                secret_name: Some("tls-cert".into()),
            }],
            default_backend: None,
        };
        assert_eq!(spec.rules[0].host.as_deref(), Some("example.com"));
        assert_eq!(
            spec.rules[0].http.as_ref().unwrap().paths[0].path_type,
            "Prefix"
        );
        assert_eq!(spec.tls[0].secret_name.as_deref(), Some("tls-cert"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Probe
    #[test]
    fn test_liveness_probe_http() {
        let probe = Probe {
            http_get: Some(HttpGetAction {
                path: "/healthz".into(),
                port: 8080,
            }),
            exec: None,
            tcp_socket: None,
            initial_delay_seconds: 10,
            period_seconds: 30,
            timeout_seconds: 5,
            failure_threshold: 3,
        };
        assert_eq!(probe.http_get.as_ref().unwrap().path, "/healthz");
        assert_eq!(probe.initial_delay_seconds, 10);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Probe
    #[test]
    fn test_readiness_probe_exec() {
        let probe = Probe {
            http_get: None,
            exec: Some(ExecAction {
                command: vec!["cat".into(), "/tmp/ready".into()],
            }),
            tcp_socket: None,
            initial_delay_seconds: 5,
            period_seconds: 10,
            timeout_seconds: 3,
            failure_threshold: 3,
        };
        let cmd = probe.exec.unwrap().command;
        assert_eq!(cmd[0], "cat");
        assert_eq!(cmd[1], "/tmp/ready");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::Probe
    #[test]
    fn test_liveness_probe_tcp_socket() {
        let probe = Probe {
            http_get: None,
            exec: None,
            tcp_socket: Some(TcpSocketAction { port: 5432 }),
            initial_delay_seconds: 15,
            period_seconds: 20,
            timeout_seconds: 5,
            failure_threshold: 6,
        };
        assert_eq!(probe.tcp_socket.unwrap().port, 5432);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::LabelSelector
    #[test]
    fn test_label_selector_match_labels() {
        let sel = LabelSelector {
            match_labels: HashMap::from([
                ("app".into(), "web".into()),
                ("tier".into(), "frontend".into()),
            ]),
            match_expressions: vec![],
        };
        assert_eq!(sel.match_labels.len(), 2);
        assert_eq!(sel.match_labels["tier"], "frontend");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::LabelSelector
    #[test]
    fn test_label_selector_match_expressions_in() {
        let sel = LabelSelector {
            match_labels: HashMap::new(),
            match_expressions: vec![LabelSelectorRequirement {
                key: "env".into(),
                operator: "In".into(),
                values: vec!["production".into(), "staging".into()],
            }],
        };
        assert_eq!(sel.match_expressions[0].operator, "In");
        assert_eq!(sel.match_expressions[0].values.len(), 2);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::LabelSelector
    #[test]
    fn test_label_selector_match_expressions_not_in() {
        let sel = LabelSelector {
            match_labels: HashMap::new(),
            match_expressions: vec![LabelSelectorRequirement {
                key: "tier".into(),
                operator: "NotIn".into(),
                values: vec!["backend".into()],
            }],
        };
        assert_eq!(sel.match_expressions[0].operator, "NotIn");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectReference
    #[test]
    fn test_object_reference_default() {
        let r = ObjectReference::default();
        assert!(r.kind.is_empty());
        assert!(r.name.is_empty());
        assert!(r.uid.is_none());
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ObjectReference
    #[test]
    fn test_object_reference_fields() {
        let r = ObjectReference {
            kind: "Pod".into(),
            name: "my-pod".into(),
            namespace: TENANT.into(),
            api_version: Some("v1".into()),
            uid: Some(uuid::Uuid::new_v4()),
        };
        assert_eq!(r.kind, "Pod");
        assert_eq!(r.namespace, TENANT);
        assert!(r.uid.is_some());
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PodCondition
    #[test]
    fn test_pod_condition() {
        let cond = PodCondition {
            condition_type: "Ready".into(),
            status: "True".into(),
            last_transition_time: chrono::Utc::now(),
            reason: Some("PodReady".into()),
            message: Some("all containers running".into()),
        };
        assert_eq!(cond.condition_type, "Ready");
        assert_eq!(cond.status, "True");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PodStatus
    #[test]
    fn test_pod_status_fields() {
        let mut status = PodStatus::default();
        status.phase = "Running".into();
        status.pod_ip = Some("10.0.1.5".into());
        status.host_ip = Some("192.168.1.1".into());
        assert_eq!(status.phase, "Running");
        assert_eq!(status.pod_ip.as_deref(), Some("10.0.1.5"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ContainerStatus
    #[test]
    fn test_container_status() {
        let cs = ContainerStatus {
            name: "web".into(),
            ready: true,
            restart_count: 0,
            image: "nginx:1.25".into(),
            started: true,
        };
        assert!(cs.ready);
        assert_eq!(cs.restart_count, 0);
        assert_eq!(cs.image, "nginx:1.25");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::NamespaceStatus
    #[test]
    fn test_namespace_status_active() {
        let status = NamespaceStatus {
            phase: "Active".into(),
        };
        assert_eq!(status.phase, "Active");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::NamespaceStatus
    #[test]
    fn test_namespace_status_terminating() {
        let status = NamespaceStatus {
            phase: "Terminating".into(),
        };
        assert_eq!(status.phase, "Terminating");
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::StatefulSetSpec
    #[test]
    fn test_statefulset_spec_service_name() {
        let spec = StatefulSetSpec {
            replicas: 3,
            service_name: "my-svc".into(),
            ..StatefulSetSpec::default()
        };
        assert_eq!(spec.replicas, 3);
        assert_eq!(spec.service_name, "my-svc");
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::DaemonSetUpdateStrategy
    #[test]
    fn test_daemonset_update_strategy() {
        let spec = DaemonSetSpec {
            update_strategy: DaemonSetUpdateStrategy {
                update_strategy_type: "OnDelete".into(),
            },
            ..DaemonSetSpec::default()
        };
        assert_eq!(spec.update_strategy.update_strategy_type, "OnDelete");
    }

    // upstream: kubernetes/kubernetes pkg/apis/apps/types.go::ReplicaSetStatus
    #[test]
    fn test_replicaset_status() {
        let mut status = ReplicaSetStatus::default();
        status.replicas = 3;
        status.ready_replicas = 2;
        status.available_replicas = 2;
        assert_eq!(status.replicas, 3);
        assert_eq!(status.ready_replicas, 2);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::KubeEvent
    #[test]
    fn test_event_source() {
        let src = EventSource {
            component: "kubelet".into(),
            host: Some("node1".into()),
        };
        assert_eq!(src.component, "kubelet");
        assert_eq!(src.host.as_deref(), Some("node1"));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::ServiceAccount
    #[test]
    fn test_serviceaccount_image_pull_secrets() {
        let sa = ServiceAccount {
            api_version: "v1".into(),
            kind: "ServiceAccount".into(),
            metadata: ObjectMeta::new("default", TENANT),
            secrets: vec![],
            image_pull_secrets: vec![LocalObjectReference {
                name: "registry-creds".into(),
            }],
            automount_service_account_token: Some(true),
        };
        assert_eq!(sa.image_pull_secrets.len(), 1);
        assert_eq!(sa.image_pull_secrets[0].name, "registry-creds");
        assert_eq!(sa.automount_service_account_token, Some(true));
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::StorageClass
    #[test]
    fn test_storageclass_fields() {
        let sc = StorageClass {
            api_version: "storage.k8s.io/v1".into(),
            kind: "StorageClass".into(),
            metadata: ObjectMeta::new("premium", ""),
            provisioner: "ebs.csi.aws.com".into(),
            parameters: HashMap::from([
                ("type".into(), "gp3".into()),
                ("iopsPerGB".into(), "50".into()),
            ]),
            reclaim_policy: Some("Delete".into()),
            volume_binding_mode: Some("WaitForFirstConsumer".into()),
            allow_volume_expansion: true,
        };
        assert_eq!(sc.provisioner, "ebs.csi.aws.com");
        assert_eq!(sc.parameters["type"], "gp3");
        assert!(sc.allow_volume_expansion);
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PersistentVolumeStatus
    #[test]
    fn test_pv_status_phases() {
        let avail = PersistentVolumeStatus::default();
        assert_eq!(avail.phase, "Available");

        let bound = PersistentVolumeStatus {
            phase: "Bound".into(),
            reason: None,
            message: None,
        };
        assert_eq!(bound.phase, "Bound");

        let released = PersistentVolumeStatus {
            phase: "Released".into(),
            reason: Some("CrashLoopEvict".into()),
            message: None,
        };
        assert_eq!(released.phase, "Released");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::PersistentVolumeClaimStatus
    #[test]
    fn test_pvc_status_phases() {
        let pending = PersistentVolumeClaimStatus::default();
        assert_eq!(pending.phase, "Pending");

        let bound = PersistentVolumeClaimStatus {
            phase: "Bound".into(),
            access_modes: vec!["ReadWriteOnce".into()],
            capacity: HashMap::new(),
        };
        assert_eq!(bound.phase, "Bound");
    }

    // upstream: kubernetes/kubernetes pkg/apis/core/types.go::NodeSystemInfo
    #[test]
    fn test_node_system_info() {
        let mut info = NodeSystemInfo::default();
        info.kernel_version = "5.15.0".into();
        info.architecture = "amd64".into();
        info.operating_system = "linux".into();
        info.container_runtime_version = "containerd://1.6.20".into();
        info.kubelet_version = "v1.29.0".into();
        assert_eq!(info.architecture, "amd64");
        assert_eq!(info.operating_system, "linux");
    }
}
