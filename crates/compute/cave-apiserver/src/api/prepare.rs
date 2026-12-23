// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server fills in itself: names, times, the state a new object
//! starts with, and what an update cannot change.
//!
//! Follows the strategies in kubernetes/kubernetes v1.34.0, `pkg/registry/*/*/
//! strategy.go`, and the admission plugins `Priority` and
//! `DefaultTolerationSeconds` (Apache-2.0).
//!
//! What other parts of a cluster would have to take away again is not added:
//! the finalizers that protect volumes in use, the taint of a node that is not
//! ready, and the token of a service account in a pod.

use super::decode::write_time;
use super::json::{at, default, entries, fields_at, items, set, text};
use super::kinds::Kind;
use super::quantity::Quantity;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use uuid::Uuid;

/// What the admission plugins add to a new object.
pub fn admit(object: &mut Value, kind: &Kind) {
    if kind.kind != "Pod" {
        return;
    }
    let spec = fields_at(object, &["spec"]);
    default(spec, "priority", 0);
    default(spec, "preemptionPolicy", "PreemptLowerPriority");
    let mut tolerations = items(object, &["spec", "tolerations"]).to_vec();
    for key in [
        "node.kubernetes.io/not-ready",
        "node.kubernetes.io/unreachable",
    ] {
        let tolerated = tolerations.iter().any(|toleration| {
            let tolerated = text(toleration, &["key"]);
            (tolerated.is_empty() || tolerated == key)
                && matches!(text(toleration, &["effect"]), "" | "NoExecute")
        });
        if !tolerated {
            tolerations.push(json!({
                "key": key, "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300,
            }));
        }
    }
    set(object, &["spec", "tolerations"], Some(tolerations.into()));
}

/// A name that begins with `prefix`, as `generateName` asks for.
pub fn generated_name(prefix: &str) -> String {
    const LETTERS: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    const MOST: usize = 63 - 5;
    let end = (0..=prefix.len().min(MOST))
        .rev()
        .find(|&end| prefix.is_char_boundary(end));
    let bytes = Uuid::new_v4().into_bytes();
    let random = bytes
        .iter()
        .take(5)
        .map(|byte| char::from(LETTERS[*byte as usize % LETTERS.len()]));
    prefix[..end.unwrap_or_default()]
        .chars()
        .chain(random)
        .collect()
}

/// Makes a new object of what a client has sent.
pub fn for_create(object: &mut Value, kind: &Kind, namespace: &str, now: DateTime<Utc>) {
    let uid = Uuid::new_v4().to_string();
    let metadata = fields_at(object, &["metadata"]);
    for field in [
        "resourceVersion",
        "selfLink",
        "deletionTimestamp",
        "deletionGracePeriodSeconds",
        "generation",
    ] {
        metadata.remove(field);
    }
    metadata.insert("uid".into(), uid.as_str().into());
    metadata.insert("creationTimestamp".into(), write_time(now).into());
    if kind.namespaced {
        metadata.insert("namespace".into(), namespace.into());
    } else {
        metadata.remove("namespace");
    }
    drop_fields(object, kind);
    match kind.kind {
        "Pod" => {
            let class = qos_class(object);
            set(
                object,
                &["status"],
                Some(json!({ "phase": "Pending", "qosClass": class })),
            );
        }
        "Namespace" => {
            set(object, &["status"], Some(json!({ "phase": "Active" })));
            let mut finalizers = items(object, &["spec", "finalizers"]).to_vec();
            if !finalizers.iter().any(|finalizer| finalizer == "kubernetes") {
                finalizers.push("kubernetes".into());
            }
            set(object, &["spec", "finalizers"], Some(finalizers.into()));
        }
        "PersistentVolume" => {
            let status = json!({ "phase": "Pending", "lastPhaseTransitionTime": write_time(now) });
            set(object, &["status"], Some(status));
        }
        "PersistentVolumeClaim" => set(object, &["status"], Some(json!({ "phase": "Pending" }))),
        // A kubelet says what its node has when it registers it.
        "Node" => {}
        "Job" => {
            set(object, &["status"], None);
            name_the_pods_of_a_job(object, &uid);
        }
        _ if kind.status => set(object, &["status"], None),
        _ => {}
    }
}

