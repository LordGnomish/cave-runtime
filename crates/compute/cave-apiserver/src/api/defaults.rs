// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What an object says when its writer has left something out.
//!
//! Follows kubernetes/kubernetes v1.34.0, `pkg/apis/{core,apps,batch,
//! discovery,networking,rbac,storage}/v1/defaults.go` (Apache-2.0).

use super::json::{at, default, entries, fields, fields_at, items, set, text, Fields};
use super::kinds::{Kind, RBAC};
use super::quantity::Quantity;
use super::schema::{root, Node, Type};
use serde_json::{json, Map, Value};

/// Counts the changes of the template of a daemon set.
pub const TEMPLATE_GENERATION: &str = "deprecated.daemonset.template.generation";

/// Fills in the defaults of a decoded object. Doing it twice changes nothing.
pub fn set_defaults(object: &mut Value, kind: &Kind) {
    walk(object, &root(kind.object));
    match kind.kind {
        "Pod" => pod(object),
        "Service" => service(object),
        "Secret" => {
            default(fields(object), "type", "Opaque");
            // Text is only taken, never given back.
            if let Some(Value::Object(sent)) = fields(object).remove("stringData") {
                let data = fields_at(object, &["data"]);
                for (key, text) in sent {
                    let text = text.as_str().unwrap_or_default().as_bytes();
                    data.insert(key, super::base64::encode(text).into());
                }
            }
        }
        "Namespace" => {
            let name = text(object, &["metadata", "name"]).to_string();
            if !name.is_empty() {
                let labels = fields_at(object, &["metadata", "labels"]);
                labels.insert("kubernetes.io/metadata.name".into(), name.into());
            }
            default(fields_at(object, &["status"]), "phase", "Active");
        }
        "Node" => {
            if let Some(capacity) = at(object, &["status", "capacity"]).cloned() {
                default(fields_at(object, &["status"]), "allocatable", capacity);
            }
            first_of_list(
                fields_at(object, &["spec"]),
                "podCIDR",
                "podCIDRs",
                &|cidr| cidr,
            );
        }
        "PersistentVolume" => {
            let spec = fields_at(object, &["spec"]);
            default(spec, "persistentVolumeReclaimPolicy", "Retain");
            default(spec, "volumeMode", "Filesystem");
            default(fields_at(object, &["status"]), "phase", "Pending");
        }
        "PersistentVolumeClaim" => claim(fields(object)),
        "LimitRange" => {
            for item in items_mut(object, &["spec", "limits"]) {
                limit_range_item(item);
            }
        }
        "Deployment" => {
            let spec = fields_at(object, &["spec"]);
            default(spec, "replicas", 1);
            default(spec, "revisionHistoryLimit", 10);
            default(spec, "progressDeadlineSeconds", 600);
            rolling_update(
                object,
                "strategy",
                &[("maxUnavailable", json!("25%")), ("maxSurge", json!("25%"))],
            );
        }
        "DaemonSet" => {
            default(fields_at(object, &["spec"]), "revisionHistoryLimit", 10);
            default(
                fields_at(object, &["metadata", "annotations"]),
                TEMPLATE_GENERATION,
                "1",
            );
            rolling_update(
                object,
                "updateStrategy",
                &[("maxUnavailable", json!(1)), ("maxSurge", json!(0))],
            );
        }
        "ReplicaSet" => default(fields_at(object, &["spec"]), "replicas", 1),
        "ReplicationController" => {
            default(fields_at(object, &["spec"]), "replicas", 1);
            let labels = at(object, &["spec", "template", "metadata", "labels"]).cloned();
            for path in [&["spec", "selector"], &["metadata", "labels"]] {
                if entries(object, path).next().is_none() {
                    if let Some(labels) = &labels {
                        set(object, path, Some(labels.clone()));
                    }
                }
            }
        }
        "StatefulSet" => stateful_set(object),
        "Job" => job(object),
        "CronJob" => {
            let spec = fields_at(object, &["spec"]);
            default(spec, "concurrencyPolicy", "Allow");
            default(spec, "suspend", false);
            default(spec, "successfulJobsHistoryLimit", 3);
            default(spec, "failedJobsHistoryLimit", 1);
        }
        "NetworkPolicy" => {
            let spec = fields_at(object, &["spec"]);
            let full = |value: Option<&Value>| {
                value
                    .and_then(Value::as_array)
                    .is_some_and(|l| !l.is_empty())
            };
            if !full(spec.get("policyTypes")) {
                let mut types = vec!["Ingress"];
                if full(spec.get("egress")) {
                    types.push("Egress");
                }
                spec.insert("policyTypes".into(), types.into());
            }
        }
        "StorageClass" => {
            default(fields(object), "reclaimPolicy", "Delete");
            default(fields(object), "volumeBindingMode", "Immediate");
        }
        "RoleBinding" | "ClusterRoleBinding" => {
            default(fields_at(object, &["roleRef"]), "apiGroup", RBAC);
            for subject in items_mut(object, &["subjects"]) {
                if matches!(text(subject, &["kind"]), "User" | "Group") {
                    default(fields(subject), "apiGroup", RBAC);
                }
            }
        }
        _ => {}
    }
}

