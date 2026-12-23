// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Objects as a table, which is how `kubectl get` asks for them.
//!
//! Follows kubernetes/kubernetes v1.34.0, `pkg/printers/internalversion/
//! printers.go` and `duration.go` of k8s.io/apimachinery (Apache-2.0).

use super::json::{at, entries, items, text};
use super::kinds::Kind;
use super::prepare::selector_text;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

/// The name of a column, its type, and whether `-o wide` is needed to see it.
type Column = (&'static str, &'static str, bool);

const fn column(name: &'static str) -> Column {
    (name, "string", false)
}
const fn number(name: &'static str) -> Column {
    (name, "integer", false)
}
const fn wide(name: &'static str) -> Column {
    (name, "string", true)
}

const NAME: Column = column("Name");
const AGE: Column = column("Age");
const TEMPLATE: [Column; 3] = [wide("Containers"), wide("Images"), wide("Selector")];

fn columns(kind: &Kind) -> Vec<Column> {
    let with_template = |first: &[Column]| [first, &TEMPLATE].concat();
    match kind.kind {
        "Pod" => vec![
            NAME,
            column("Ready"),
            column("Status"),
            column("Restarts"),
            AGE,
            wide("IP"),
            wide("Node"),
            wide("Nominated Node"),
            wide("Readiness Gates"),
        ],
        "Deployment" => with_template(&[
            NAME,
            column("Ready"),
            column("Up-to-date"),
            column("Available"),
            AGE,
        ]),
        "ReplicaSet" => with_template(&[
            NAME,
            number("Desired"),
            number("Current"),
            number("Ready"),
            AGE,
        ]),
        "ReplicationController" => with_template(&[
            NAME,
            number("Desired"),
            number("Current"),
            number("Ready"),
            AGE,
        ]),
        "StatefulSet" => vec![NAME, column("Ready"), AGE, TEMPLATE[0], TEMPLATE[1]],
        "Lease" => vec![NAME, column("Holder"), AGE],
        "EndpointSlice" => vec![
            NAME,
            column("AddressType"),
            column("Ports"),
            column("Endpoints"),
            AGE,
        ],
        "PodDisruptionBudget" => vec![
            NAME,
            column("Min Available"),
            column("Max Unavailable"),
            number("Allowed Disruptions"),
            AGE,
        ],
        "ControllerRevision" => vec![NAME, column("Controller"), column("Revision"), AGE],
        "CSINode" => vec![NAME, number("Drivers"), AGE],
        "DaemonSet" => with_template(&[
            NAME,
            number("Desired"),
            number("Current"),
            number("Ready"),
            number("Up-to-date"),
            number("Available"),
            column("Node Selector"),
            AGE,
        ]),
        "Job" => with_template(&[
            NAME,
            column("Status"),
            column("Completions"),
            column("Duration"),
            AGE,
        ]),
        "CronJob" => with_template(&[
            NAME,
            column("Schedule"),
            column("Timezone"),
            ("Suspend", "boolean", false),
            number("Active"),
            column("Last Schedule"),
            AGE,
        ]),
        "Service" => vec![
            NAME,
            column("Type"),
            column("Cluster-IP"),
            column("External-IP"),
            column("Port(s)"),
            AGE,
            wide("Selector"),
        ],
        "Ingress" => vec![
            NAME,
            column("Class"),
            column("Hosts"),
            column("Address"),
            column("Ports"),
            AGE,
        ],
        "Node" => vec![
            NAME,
            column("Status"),
            column("Roles"),
            AGE,
            column("Version"),
            wide("Internal-IP"),
            wide("External-IP"),
            wide("OS-Image"),
            wide("Kernel-Version"),
            wide("Container-Runtime"),
        ],
        "Namespace" => vec![NAME, column("Status"), AGE],
        "ConfigMap" => vec![NAME, column("Data"), AGE],
        "Secret" => vec![NAME, column("Type"), column("Data"), AGE],
        "ServiceAccount" => vec![NAME, column("Secrets"), AGE],
        "Endpoints" => vec![NAME, column("Endpoints"), AGE],
        "NetworkPolicy" => vec![NAME, column("Pod-Selector"), AGE],
        "PersistentVolume" => vec![
            NAME,
            column("Capacity"),
            column("Access Modes"),
            column("Reclaim Policy"),
            column("Status"),
            column("Claim"),
            column("StorageClass"),
            column("VolumeAttributesClass"),
            column("Reason"),
            AGE,
            wide("VolumeMode"),
        ],
        "PersistentVolumeClaim" => vec![
            NAME,
            column("Status"),
            column("Volume"),
            column("Capacity"),
            column("Access Modes"),
            column("StorageClass"),
            column("VolumeAttributesClass"),
            AGE,
            wide("VolumeMode"),
        ],
        "StorageClass" => vec![
            NAME,
            column("Provisioner"),
            column("ReclaimPolicy"),
            column("VolumeBindingMode"),
            ("AllowVolumeExpansion", "boolean", false),
            AGE,
        ],
        "RoleBinding" | "ClusterRoleBinding" => vec![
            NAME,
            column("Role"),
            AGE,
            wide("Users"),
            wide("Groups"),
            wide("ServiceAccounts"),
        ],
        "Role" | "ClusterRole" => vec![NAME, ("Created At", "date", false)],
        "Event" => vec![
            column("Last Seen"),
            column("Type"),
            column("Reason"),
            column("Object"),
            wide("Subobject"),
            wide("Source"),
            column("Message"),
            wide("First Seen"),
            wide("Count"),
            wide("Name"),
        ],
        "ResourceQuota" => vec![NAME, column("Request"), column("Limit"), AGE],
        _ => vec![NAME, AGE],
    }
}

