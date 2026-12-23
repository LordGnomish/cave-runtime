// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a node may do without a rule: see to its own object, to the pods that
//! are bound to it and to what these name, and to its lease.
//!
//! Follows kubernetes/kubernetes v1.34.0, `plugin/pkg/auth/authorizer/node/
//! node_authorizer.go` and `plugin/pkg/admission/noderestriction/
//! admission.go` (Apache-2.0). It is narrower in one thing: a node cannot
//! create pods, so what it runs on its own account has no mirror here.

use crate::api::json::{at, entries, items, text};
use crate::api::kinds::{by_kind, Kind};
use crate::rbac::ResourceAttributes;
use crate::selectors::{FieldOp, FieldSelector};
use crate::store::ResourceStore;
use axum::extract::Query;
use axum::http::Uri;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;

/// The namespace of the leases of nodes.
const LEASES: &str = "kube-node-lease";

/// Whether a node may do something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum May {
    Yes,
    /// If the new object in the body, of this kind, has the name of the node.
    Named(&'static str),
    No,
}

/// A node that writes its own object or the status of its pods. What it may
/// change is compared with the object that is stored, so the route does it: this
/// goes with the request, among its extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeWriter(String);

impl NodeWriter {
    /// The node, if this is a write that has such limits.
    pub(crate) fn of(node: &str, what: &ResourceAttributes) -> Option<Self> {
        let limited = matches!(
            (&*what.group, &*what.resource, &*what.subresource),
            ("", "nodes", "" | "status") | ("", "pods", "status")
        );
        let writes = matches!(&*what.verb, "create" | "update" | "patch");
        (limited && writes).then(|| Self(node.into()))
    }