/// Takes away what an object cannot have here: the fields of a feature that
/// Kubernetes 1.34 has switched off, and those that only older versions wrote.
fn drop_fields(object: &mut Value, kind: &Kind) {
    match kind.kind {
        "Lease" => {
            for field in ["strategy", "preferredHolder"] {
                set(object, &["spec", field], None);
            }
        }
        "EndpointSlice" => {
            let endpoints = object.get_mut("endpoints").and_then(Value::as_array_mut);
            for endpoint in endpoints.into_iter().flatten() {
                set(endpoint, &["deprecatedTopology"], None);
            }
        }
        _ => {}
    }
}

/// How sure a pod can be of what it asks for (`qos.ComputePodQOS`).
fn qos_class(pod: &Value) -> &'static str {
    let mut guaranteed = true;
    let mut anything = false;
    let containers = items(pod, &["spec", "initContainers"])
        .iter()
        .chain(items(pod, &["spec", "containers"]));
    for container in containers {
        let amount = |list: &str, name: &str| {
            let amount = at(container, &["resources", list, name])?.as_str()?;
            Quantity::parse(amount)
                .ok()
                .filter(|amount| !amount.is_zero())
        };
        for name in ["cpu", "memory"] {
            let (request, limit) = (amount("requests", name), amount("limits", name));
            anything |= request.is_some() || limit.is_some();
            guaranteed &= limit.is_some() && request == limit;
        }
    }
    match (anything, guaranteed) {
        (false, _) => "BestEffort",
        (true, true) => "Guaranteed",
        (true, false) => "Burstable",
    }
}

/// The labels by which a job finds its pods.
fn name_the_pods_of_a_job(object: &mut Value, uid: &str) {
    if at(object, &["spec", "manualSelector"]) == Some(&Value::Bool(true)) {
        return;
    }
    let name = text(object, &["metadata", "name"]).to_string();
    let labels = fields_at(object, &["spec", "template", "metadata", "labels"]);
    labels.insert("controller-uid".into(), uid.into());
    labels.insert("batch.kubernetes.io/controller-uid".into(), uid.into());
    labels.insert("job-name".into(), name.as_str().into());
    labels.insert("batch.kubernetes.io/job-name".into(), name.as_str().into());
    if at(object, &["spec", "selector"]).is_none() {
        let selector = json!({ "matchLabels": { "batch.kubernetes.io/controller-uid": uid } });
        set(object, &["spec", "selector"], Some(selector));
    }
}

/// Takes from `new` what no write can change.
fn keep_metadata(old: &Value, new: &mut Value) {
    let kept = [
        "uid",
        "creationTimestamp",
        "namespace",
        "name",
        "generation",
        "selfLink",
        "deletionTimestamp",
        "deletionGracePeriodSeconds",
        "resourceVersion",
    ];
    for field in kept {
        let value = at(old, &["metadata", field]).cloned();
        set(new, &["metadata", field], value);
    }
}

/// Takes from `new` what an update of the object itself cannot change.
pub fn for_update(old: &Value, new: &mut Value, kind: &Kind) {
    keep_metadata(old, new);
    if kind.status {
        set(new, &["status"], old.get("status").cloned());
    }
    drop_fields(new, kind);
    match kind.kind {
        "DaemonSet" => {
            let path = [
                "metadata",
                "annotations",
                super::defaults::TEMPLATE_GENERATION,
            ];
            let changed = at(old, &["spec", "template"]) != at(new, &["spec", "template"]);
            let count = text(old, &path).parse::<u64>().unwrap_or(1) + u64::from(changed);
            set(new, &path, Some(count.to_string().into()));
        }
        "Namespace" => {
            let finalizers = at(old, &["spec", "finalizers"]).cloned();
            set(new, &["spec", "finalizers"], finalizers);
        }
        "PersistentVolumeClaim" => {
            // The volume of a claim is chosen by the server, not by its owner.
            if text(new, &["spec", "volumeName"]).is_empty() {
                set(
                    new,
                    &["spec", "volumeName"],
                    at(old, &["spec", "volumeName"]).cloned(),
                );
            }
        }
        _ => {}
    }
}