/// A `Table` of these objects. `metadata` is that of the list.
pub fn table<'a>(
    kind: &Kind,
    objects: impl IntoIterator<Item = &'a Value>,
    metadata: Value,
    include: Include,
    now: DateTime<Utc>,
) -> Value {
    let columns: Vec<Value> = columns(kind)
        .into_iter()
        .map(|(name, kind, wide)| {
            json!({
                "name": name,
                "type": kind,
                "format": if name == "Name" { "name" } else { "" },
                "description": "",
                "priority": i32::from(wide),
            })
        })
        .collect();
    let rows: Vec<Value> = objects
        .into_iter()
        .map(|object| {
            let mut row = json!({ "cells": cells(kind, object, now) });
            match include {
                Include::None => {}
                Include::Metadata => row["object"] = partial(object),
                Include::Object => row["object"] = object.clone(),
            }
            row
        })
        .collect();
    json!({
        "kind": "Table",
        "apiVersion": "meta.k8s.io/v1",
        "metadata": metadata,
        "columnDefinitions": columns,
        "rows": rows,
    })
}

/// How much of an object is in its row, the parameter `includeObject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Include {
    None,
    Metadata,
    Object,
}

/// The metadata of an object alone.
pub fn partial(object: &Value) -> Value {
    json!({
        "kind": "PartialObjectMetadata",
        "apiVersion": "meta.k8s.io/v1",
        "metadata": object.get("metadata"),
    })
}

/// A length of time in at most two units, as `kubectl` shows it.
pub fn human_duration(seconds: i64) -> String {
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86400);
    let both = |a: i64, unit: &str, b: i64, small: &str| match b {
        0 => format!("{a}{unit}"),
        _ => format!("{a}{unit}{b}{small}"),
    };
    match seconds {
        ..-1 => "<invalid>".into(),
        -1 => "0s".into(),
        0..120 => format!("{seconds}s"),
        120..600 => both(minutes, "m", seconds % 60, "s"),
        600..10_800 => format!("{minutes}m"),
        10_800..28_800 => both(hours, "h", minutes % 60, "m"),
        28_800..172_800 => format!("{hours}h"),
        172_800..691_200 => both(days, "d", hours % 24, "h"),
        691_200..63_072_000 => format!("{days}d"),
        63_072_000..252_288_000 => both(days / 365, "y", days % 365, "d"),
        _ => format!("{}y", days / 365),
    }
}

fn time(value: Option<&Value>) -> Option<DateTime<Utc>> {
    value?.as_str()?.parse().ok()
}

fn since(value: Option<&Value>, now: DateTime<Utc>) -> String {
    time(value).map_or("<unknown>".into(), |time| {
        human_duration((now - time).num_seconds())
    })
}

fn or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() {
        other
    } else {
        text
    }
}