fn items_mut<'a>(value: &'a mut Value, path: &[&str]) -> impl Iterator<Item = &'a mut Value> {
    path.iter()
        .try_fold(value, |value, field| value.get_mut(*field))
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

/// Keeps a field and the list that has replaced it the same: the first of the
/// list is the field.
fn first_of_list(value: &mut Fields, one: &str, list: &str, item: &dyn Fn(Value) -> Value) {
    let first = value
        .get(one)
        .filter(|first| !first.is_null() && **first != "")
        .cloned();
    let listed = value
        .get(list)
        .and_then(Value::as_array)
        .is_some_and(|list| !list.is_empty());
    if let (Some(first), false) = (first, listed) {
        value.insert(list.into(), json!([item(first)]));
    }
}

/// The defaults that belong to a type, wherever it is used.
fn walk(value: &mut Value, node: &Node) {
    match (node.kind, value) {
        (Type::Object, value @ Value::Object(_)) => {
            let name = node.object.trim_start_matches("io.k8s.api.");
            before_the_fields(name, fields(value));
            for (field, value) in fields(value) {
                if let Some(node) = node.child(field) {
                    walk(value, node);
                }
            }
        }
        (Type::List, Value::Array(items)) => {
            if let Some(elem) = &node.elem {
                items.iter_mut().for_each(|item| walk(item, elem));
            }
        }
        (Type::Map, Value::Object(entries)) => {
            if let Some(elem) = &node.elem {
                // The amounts of a resource are whole thousandths.
                if elem.kind == Type::Quantity {
                    for amount in entries.values_mut() {
                        if let Some(parsed) = amount.as_str().and_then(|q| Quantity::parse(q).ok())
                        {
                            *amount = parsed.round_up_to_milli().to_string().into();
                        }
                    }
                }
                entries.values_mut().for_each(|value| walk(value, elem));
            }
        }
        _ => {}
    }
}