    /// Why it may not make `new` of `old`, or create `new`. Otherwise it could
    /// choose what is run on it, and which services lead to its pods.
    pub(crate) fn may_write(
        &self,
        kind: &Kind,
        old: Option<&Value>,
        new: &Value,
    ) -> Result<(), String> {
        let node = &self.0;
        let nothing = Value::Null;
        let before = old.unwrap_or(&nothing);
        let differs = |path: &[&str]| {
            let [before, now] = [before, new].map(|object| at(object, path).filter(|v| says(v)));
            before != now
        };
        match kind.kind {
            "Node" => {
                let name = text(new, &["metadata", "name"]);
                if name != node {
                    return Err(format!(
                        "node {node:?} is not allowed to modify node {name:?}"
                    ));
                }
                let labels = not_its_own_labels(before, new).join(", ");
                let source = ["spec", "configSource"];
                let new_source = at(new, &source).is_some_and(says) && differs(&source);
                if old.is_none() {
                    if new_source {
                        return Err(format!(
                            "node {node:?} is not allowed to create pods with a non-nil configSource"
                        ));
                    }
                    if !labels.is_empty() {
                        return Err(format!(
                            "node {node:?} is not allowed to set the following labels: {labels}"
                        ));
                    }
                    return Ok(());
                }
                if new_source {
                    return Err(format!(
                        "node {node:?} is not allowed to update configSource to a new non-nil configSource"
                    ));
                }
                for (path, field) in [
                    (["spec", "taints"], "taints"),
                    (["metadata", "ownerReferences"], "ownerReferences"),
                ] {
                    if differs(&path) {
                        return Err(format!("node {node:?} is not allowed to modify {field}"));
                    }
                }
                if !labels.is_empty() {
                    return Err(format!("is not allowed to modify labels: {labels}"));
                }
            }
            "Pod" => {
                if text(before, &["spec", "nodeName"]) != node {
                    return Err(format!(
                        "node {node:?} can only update pod status for pods with spec.nodeName set to itself"
                    ));
                }
                for (path, what) in [
                    (["metadata", "labels"], "labels through pod status"),
                    (
                        ["status", "resourceClaimStatuses"],
                        "resource claim statues",
                    ),
                    (
                        ["status", "extendedResourceClaimStatus"],
                        "extended resource claim status",
                    ),
                ] {
                    if differs(&path) {
                        return Err(format!("node {node:?} cannot update {what}"));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether there is something in it: Go makes no difference between a list or a
/// map that is empty and one that is not there.
fn says(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(list) => !list.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => true,
    }
}

/// The labels that differ and that a node does not choose itself
/// (`getForbiddenLabels`, and `IsKubeletLabel` in
/// staging/src/k8s.io/kubelet/pkg/apis/well_known_labels.go).
pub(crate) fn not_its_own_labels(old: &Value, new: &Value) -> Vec<String> {
    const ITS_OWN: [&str; 11] = [
        "kubernetes.io/hostname",
        "topology.kubernetes.io/zone",
        "topology.kubernetes.io/region",
        "failure-domain.beta.kubernetes.io/zone",
        "failure-domain.beta.kubernetes.io/region",
        "beta.kubernetes.io/instance-type",
        "node.kubernetes.io/instance-type",
        "kubernetes.io/os",
        "kubernetes.io/arch",
        "beta.kubernetes.io/os",
        "beta.kubernetes.io/arch",
    ];
    let label = |object: &Value, key: &str| {
        let labels = at(object, &["metadata", "labels"]);
        labels.and_then(|labels| labels.get(key)).cloned()
    };
    let refused = |key: &str| {
        let group = key.split_once('/').map_or("", |(group, _)| group);
        let is_in = |parent: &str| {
            let rest = group.strip_suffix(parent);
            rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        };
        is_in("node-restriction.kubernetes.io")
            || (is_in("kubernetes.io") || is_in("k8s.io"))
                && !ITS_OWN.contains(&key)
                && !is_in("kubelet.kubernetes.io")
                && !is_in("node.kubernetes.io")
    };
    let keys: BTreeSet<&String> = [old, new]
        .into_iter()
        .flat_map(|object| entries(object, &["metadata", "labels"]))
        .map(|(key, _)| key)
        .collect();
    keys.into_iter()
        .filter(|key| refused(key) && label(old, key) != label(new, key))
        .cloned()
        .collect()
}

fn yes_if(good: bool) -> May {
    if good {
        May::Yes
    } else {
        May::No
    }
}

/// Decides about `what`, which `uri` asks for, for the node with this name.
pub fn decide(store: &ResourceStore, node: &str, what: &ResourceAttributes, uri: &Uri) -> May {
    let (verb, name) = (what.verb.as_str(), what.name.as_str());
    let own_name = name == node;
    let namespace = what.namespace.as_str();
    let resource = (
        what.group.as_str(),
        what.resource.as_str(),
        what.subresource.as_str(),
    );
    match resource {
        // It cannot delete its own object: a new one would be without what an
        // operator has noted on it, taints for example.
        ("", "nodes", "") => match verb {
            "get" | "update" | "patch" => yes_if(own_name),
            "create" => May::Named("Node"),
            _ => May::No,
        },
        ("", "nodes", "status") => yes_if(own_name && matches!(verb, "update" | "patch")),
        ("coordination.k8s.io", "leases", "") if namespace == LEASES => {
            of_the_same_name(verb, own_name, "Lease")
        }
        ("storage.k8s.io", "csinodes", "") => of_the_same_name(verb, own_name, "CSINode"),
        ("", "pods", "") => match verb {
            "list" | "watch" => yes_if(selected(uri, "spec.nodeName").as_deref() == Some(node)),
            "get" | "delete" => yes_if(has_pod(store, node, namespace, name)),
            _ => May::No,
        },
        ("", "pods", "status") => {
            yes_if(matches!(verb, "update" | "patch") && has_pod(store, node, namespace, name))
        }
        ("", "pods", "eviction") => {
            yes_if(verb == "create" && has_pod(store, node, namespace, name))
        }
        ("", "secrets" | "configmaps", "") if matches!(verb, "get" | "list" | "watch") => {
            // One object can also be asked for as a list with its name.
            let name = match name {
                "" => selected(uri, "metadata.name").unwrap_or_default(),
                name => name.to_string(),
            };
            let names = if what.resource == "secrets" {
                secrets
            } else {
                config_maps
            };
            let pods = pods_of(store, node, namespace);
            yes_if(!namespace.is_empty() && pods.iter().any(|pod| names(pod).contains(&&*name)))
        }
        ("", "persistentvolumeclaims", "") if verb == "get" => {
            let pods = pods_of(store, node, namespace);
            yes_if(pods.iter().any(|pod| claims(pod).contains(&name)))
        }
        ("", "persistentvolumes", "") if verb == "get" => yes_if(has_volume(store, node, name)),
        ("", "serviceaccounts", "") if verb == "get" => {
            let account = |pod: &Arc<Value>| text(pod, &["spec", "serviceAccountName"]) == name;
            yes_if(pods_of(store, node, namespace).iter().any(account))
        }
        // What every node has to know, and what it tells.
        ("", "services", "") => yes_if(matches!(verb, "get" | "list" | "watch")),
        ("", "endpoints", "") => yes_if(verb == "get"),
        ("", "events", "") => yes_if(matches!(verb, "create" | "update" | "patch")),
        _ => May::No,
    }
}

fn of_the_same_name(verb: &str, own_name: bool, kind: &'static str) -> May {
    match verb {
        "create" => May::Named(kind),
        "get" | "update" | "patch" | "delete" => yes_if(own_name),
        _ => May::No,
    }
}

/// The value that a list is limited to by a field.
fn selected(uri: &Uri, field: &str) -> Option<String> {
    let Query(parameters) = Query::<Vec<(String, String)>>::try_from_uri(uri).ok()?;
    let mut given = parameters
        .iter()
        .filter(|(name, _)| name == "fieldSelector");
    let (_, selector) = given.next()?;
    // With two of them it is open which one the route takes.
    if given.next().is_some() {
        return None;
    }
    let selector = FieldSelector::parse(selector).ok()?;
    selector
        .requirements
        .into_iter()
        .find_map(|one| match one.op {
            FieldOp::Equals(value) if one.field == field => Some(value),
            _ => None,
        })
}

fn has_pod(store: &ResourceStore, node: &str, namespace: &str, name: &str) -> bool {
    let pod = by_kind("Pod").and_then(|kind| store.object(kind, namespace, name));
    pod.is_some_and(|pod| text(&pod, &["spec", "nodeName"]) == node)
}

/// The pods of a node in a namespace, or for `""` all of them.
fn pods_of(store: &ResourceStore, node: &str, namespace: &str) -> Vec<Arc<Value>> {
    let Some(kind) = by_kind("Pod") else {
        return Vec::new();
    };
    // The state of now is always known.
    let (_, mut pods) = store
        .list_objects(kind, namespace, None)
        .unwrap_or_default();
    pods.retain(|pod| text(pod, &["spec", "nodeName"]) == node);
    pods
}

fn has_volume(store: &ResourceStore, node: &str, volume: &str) -> bool {
    let Some(kind) = by_kind("PersistentVolumeClaim") else {
        return false;
    };
    pods_of(store, node, "").iter().any(|pod| {
        let namespace = text(pod, &["metadata", "namespace"]);
        claims(pod).iter().any(|claim| {
            let claim = store.object(kind, namespace, claim);
            claim.is_some_and(|claim| text(&claim, &["spec", "volumeName"]) == volume)
        })
    })
}

// ── What a pod names (`pkg/api/v1/pod/util.go`) ───────────────────────────────

fn volumes(pod: &Value) -> impl Iterator<Item = &Value> {
    items(pod, &["spec", "volumes"]).iter()
}

fn projections(pod: &Value) -> impl Iterator<Item = &Value> {
    volumes(pod).flat_map(|volume| items(volume, &["projected", "sources"]))
}

fn containers(pod: &Value) -> impl Iterator<Item = &Value> {
    ["initContainers", "containers", "ephemeralContainers"]
        .into_iter()
        .flat_map(|list| items(pod, &["spec", list]))
}

/// The names that are there, without empty ones.
fn names<'a>(found: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    found.filter(|name| !name.is_empty()).collect()
}

fn secrets(pod: &Value) -> Vec<&str> {
    let pull = items(pod, &["spec", "imagePullSecrets"])
        .iter()
        .map(|one| text(one, &["name"]));
    let own = volumes(pod).flat_map(|volume| {
        let sources = volume
            .as_object()
            .into_iter()
            .flatten()
            .map(|(_, source)| source);
        let of_drivers = sources.flat_map(|source| {
            ["secretRef", "nodePublishSecretRef"].map(|field| text(source, &[field, "name"]))
        });
        [
            text(volume, &["secret", "secretName"]),
            text(volume, &["azureFile", "secretName"]),
        ]
        .into_iter()
        .chain(of_drivers)
    });
    let projected = projections(pod).map(|source| text(source, &["secret", "name"]));
    let used = containers(pod).flat_map(|c| from_environment(c, "secretKeyRef", "secretRef"));
    names(pull.chain(own).chain(projected).chain(used))
}

fn config_maps(pod: &Value) -> Vec<&str> {
    let own = volumes(pod).map(|volume| text(volume, &["configMap", "name"]));
    let projected = projections(pod).map(|source| text(source, &["configMap", "name"]));
    let used = containers(pod).flat_map(|c| from_environment(c, "configMapKeyRef", "configMapRef"));
    names(own.chain(projected).chain(used))
}

fn from_environment<'a>(
    container: &'a Value,
    one: &'static str,
    all: &'static str,
) -> impl Iterator<Item = &'a str> {
    let ones = items(container, &["env"])
        .iter()
        .map(move |env| text(env, &["valueFrom", one, "name"]));
    let alls = items(container, &["envFrom"])
        .iter()
        .map(move |env| text(env, &[all, "name"]));
    ones.chain(alls)
}

fn claims(pod: &Value) -> Vec<&str> {
    names(volumes(pod).map(|volume| text(volume, &["persistentVolumeClaim", "claimName"])))
}