fn int(value: &Value, path: &[&str]) -> i64 {
    at(value, path).and_then(Value::as_i64).unwrap_or_default()
}

fn joined<'a>(values: impl IntoIterator<Item = &'a str>, separator: &str) -> String {
    values
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// Labels as `key=value,…`.
fn labels(value: &Value, path: &[&str]) -> String {
    let labels: Vec<String> = entries(value, path)
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect();
    or(&labels.join(","), "<none>").to_string()
}

/// The cells of an object, for all columns of its kind.
fn cells(kind: &Kind, object: &Value, now: DateTime<Utc>) -> Vec<Value> {
    let name = text(object, &["metadata", "name"]);
    let age = since(object.pointer("/metadata/creationTimestamp"), now);
    let deleted = object.pointer("/metadata/deletionTimestamp").is_some();
    let spec = |field: &str| text(object, &["spec", field]);
    let status = |field: &str| int(object, &["status", field]);
    let count = |field: &str| entries(object, &[field]).count();
    // The containers, the images and the selector of what makes pods.
    let template = |path: &[&str]| -> [Value; 3] {
        let containers = items(
            object,
            &[path, &["template", "spec", "containers"]].concat(),
        );
        let selector = at(object, &[path, &["selector"]].concat());
        [
            joined(containers.iter().map(|c| text(c, &["name"])), ",").into(),
            joined(containers.iter().map(|c| text(c, &["image"])), ",").into(),
            selector.map_or("<none>".into(), selector_text).into(),
        ]
    };
    let mut row: Vec<Value> = vec![name.into()];
    match kind.kind {
        "Pod" => return pod(object, &age, now),
        "Deployment" => {
            let ready = format!(
                "{}/{}",
                status("readyReplicas"),
                int(object, &["spec", "replicas"])
            );
            row.extend([
                ready.into(),
                status("updatedReplicas").into(),
                status("availableReplicas").into(),
                age.into(),
            ]);
            row.extend(template(&["spec"]));
        }
        "ReplicaSet" => {
            row.extend(
                [
                    int(object, &["spec", "replicas"]),
                    status("replicas"),
                    status("readyReplicas"),
                ]
                .map(Value::from),
            );
            row.push(age.into());
            row.extend(template(&["spec"]));
        }
        "ReplicationController" => {
            row.extend([
                int(object, &["spec", "replicas"]).into(),
                status("replicas").into(),
                status("readyReplicas").into(),
                age.into(),
            ]);
            row.extend(template(&["spec"]).into_iter().take(2));
            row.push(labels(object, &["spec", "selector"]).into());
        }
        "StatefulSet" => {
            let ready = format!(
                "{}/{}",
                status("readyReplicas"),
                int(object, &["spec", "replicas"])
            );
            row.extend([ready.into(), age.into()]);
            row.extend(template(&["spec"]).into_iter().take(2));
        }
        "DaemonSet" => {
            let numbers = [
                "desiredNumberScheduled",
                "currentNumberScheduled",
                "numberReady",
                "updatedNumberScheduled",
                "numberAvailable",
            ];
            row.extend(numbers.map(|field| status(field).into()));
            row.extend([
                labels(object, &["spec", "template", "spec", "nodeSelector"]).into(),
                age.into(),
            ]);
            row.extend(template(&["spec"]));
        }
        "Job" => {
            row.extend(job(object, deleted, now));
            row.push(age.into());
            row.extend(template(&["spec"]));
        }
        "CronJob" => {
            let last = object.pointer("/status/lastScheduleTime");
            let suspend = at(object, &["spec", "suspend"]) == Some(&Value::Bool(true));
            row.extend([
                spec("schedule").into(),
                or(spec("timeZone"), "<none>").into(),
                if suspend { "True" } else { "False" }.into(),
                items(object, &["status", "active"]).len().into(),
                last.map_or("<none>".into(), |last| since(Some(last), now))
                    .into(),
                age.into(),
            ]);
            row.extend(template(&["spec", "jobTemplate", "spec"]));
        }
        "Service" => {
            let ports: Vec<String> = items(object, &["spec", "ports"])
                .iter()
                .map(|port| {
                    let node = int(port, &["nodePort"]);
                    let node = if node > 0 {
                        format!(":{node}")
                    } else {
                        String::new()
                    };
                    format!(
                        "{}{node}/{}",
                        int(port, &["port"]),
                        text(port, &["protocol"])
                    )
                })
                .collect();
            row.extend([
                spec("type").into(),
                or(spec("clusterIP"), "<none>").into(),
                external_address(object).into(),
                or(&ports.join(","), "<none>").into(),
                age.into(),
                labels(object, &["spec", "selector"]).into(),
            ]);
        }
        "Ingress" => {
            let rules = items(object, &["spec", "rules"]);
            let mut hosts = joined(
                rules
                    .iter()
                    .map(|rule| text(rule, &["host"]))
                    .filter(|h| !h.is_empty())
                    .take(3),
                ",",
            );
            if rules.len() > 3 && !hosts.is_empty() {
                hosts = format!("{hosts} + {} more...", rules.len() - 3);
            }
            let tls = !items(object, &["spec", "tls"]).is_empty();
            row.extend([
                or(spec("ingressClassName"), "<none>").into(),
                or(&hosts, "*").into(),
                balancer(object).into(),
                if tls { "80, 443" } else { "80" }.into(),
                age.into(),
            ]);
        }
        "Node" => row.extend(node(object, &age)),
        "Namespace" => row.extend([text(object, &["status", "phase"]).into(), age.into()]),
        "ConfigMap" => row.extend([(count("data") + count("binaryData")).into(), age.into()]),
        "Secret" => row.extend([
            text(object, &["type"]).into(),
            count("data").into(),
            age.into(),
        ]),
        "ServiceAccount" => row.extend([items(object, &["secrets"]).len().into(), age.into()]),
        "Endpoints" => row.extend([endpoints(object).into(), age.into()]),
        "NetworkPolicy" => {
            let selector = object
                .pointer("/spec/podSelector")
                .map(selector_text)
                .unwrap_or_default();
            row.extend([or(&selector, "<none>").into(), age.into()]);
        }
        "PersistentVolume" => {
            let claim = object
                .pointer("/spec/claimRef")
                .map(|claim| format!("{}/{}", text(claim, &["namespace"]), text(claim, &["name"])));
            row.extend([
                text(object, &["spec", "capacity", "storage"]).into(),
                access_modes(items(object, &["spec", "accessModes"])).into(),
                spec("persistentVolumeReclaimPolicy").into(),
                if deleted {
                    "Terminating"
                } else {
                    text(object, &["status", "phase"])
                }
                .into(),
                claim.unwrap_or_default().into(),
                spec("storageClassName").into(),
                or(spec("volumeAttributesClassName"), "<unset>").into(),
                text(object, &["status", "reason"]).into(),
                age.into(),
                or(spec("volumeMode"), "<unset>").into(),
            ]);
        }
        "PersistentVolumeClaim" => {
            let bound = !spec("volumeName").is_empty();
            let modes = access_modes(items(object, &["status", "accessModes"]));
            row.extend([
                if deleted {
                    "Terminating"
                } else {
                    text(object, &["status", "phase"])
                }
                .into(),
                spec("volumeName").into(),
                if bound {
                    or(text(object, &["status", "capacity", "storage"]), "0")
                } else {
                    ""
                }
                .into(),
                if bound { modes } else { String::new() }.into(),
                spec("storageClassName").into(),
                or(spec("volumeAttributesClassName"), "<unset>").into(),
                age.into(),
                or(spec("volumeMode"), "<unset>").into(),
            ]);
        }
        "StorageClass" => {
            let default = text(
                object,
                &[
                    "metadata",
                    "annotations",
                    "storageclass.kubernetes.io/is-default-class",
                ],
            );
            if default == "true" {
                row = vec![format!("{name} (default)").into()];
            }
            row.extend([
                text(object, &["provisioner"]).into(),
                text(object, &["reclaimPolicy"]).into(),
                text(object, &["volumeBindingMode"]).into(),
                (object.get("allowVolumeExpansion") == Some(&Value::Bool(true))).into(),
                age.into(),
            ]);
        }
        "RoleBinding" | "ClusterRoleBinding" => {
            let role = format!(
                "{}/{}",
                text(object, &["roleRef", "kind"]),
                text(object, &["roleRef", "name"])
            );
            let of = |kind: &str| {
                let subjects = items(object, &["subjects"])
                    .iter()
                    .filter(|s| text(s, &["kind"]) == kind);
                let names: Vec<String> = subjects
                    .map(|subject| match text(subject, &["namespace"]) {
                        "" => text(subject, &["name"]).to_string(),
                        namespace => format!("{namespace}/{}", text(subject, &["name"])),
                    })
                    .collect();
                Value::from(names.join(", "))
            };
            row.extend([
                role.into(),
                age.into(),
                of("User"),
                of("Group"),
                of("ServiceAccount"),
            ]);
        }
        "Role" | "ClusterRole" => row.push(text(object, &["metadata", "creationTimestamp"]).into()),
        "Event" if kind.group == super::events::GROUP => {
            let core = super::events::to_stored(object.clone(), kind);
            return event(&core, now);
        }
        "Event" => return event(object, now),
        "Lease" => row.extend([spec("holderIdentity").into(), age.into()]),
        "EndpointSlice" => {
            let ports = items(object, &["ports"]).iter().map(|port| {
                let number = port.get("port").filter(|port| !port.is_null());
                number.map_or_else(|| text(port, &["name"]).to_string(), Value::to_string)
            });
            let addresses = items(object, &["endpoints"])
                .iter()
                .flat_map(|endpoint| items(endpoint, &["addresses"]))
                .map(|address| address.as_str().unwrap_or_default().to_string());
            row.extend([
                text(object, &["addressType"]).into(),
                first_three(ports.collect()).into(),
                first_three(addresses.collect()).into(),
                age.into(),
            ]);
        }
        "PodDisruptionBudget" => {
            let limit = |field: &str| match at(object, &["spec", field]) {
                Some(Value::String(share)) => share.clone(),
                Some(number) if !number.is_null() => number.to_string(),
                _ => "N/A".into(),
            };
            row.extend([
                limit("minAvailable").into(),
                limit("maxUnavailable").into(),
                status("disruptionsAllowed").into(),
                age.into(),
            ]);
        }
        "ControllerRevision" => {
            let owner = items(object, &["metadata", "ownerReferences"])
                .iter()
                .find(|owner| owner["controller"] == true);
            let owner = owner.map(|owner| {
                let version = text(owner, &["apiVersion"]);
                let group = version.split_once('/').map_or("", |(group, _)| group);
                let kind = text(owner, &["kind"]).to_lowercase();
                let kind = joined([kind.as_str(), group], ".");
                format!("{kind}/{}", text(owner, &["name"]))
            });
            row.extend([
                owner.unwrap_or_else(|| "<none>".into()).into(),
                int(object, &["revision"]).into(),
                age.into(),
            ]);
        }
        "CSINode" => row.extend([items(object, &["spec", "drivers"]).len().into(), age.into()]),
        "ResourceQuota" => {
            let part = |limits: bool| {
                let hard = entries(object, &["status", "hard"]);
                let parts: Vec<String> = hard
                    .filter(|(name, _)| name.starts_with("limits") == limits)
                    .map(|(name, amount)| {
                        let used = text(object, &["status", "used", name]);
                        format!("{name}: {used}/{}", amount.as_str().unwrap_or_default())
                    })
                    .collect();
                Value::from(parts.join(", "))
            };
            row.extend([part(false), part(true), age.into()]);
        }
        _ => row.push(age.into()),
    }
    row
}

fn condition<'a>(object: &'a Value, name: &str) -> Option<&'a str> {
    let conditions = items(object, &["status", "conditions"]);
    let found = conditions
        .iter()
        .find(|condition| text(condition, &["type"]) == name)?;
    Some(text(found, &["status"]))
}