fn before_the_fields(name: &str, value: &mut Fields) {
    match name {
        "core.v1.PodSpec" => {
            default(value, "dnsPolicy", "ClusterFirst");
            default(value, "restartPolicy", "Always");
            default(value, "securityContext", json!({}));
            default(value, "terminationGracePeriodSeconds", 30);
            default(value, "schedulerName", "default-scheduler");
            // The old name of the field is still written.
            if let Some(account) = value
                .get("serviceAccountName")
                .or(value.get("serviceAccount"))
                .cloned()
            {
                value.insert("serviceAccount".into(), account.clone());
                value.insert("serviceAccountName".into(), account);
            }
        }
        "core.v1.Container" | "core.v1.EphemeralContainer" => {
            let image = value
                .get("image")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let policy = pull_policy(image);
            default(value, "imagePullPolicy", policy);
            default(value, "terminationMessagePath", "/dev/termination-log");
            default(value, "terminationMessagePolicy", "File");
            default(value, "resources", json!({}));
        }
        "core.v1.ContainerPort"
        | "core.v1.ServicePort"
        | "core.v1.EndpointPort"
        | "networking.v1.NetworkPolicyPort" => default(value, "protocol", "TCP"),
        "discovery.v1.EndpointPort" => {
            default(value, "name", "");
            default(value, "protocol", "TCP");
        }
        "core.v1.Probe" => {
            default(value, "timeoutSeconds", 1);
            default(value, "periodSeconds", 10);
            default(value, "successThreshold", 1);
            default(value, "failureThreshold", 3);
            if let Some(Value::Object(grpc)) = value.get_mut("grpc") {
                default(grpc, "service", "");
            }
        }
        "core.v1.HTTPGetAction" => {
            default(value, "path", "/");
            default(value, "scheme", "HTTP");
        }
        "core.v1.ObjectFieldSelector" => default(value, "apiVersion", "v1"),
        "core.v1.Volume" => volume(value),
        "core.v1.SecretVolumeSource"
        | "core.v1.ConfigMapVolumeSource"
        | "core.v1.DownwardAPIVolumeSource"
        | "core.v1.ProjectedVolumeSource" => default(value, "defaultMode", 0o644),
        "core.v1.HostPathVolumeSource" => default(value, "type", ""),
        "core.v1.ServiceAccountTokenProjection" => default(value, "expirationSeconds", 3600),
        "core.v1.PersistentVolumeClaimSpec" => default(value, "volumeMode", "Filesystem"),
        "core.v1.ISCSIVolumeSource" | "core.v1.ISCSIPersistentVolumeSource" => {
            default(value, "iscsiInterface", "default");
        }
        "core.v1.RBDVolumeSource" | "core.v1.RBDPersistentVolumeSource" => {
            default(value, "pool", "rbd");
            default(value, "user", "admin");
            default(value, "keyring", "/etc/ceph/keyring");
        }
        "core.v1.AzureDiskVolumeSource" => {
            default(value, "cachingMode", "ReadWrite");
            default(value, "kind", "Shared");
            default(value, "fsType", "ext4");
            default(value, "readOnly", false);
        }
        "core.v1.ScaleIOVolumeSource" | "core.v1.ScaleIOPersistentVolumeSource" => {
            default(value, "storageMode", "ThinProvisioned");
            default(value, "fsType", "xfs");
        }
        "batch.v1.PodFailurePolicyOnPodConditionsPattern" => default(value, "status", "True"),
        _ => {}
    }
}

/// `Always` for an image that is `latest`, by name or because it has no tag.
fn pull_policy(image: &str) -> &'static str {
    let (name, digest) = image
        .split_once('@')
        .map_or((image, None), |(n, d)| (n, Some(d)));
    let last = name.rsplit('/').next().unwrap_or_default();
    let tag = last.split_once(':').map(|(_, tag)| tag);
    match (tag, digest) {
        (Some("latest"), _) | (None, None) => "Always",
        _ => "IfNotPresent",
    }
}

fn volume(value: &mut Fields) {
    let has_source = value
        .iter()
        .any(|(name, source)| name != "name" && !source.is_null());
    if !has_source {
        value.insert("emptyDir".into(), json!({}));
    }
    if let Some(image) = value.get_mut("image") {
        let policy = pull_policy(text(image, &["reference"]));
        default(fields(image), "pullPolicy", policy);
    }
}

fn requests_from_limits(container: &mut Value) {
    let limits: Vec<_> = entries(container, &["resources", "limits"])
        .map(|(name, amount)| (name.clone(), amount.clone()))
        .collect();
    if limits.is_empty() {
        return;
    }
    let requests = fields_at(container, &["resources", "requests"]);
    for (name, amount) in limits {
        requests.entry(name).or_insert(amount);
    }
}