/// The metadata that a write to the status of such an object cannot change:
/// `PrepareForUpdate` of the status strategies in pkg/registry of
/// kubernetes/kubernetes v1.34.0.
pub fn not_with_status(kind: &Kind) -> &'static [&'static str] {
    match kind.kind {
        "Deployment" => &["labels"],
        "Pod" => &["ownerReferences"],
        _ => &[],
    }
}

/// The object that a write to its status makes of `old`. Its metadata can come
/// along: the deployment controller notes the revision like this.
pub fn for_status(old: &Value, new: &Value, kind: &Kind, now: DateTime<Utc>) -> Value {
    let mut out = old.clone();
    set(&mut out, &["status"], new.get("status").cloned());
    set(&mut out, &["metadata"], new.get("metadata").cloned());
    keep_metadata(old, &mut out);
    for field in not_with_status(kind) {
        let value = at(old, &["metadata", field]).cloned();
        set(&mut out, &["metadata", field], value);
    }
    if kind.kind == "Pod" {
        for field in ["qosClass", "observedGeneration"] {
            // An old kubelet does not send them.
            let path = ["status", field];
            if at(&out, &path).is_none_or(|value| *value == json!("") || *value == json!(0)) {
                set(&mut out, &path, at(old, &path).cloned());
            }
        }
    }
    let phase = |object: &Value| text(object, &["status", "phase"]).to_string();
    if text(old, &["kind"]) == "PersistentVolume" && phase(old) != phase(&out) {
        set(
            &mut out,
            &["status", "lastPhaseTransitionTime"],
            Some(write_time(now).into()),
        );
    }
    out
}

/// The selector of an object as text, as the `/scale` route shows it.
pub fn selector_text(selector: &Value) -> String {
    let mut parts: Vec<String> = entries(selector, &["matchLabels"])
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or_default()))
        .collect();
    for requirement in items(selector, &["matchExpressions"]) {
        let key = text(requirement, &["key"]);
        let mut values: Vec<&str> = items(requirement, &["values"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        values.sort_unstable();
        let values = values.join(",");
        parts.push(match text(requirement, &["operator"]) {
            "In" => format!("{key} in ({values})"),
            "NotIn" => format!("{key} notin ({values})"),
            "DoesNotExist" => format!("!{key}"),
            _ => key.to_string(),
        });
    }
    parts.sort();
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_name_fits_and_differs() {
        let name = generated_name("web-");
        assert_eq!((name.len(), &name[..4]), (9, "web-"));
        assert_ne!(name, generated_name("web-"));
        assert_eq!(generated_name(&"x".repeat(80)).len(), 63);
    }

    /// `qos_test.go`, `TestComputePodQOS`.
    #[test]
    fn the_class_of_a_pod_follows_what_it_asks_for() {
        let pod =
            |resources: Value| json!({ "spec": { "containers": [{ "resources": resources }] } });
        let both = json!({ "cpu": "1", "memory": "1Gi" });
        for (resources, class) in [
            (json!({}), "BestEffort"),
            (json!({ "requests": both, "limits": both }), "Guaranteed"),
            (
                json!({ "requests": { "cpu": "500m" }, "limits": both }),
                "Burstable",
            ),
            (
                json!({ "requests": { "cpu": "1" }, "limits": { "cpu": "1" } }),
                "Burstable",
            ),
            (
                json!({ "requests": { "ephemeral-storage": "1Gi" } }),
                "BestEffort",
            ),
        ] {
            assert_eq!(qos_class(&pod(resources.clone())), class, "{resources}");
        }
    }
}