fn access_modes(modes: &[Value]) -> String {
    let short = [
        ("ReadWriteOnce", "RWO"),
        ("ReadOnlyMany", "ROX"),
        ("ReadWriteMany", "RWX"),
        ("ReadWriteOncePod", "RWOP"),
    ];
    joined(
        short
            .iter()
            .filter(|(mode, _)| modes.iter().any(|m| m == mode))
            .map(|(_, s)| *s),
        ",",
    )
}

fn balancer(object: &Value) -> String {
    let ingress = items(object, &["status", "loadBalancer", "ingress"]);
    joined(
        ingress
            .iter()
            .map(|one| or(text(one, &["ip"]), text(one, &["hostname"]))),
        ",",
    )
}

fn external_address(service: &Value) -> String {
    let own = joined(
        items(service, &["spec", "externalIPs"])
            .iter()
            .filter_map(Value::as_str),
        ",",
    );
    match text(service, &["spec", "type"]) {
        "ExternalName" => text(service, &["spec", "externalName"]).into(),
        "LoadBalancer" => {
            let all = joined([balancer(service).as_str(), own.as_str()], ",");
            or(&all, "<pending>").into()
        }
        _ => or(&own, "<none>").into(),
    }
}

fn endpoints(object: &Value) -> String {
    let all: Vec<String> = items(object, &["subsets"])
        .iter()
        .flat_map(|subset| {
            items(subset, &["ports"]).iter().flat_map(move |port| {
                let number = int(port, &["port"]);
                let addresses = items(subset, &["addresses"]).iter();
                addresses.map(move |address| format!("{}:{number}", text(address, &["ip"])))
            })
        })
        .collect();
    match all.len() {
        0 => "<none>".into(),
        1..=3 => all.join(","),
        more => format!("{} + {} more...", all[..3].join(","), more - 3),
    }
}