fn pod(object: &mut Value) {
    if object.get("status").is_some() {
        let status = fields_at(object, &["status"]);
        first_of_list(status, "podIP", "podIPs", &|ip| json!({ "ip": ip }));
        first_of_list(status, "hostIP", "hostIPs", &|ip| json!({ "ip": ip }));
    }
    default(fields_at(object, &["spec"]), "enableServiceLinks", true);
    let host_network = at(object, &["spec", "hostNetwork"]) == Some(&Value::Bool(true));
    for list in ["containers", "initContainers"] {
        for container in items_mut(object, &["spec", list]) {
            requests_from_limits(container);
            if host_network {
                for port in items_mut(container, &["ports"]) {
                    let number = port.get("containerPort").cloned();
                    let unset = port.get("hostPort").is_none_or(|host| *host == 0);
                    if let (true, Some(number)) = (unset, number) {
                        fields(port).insert("hostPort".into(), number);
                    }
                }
            }
        }
    }
    pod_level_resources(object);
}

/// The requests of the whole pod, for a pod that has limits as a whole.
fn pod_level_resources(object: &mut Value) {
    let limits = at(object, &["spec", "resources", "limits"])
        .and_then(Value::as_object)
        .cloned();
    let Some(limits) = limits.filter(|limits| !limits.is_empty()) else {
        return;
    };
    let mut asked: std::collections::BTreeMap<String, Quantity> = std::collections::BTreeMap::new();
    for container in items(object, &["spec", "containers"]) {
        for (name, amount) in entries(container, &["resources", "requests"]) {
            let Some(amount) = amount.as_str().and_then(|q| Quantity::parse(q).ok()) else {
                continue;
            };
            let sum = asked.get(name).map_or(amount, |sum| sum.plus(amount));
            asked.insert(name.clone(), sum);
        }
    }
    let requests = fields_at(object, &["spec", "resources", "requests"]);
    for name in ["cpu", "memory"] {
        if let Some(sum) = asked.get(name) {
            requests
                .entry(name)
                .or_insert_with(|| sum.to_string().into());
        }
    }
    for (name, amount) in limits {
        requests.entry(name).or_insert(amount);
    }
}

fn service(object: &mut Value) {
    let spec = fields_at(object, &["spec"]);
    default(spec, "sessionAffinity", "None");
    default(spec, "type", "ClusterIP");
    if spec["sessionAffinity"] == "None" {
        spec.remove("sessionAffinityConfig");
    } else if spec["sessionAffinity"] == "ClientIP" {
        let mut config = spec.remove("sessionAffinityConfig").unwrap_or(json!({}));
        default(
            fields_at(&mut config, &["clientIP"]),
            "timeoutSeconds",
            10800,
        );
        spec.insert("sessionAffinityConfig".into(), config);
    }
    let kind = spec["type"].as_str().unwrap_or_default().to_string();
    let external = matches!(kind.as_str(), "NodePort" | "LoadBalancer")
        || kind == "ClusterIP"
            && spec
                .get("externalIPs")
                .and_then(Value::as_array)
                .is_some_and(|ips| !ips.is_empty());
    if external {
        default(spec, "externalTrafficPolicy", "Cluster");
    }
    if matches!(kind.as_str(), "ClusterIP" | "NodePort" | "LoadBalancer") {
        default(spec, "internalTrafficPolicy", "Cluster");
    }
    if kind == "LoadBalancer" {
        default(spec, "allocateLoadBalancerNodePorts", true);
    }
    for port in items_mut(object, &["spec", "ports"]) {
        let number = port.get("port").cloned().unwrap_or(Value::Null);
        let target = port.get("targetPort");
        if target.is_none_or(|target| target.is_null() || *target == 0 || *target == "") {
            fields(port).insert("targetPort".into(), number);
        }
    }
    if kind == "LoadBalancer" {
        for ingress in items_mut(object, &["status", "loadBalancer", "ingress"]) {
            if !text(ingress, &["ip"]).is_empty() {
                default(fields(ingress), "ipMode", "VIP");
            }
        }
    }
}

fn claim(object: &mut Fields) {
    let mut status = object.remove("status").unwrap_or(json!({}));
    default(fields(&mut status), "phase", "Pending");
    object.insert("status".into(), status);
}