/// The first three of a list, and how many more there are.
fn first_three(all: Vec<String>) -> String {
    match all.len() {
        0 => "<unset>".into(),
        1..=3 => all.join(","),
        more => format!("{} + {} more...", all[..3].join(","), more - 3),
    }
}

fn node(object: &Value, age: &str) -> Vec<Value> {
    let mut status = match condition(object, "Ready") {
        Some("True") => "Ready",
        Some(_) => "NotReady",
        None => "Unknown",
    }
    .to_string();
    if at(object, &["spec", "unschedulable"]) == Some(&Value::Bool(true)) {
        status.push_str(",SchedulingDisabled");
    }
    let roles = entries(object, &["metadata", "labels"]).filter_map(|(label, value)| {
        if label == "kubernetes.io/role" {
            return value.as_str();
        }
        label.strip_prefix("node-role.kubernetes.io/")
    });
    let info = |field: &str| text(object, &["status", "nodeInfo", field]);
    let address = |kind: &str| {
        let all = items(object, &["status", "addresses"]);
        let found = all.iter().find(|address| text(address, &["type"]) == kind);
        found.map_or("<none>", |address| text(address, &["address"]))
    };
    vec![
        status.into(),
        or(&joined(roles, ","), "<none>").into(),
        age.into(),
        info("kubeletVersion").into(),
        address("InternalIP").into(),
        address("ExternalIP").into(),
        or(info("osImage"), "<unknown>").into(),
        or(info("kernelVersion"), "<unknown>").into(),
        or(info("containerRuntimeVersion"), "<unknown>").into(),
    ]
}