fn limit_range_item(item: &mut Value) {
    if text(item, &["type"]) != "Container" {
        return;
    }
    let map = |item: &Value, name: &str| -> Map<String, Value> {
        item.get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let mut limits = map(item, "default");
    for (name, amount) in map(item, "max") {
        limits.entry(name).or_insert(amount);
    }
    let mut requests = map(item, "defaultRequest");
    for (name, amount) in limits.clone().into_iter().chain(map(item, "min")) {
        requests.entry(name).or_insert(amount);
    }
    let item = fields(item);
    item.insert("default".into(), limits.into());
    item.insert("defaultRequest".into(), requests.into());
}

fn rolling_update(object: &mut Value, strategy: &str, defaults: &[(&str, Value)]) {
    let strategy = fields_at(object, &["spec", strategy]);
    default(strategy, "type", "RollingUpdate");
    if strategy["type"] == "RollingUpdate" {
        let mut rolling = strategy.remove("rollingUpdate").unwrap_or(json!({}));
        for (name, value) in defaults {
            default(fields(&mut rolling), name, value.clone());
        }
        strategy.insert("rollingUpdate".into(), rolling);
    }
}

fn stateful_set(object: &mut Value) {
    let spec = fields_at(object, &["spec"]);
    default(spec, "podManagementPolicy", "OrderedReady");
    default(spec, "replicas", 1);
    default(spec, "revisionHistoryLimit", 10);
    let mut retention = spec
        .remove("persistentVolumeClaimRetentionPolicy")
        .unwrap_or(json!({}));
    default(fields(&mut retention), "whenDeleted", "Retain");
    default(fields(&mut retention), "whenScaled", "Retain");
    spec.insert("persistentVolumeClaimRetentionPolicy".into(), retention);

    let strategy = fields_at(object, &["spec", "updateStrategy"]);
    if strategy
        .get("type")
        .is_none_or(|kind| kind.is_null() || *kind == "")
    {
        strategy.insert("type".into(), "RollingUpdate".into());
        default(strategy, "rollingUpdate", json!({}));
    }
    if strategy["type"] == "RollingUpdate" {
        if let Some(rolling @ Value::Object(_)) = strategy.get_mut("rollingUpdate") {
            default(fields(rolling), "partition", 0);
        }
    }
    for template in items_mut(object, &["spec", "volumeClaimTemplates"]) {
        let template = fields(template);
        default(template, "kind", "PersistentVolumeClaim");
        default(template, "apiVersion", "v1");
        claim(template);
    }
}

fn job(object: &mut Value) {
    let labels = at(object, &["spec", "template", "metadata", "labels"]).cloned();
    if let Some(labels) = labels.filter(|l| l.as_object().is_some_and(|l| !l.is_empty())) {
        if entries(object, &["metadata", "labels"]).next().is_none() {
            set(object, &["metadata", "labels"], Some(labels));
        }
    }
    let spec = fields_at(object, &["spec"]);
    let unset = |spec: &Fields, name: &str| spec.get(name).is_none_or(Value::is_null);
    if unset(spec, "completions") && unset(spec, "parallelism") {
        default(spec, "completions", 1);
    }
    default(spec, "parallelism", 1);
    let retries = if unset(spec, "backoffLimitPerIndex") {
        6
    } else {
        i32::MAX
    };
    default(spec, "backoffLimit", retries);
    default(spec, "completionMode", "NonIndexed");
    default(spec, "suspend", false);
    let policy = if unset(spec, "podFailurePolicy") {
        "TerminatingOrFailed"
    } else {
        "Failed"
    };
    default(spec, "podReplacementPolicy", policy);
    default(spec, "manualSelector", false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `defaults_test.go`, `TestSetDefaultsPodSpec...` on images.
    #[test]
    fn the_pull_policy_follows_the_tag() {
        for (image, policy) in [
            ("nginx", "Always"),
            ("nginx:latest", "Always"),
            ("nginx:1.27", "IfNotPresent"),
            ("registry.example.com:5000/nginx", "Always"),
            ("registry.example.com:5000/nginx:1", "IfNotPresent"),
            ("nginx@sha256:0123", "IfNotPresent"),
            ("nginx:latest@sha256:0123", "Always"),
        ] {
            assert_eq!(pull_policy(image), policy, "{image}");
        }
    }
}