/// The state, the completions and the duration of a job.
fn job(object: &Value, deleted: bool, now: DateTime<Utc>) -> [Value; 3] {
    let is = |name: &str| condition(object, name) == Some("True");
    let states = [
        ("Complete", "Complete"),
        ("Failed", "Failed"),
        ("", "Terminating"),
        ("Suspended", "Suspended"),
        ("FailureTarget", "FailureTarget"),
        ("SuccessCriteriaMet", "SuccessCriteriaMet"),
    ];
    let state = states
        .iter()
        .find(|(name, _)| if name.is_empty() { deleted } else { is(name) });
    let done = int(object, &["status", "succeeded"]);
    let completions = match at(object, &["spec", "completions"]) {
        Some(wanted) => format!("{done}/{wanted}"),
        None => match int(object, &["spec", "parallelism"]) {
            parallel @ 2.. => format!("{done}/1 of {parallel}"),
            _ => format!("{done}/1"),
        },
    };
    let duration = time(object.pointer("/status/startTime")).map(|start| {
        let end = time(object.pointer("/status/completionTime")).unwrap_or(now);
        human_duration((end - start).num_seconds())
    });
    [
        state.map_or("Running", |(_, state)| state).into(),
        completions.into(),
        duration.unwrap_or_default().into(),
    ]
}

fn event(object: &Value, now: DateTime<Utc>) -> Vec<Value> {
    let set = |field: &str| object.get(field).filter(|time| !time.is_null());
    let first = since(set("firstTimestamp").or(set("eventTime")), now);
    let last = match (
        object.pointer("/series/lastObservedTime"),
        set("lastTimestamp"),
    ) {
        (Some(last), _) | (None, Some(last)) => since(Some(last), now),
        _ => first.clone(),
    };
    let count = object
        .pointer("/series/count")
        .or(object.get("count"))
        .and_then(Value::as_i64);
    let about = text(object, &["involvedObject", "kind"]).to_lowercase();
    let about = joined(
        [about.as_str(), text(object, &["involvedObject", "name"])],
        "/",
    );
    let source = [
        or(
            text(object, &["source", "component"]),
            text(object, &["reportingComponent"]),
        ),
        or(
            text(object, &["source", "host"]),
            text(object, &["reportingInstance"]),
        ),
    ];
    vec![
        last.into(),
        text(object, &["type"]).into(),
        text(object, &["reason"]).into(),
        about.into(),
        text(object, &["involvedObject", "fieldPath"]).into(),
        joined(source, ", ").into(),
        text(object, &["message"]).trim().into(),
        first.into(),
        count.unwrap_or(1).into(),
        text(object, &["metadata", "name"]).into(),
    ]
}

fn pod(object: &Value, age: &str, now: DateTime<Utc>) -> Vec<Value> {
    let phase = text(object, &["status", "phase"]);
    let mut reason = or(text(object, &["status", "reason"]), phase).to_string();
    let gated = items(object, &["status", "conditions"])
        .iter()
        .any(|condition| {
            text(condition, &["type"]) == "PodScheduled"
                && text(condition, &["reason"]) == "SchedulingGated"
        });
    if gated {
        reason = "SchedulingGated".into();
    }
    let init = items(object, &["spec", "initContainers"]);
    // One that is always restarted runs beside the others and counts as one.
    let runs_beside = |name: &str| {
        init.iter()
            .any(|c| text(c, &["name"]) == name && text(c, &["restartPolicy"]) == "Always")
    };
    let total = items(object, &["spec", "containers"]).len()
        + init
            .iter()
            .filter(|c| text(c, &["restartPolicy"]) == "Always")
            .count();
    let restarts_of = |status: &Value| int(status, &["restartCount"]);
    let ended = |status: &Value| time(status.pointer("/lastState/terminated/finishedAt"));
    let is_ready = |status: &Value| status.get("ready") == Some(&Value::Bool(true));
    let how_it_ended = |end: &Value| match (text(end, &["reason"]), int(end, &["signal"])) {
        ("", 0) => format!("ExitCode:{}", int(end, &["exitCode"])),
        ("", signal) => format!("Signal:{signal}"),
        (reason, _) => reason.to_string(),
    };

    let (mut ready, mut restarts, mut last) = (0, 0, None);
    let (mut beside_restarts, mut beside_last) = (0, None);
    let mut initializing = false;
    for (index, status) in items(object, &["status", "initContainerStatuses"])
        .iter()
        .enumerate()
    {
        let beside = runs_beside(text(status, &["name"]));
        restarts += restarts_of(status);
        last = last.max(ended(status));
        if beside {
            beside_restarts += restarts_of(status);
            beside_last = beside_last.max(ended(status));
        }
        let end = status.pointer("/state/terminated");
        let waiting = text(status, &["state", "waiting", "reason"]);
        if end.is_some_and(|end| int(end, &["exitCode"]) == 0) {
            continue;
        }
        if beside && status.get("started") == Some(&Value::Bool(true)) {
            ready += usize::from(is_ready(status));
            continue;
        }
        reason = match end {
            Some(end) => format!("Init:{}", how_it_ended(end)),
            None if !matches!(waiting, "" | "PodInitializing") => format!("Init:{waiting}"),
            None => format!("Init:{index}/{}", init.len()),
        };
        initializing = true;
        break;
    }
    if !initializing || condition(object, "Initialized") == Some("True") {
        (restarts, last) = (beside_restarts, beside_last);
        let mut running = false;
        for status in items(object, &["status", "containerStatuses"]).iter().rev() {
            restarts += restarts_of(status);
            last = last.max(ended(status));
            let waiting = text(status, &["state", "waiting", "reason"]);
            if !waiting.is_empty() {
                reason = waiting.into();
            } else if let Some(end) = status.pointer("/state/terminated") {
                reason = how_it_ended(end);
            } else if is_ready(status) && status.pointer("/state/running").is_some() {
                running = true;
                ready += 1;
            }
        }
        if reason == "Completed" && running {
            let ready = condition(object, "Ready") == Some("True");
            reason = if ready { "Running" } else { "NotReady" }.into();
        }
    }
    if object.pointer("/metadata/deletionTimestamp").is_some() {
        if text(object, &["status", "reason"]) == "NodeLost" {
            reason = "Unknown".into();
        } else if !matches!(phase, "Succeeded" | "Failed") {
            reason = "Terminating".into();
        }
    }
    let restarts = match last.filter(|_| restarts != 0) {
        Some(last) => format!(
            "{restarts} ({} ago)",
            human_duration((now - last).num_seconds())
        ),
        None => restarts.to_string(),
    };
    let gates = items(object, &["spec", "readinessGates"]);
    let open = gates
        .iter()
        .filter(|gate| condition(object, text(gate, &["conditionType"])) == Some("True"));
    let gates = match gates.len() {
        0 => "<none>".to_string(),
        all => format!("{}/{all}", open.count()),
    };
    let ip = items(object, &["status", "podIPs"])
        .first()
        .map_or("", |ip| text(ip, &["ip"]));
    vec![
        text(object, &["metadata", "name"]).into(),
        format!("{ready}/{total}").into(),
        reason.into(),
        restarts.into(),
        age.into(),
        or(ip, "<none>").into(),
        or(text(object, &["spec", "nodeName"]), "<none>").into(),
        or(text(object, &["status", "nominatedNodeName"]), "<none>").into(),
        gates.into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::kinds::by_kind;
    use super::*;

    /// `duration_test.go`, `TestHumanDuration`.
    #[test]
    fn durations() {
        for (seconds, shown) in [
            (-2, "<invalid>"),
            (0, "0s"),
            (70, "70s"),
            (180, "3m"),
            (190, "3m10s"),
            (2820, "47m"),
            (180 * 60, "3h"),
            (190 * 60, "3h10m"),
            (47 * 3600, "47h"),
            (52 * 3600, "2d4h"),
            (74 * 3600, "3d2h"),
            (8 * 86400, "8d"),
            (800 * 86400, "2y70d"),
            (4000 * 86400, "10y"),
        ] {
            assert_eq!(human_duration(seconds), shown);
        }
    }

    /// `printers_test.go`, `TestPrintPod`.
    #[test]
    fn the_state_of_a_pod() {
        let now = "2026-01-01T00:10:00Z".parse().unwrap();
        let kind = by_kind("Pod").unwrap();
        let running = json!({ "name": "a", "ready": true, "restartCount": 2, "state": { "running": {} },
            "lastState": { "terminated": { "finishedAt": "2026-01-01T00:05:00Z" } } });
        let waiting = json!({ "name": "b", "restartCount": 1, "state": { "waiting": { "reason": "CrashLoopBackOff" } } });
        let failed = json!({ "name": "a", "state": { "terminated": { "exitCode": 3 } } });
        for (status, expected) in [
            (json!({ "phase": "Pending" }), ["0/2", "Pending", "0"]),
            (
                json!({ "phase": "Running", "containerStatuses": [running, waiting] }),
                ["1/2", "CrashLoopBackOff", "3 (5m ago)"],
            ),
            (
                json!({ "phase": "Failed", "containerStatuses": [failed] }),
                ["0/2", "ExitCode:3", "0"],
            ),
            (
                json!({ "phase": "Pending", "initContainerStatuses": [{ "name": "i", "state": { "running": {} } }] }),
                ["0/2", "Init:0/1", "0"],
            ),
        ] {
            let pod = json!({
                "metadata": { "name": "p", "creationTimestamp": "2026-01-01T00:00:00Z" },
                "spec": { "containers": [{ "name": "a" }, { "name": "b" }], "initContainers": [{ "name": "i" }] },
                "status": status,
            });
            assert_eq!(cells(kind, &pod, now)[1..4], expected, "{status}");
        }
    }

    #[test]
    fn every_kind_has_a_cell_for_every_column() {
        for kind in super::super::kinds::KINDS {
            let cells = cells(kind, &json!({ "metadata": { "name": "a" } }), Utc::now());
            assert_eq!(cells.len(), columns(kind).len(), "{}", kind.kind);
        }
    }
}
