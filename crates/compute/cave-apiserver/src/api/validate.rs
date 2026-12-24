// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What an object has to be like to be stored.
//!
//! Follows kubernetes/kubernetes v1.34.0, `pkg/apis/*/validation` and
//! `staging/src/k8s.io/apimachinery/pkg/{api,util}/validation` (Apache-2.0),
//! with the messages of Kubernetes. It is the part of the rules that manifests
//! are found to break, not all of them: what is missing is accepted.

use super::json::{at, entries, items, text};
use super::kinds::{Kind, RBAC};
use super::names::MOST;
use super::quantity::Quantity;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

/// One thing that is wrong, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: String,
    pub reason: &'static str,
    pub message: String,
}

/// The errors about one object. There are [`MOST`] of them at most: who has
/// made the same mistake a thousand times sees it soon enough.
#[derive(Debug, Default)]
pub struct Errors(pub Vec<FieldError>);

fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text:?}"),
        value => value.to_string(),
    }
}

fn with_detail(what: &str, detail: &str) -> String {
    if detail.is_empty() {
        what.to_string()
    } else {
        format!("{what}: {detail}")
    }
}

impl Errors {
    fn add(&mut self, field: impl Into<String>, reason: &'static str, message: String) {
        let error = FieldError {
            field: field.into(),
            reason,
            message,
        };
        if self.0.len() < MOST && !self.0.contains(&error) {
            self.0.push(error);
        }
    }

    pub fn required(&mut self, field: impl Into<String>, detail: &str) {
        self.add(
            field,
            "FieldValueRequired",
            with_detail("Required value", detail),
        );
    }

    pub fn invalid(&mut self, field: impl Into<String>, value: &Value, detail: &str) {
        let message = with_detail(&format!("Invalid value: {}", shown(value)), detail);
        self.add(field, "FieldValueInvalid", message);
    }

    pub fn forbidden(&mut self, field: impl Into<String>, detail: &str) {
        self.add(
            field,
            "FieldValueForbidden",
            with_detail("Forbidden", detail),
        );
    }

    fn duplicate(&mut self, field: impl Into<String>, value: &Value) {
        self.add(
            field,
            "FieldValueDuplicate",
            format!("Duplicate value: {}", shown(value)),
        );
    }

    fn not_found(&mut self, field: impl Into<String>, value: &Value) {
        self.add(
            field,
            "FieldValueNotFound",
            format!("Not found: {}", shown(value)),
        );
    }

    pub fn unsupported(&mut self, field: impl Into<String>, value: &Value, supported: &[&str]) {
        let supported: Vec<String> = supported.iter().map(|value| format!("{value:?}")).collect();
        let message = format!(
            "Unsupported value: {}: supported values: {}",
            shown(value),
            supported.join(", ")
        );
        self.add(field, "FieldValueNotSupported", message);
    }

    fn one_of(&mut self, path: &str, object: &Value, field: &str, supported: &[&str]) {
        match object.get(field) {
            None | Some(Value::Null) => {}
            Some(value) if value.as_str().is_some_and(|text| supported.contains(&text)) => {}
            Some(value) => self.unsupported(super::json::join(path, field), value, supported),
        }
    }

    fn not_negative(&mut self, path: &str, object: &Value, fields: &[&str]) {
        for field in fields {
            if let Some(value) = object.get(*field) {
                if value.as_i64().is_some_and(|n| n < 0) {
                    let field = format!("{path}.{field}");
                    self.invalid(field, value, "must be greater than or equal to 0");
                }
            }
        }
    }

    fn immutable(&mut self, path: &str, old: &Value, new: &Value, field: &str) {
        let none = Value::Null;
        let value = new.get(field).unwrap_or(&none);
        if old.get(field).unwrap_or(&none) != value {
            self.invalid(format!("{path}.{field}"), value, "field is immutable");
        }
    }

    fn name(&mut self, field: impl Into<String>, value: &str, rule: Rule) {
        let field = field.into();
        for why in rule.broken_by(value) {
            self.invalid(field.clone(), &value.into(), &why);
        }
    }
}

/// How a name may be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    Subdomain,
    Label,
    /// A label that starts with a letter.
    ServiceName,
    /// Only what a path needs, as for the names of roles.
    PathSegment,
    LabelValue,
    QualifiedName,
    ConfigKey,
    PortName,
    Environment,
}

fn is_label(text: &str) -> bool {
    let plain = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let bytes = text.as_bytes();
    bytes.first().copied().is_some_and(plain)
        && bytes.last().copied().is_some_and(plain)
        && bytes.iter().all(|&c| plain(c) || c == b'-')
}

fn is_name_part(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

const SUBDOMAIN: &str = "a lowercase RFC 1123 subdomain must consist of lower case alphanumeric \
     characters, '-' or '.', and must start and end with an alphanumeric character (e.g. \
     'example.com', regex used for validation is \
     '[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*')";
const NAME_PART: &str = "must consist of alphanumeric characters, '-', '_' or '.', and must start \
     and end with an alphanumeric character (e.g. 'MyName',  or 'my.name',  or '123-abc', regex \
     used for validation is '([A-Za-z0-9][-A-Za-z0-9_.]*)?[A-Za-z0-9]')";

fn longer(text: &str, most: usize) -> Option<String> {
    (text.len() > most).then(|| format!("must be no more than {most} bytes"))
}

impl Rule {
    /// What is wrong with a name, in the words of Kubernetes.
    fn broken_by(self, text: &str) -> Vec<String> {
        let unless = |good: bool, why: &str| (!good).then(|| why.to_string());
        match self {
            Self::Subdomain => {
                let good = text.split('.').all(is_label);
                longer(text, 253)
                    .into_iter()
                    .chain(unless(good, SUBDOMAIN))
                    .collect()
            }
            Self::Label => {
                let why = "a lowercase RFC 1123 label must consist of lower case alphanumeric \
                     characters or '-', and must start and end with an alphanumeric character \
                     (e.g. 'my-name',  or '123-abc', regex used for validation is \
                     '[a-z0-9]([-a-z0-9]*[a-z0-9])?')";
                longer(text, 63)
                    .into_iter()
                    .chain(unless(is_label(text), why))
                    .collect()
            }
            Self::ServiceName => {
                let why = "a DNS-1035 label must consist of lower case alphanumeric characters or \
                     '-', start with an alphabetic character, and end with an alphanumeric \
                     character (e.g. 'my-name',  or 'abc-123', regex used for validation is \
                     '[a-z]([-a-z0-9]*[a-z0-9])?')";
                let good = is_label(text) && text.starts_with(|c: char| c.is_ascii_lowercase());
                longer(text, 63)
                    .into_iter()
                    .chain(unless(good, why))
                    .collect()
            }
            Self::PathSegment => match text {
                "." | ".." => vec![format!("may not be '{text}'")],
                _ => ["/", "%"]
                    .iter()
                    .filter(|part| text.contains(**part))
                    .map(|part| format!("may not contain '{part}'"))
                    .collect(),
            },
            Self::LabelValue => {
                let why = "a valid label must be an empty string or consist of alphanumeric \
                     characters, '-', '_' or '.', and must start and end with an alphanumeric \
                     character (e.g. 'MyValue',  or 'my_value',  or '12345', regex used for \
                     validation is '(([A-Za-z0-9][-A-Za-z0-9_.]*)?[A-Za-z0-9])?')";
                let good = text.is_empty() || is_name_part(text);
                longer(text, 63)
                    .into_iter()
                    .chain(unless(good, why))
                    .collect()
            }
            Self::QualifiedName => {
                let mut why = Vec::new();
                let name = match text.split_once('/') {
                    None => text,
                    Some((_, name)) if name.contains('/') => {
                        return vec![format!(
                            "a qualified name {NAME_PART} with an optional DNS subdomain prefix \
                             and '/' (e.g. 'example.com/MyName')"
                        )];
                    }
                    Some(("", name)) => {
                        why.push("prefix part must be non-empty".to_string());
                        name
                    }
                    Some((prefix, name)) => {
                        let broken = Self::Subdomain.broken_by(prefix);
                        why.extend(broken.into_iter().map(|why| format!("prefix part {why}")));
                        name
                    }
                };
                if name.is_empty() {
                    why.push("name part must be non-empty".into());
                } else if let Some(long) = longer(name, 63) {
                    why.push(format!("name part {long}"));
                }
                if !is_name_part(name) {
                    why.push(format!("name part {NAME_PART}"));
                }
                why
            }
            Self::ConfigKey => {
                let why =
                    "a valid config key must consist of alphanumeric characters, '-', '_' or \
                     '.' (e.g. 'key.name',  or 'KEY_NAME',  or 'key-name', regex used for \
                     validation is '[-._a-zA-Z0-9]+')";
                let good = !text.is_empty()
                    && text
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
                let special = match text {
                    "." => Some("must not be '.'".to_string()),
                    ".." => Some("must not be '..'".into()),
                    _ if text.starts_with("..") => Some("must not start with '..'".into()),
                    _ => None,
                };
                longer(text, 253)
                    .into_iter()
                    .chain(unless(good, why))
                    .chain(special)
                    .collect()
            }
            Self::PortName => {
                let plain = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-';
                let mut why = Vec::new();
                if text.len() > 15 {
                    why.push("must be no more than 15 characters".to_string());
                }
                if !text.bytes().all(plain) {
                    why.push(
                        "must contain only alpha-numeric characters (a-z, 0-9), and hyphens (-)"
                            .into(),
                    );
                }
                if !text.bytes().any(|c| c.is_ascii_lowercase()) {
                    why.push("must contain at least one letter (a-z)".into());
                }
                if text.contains("--") {
                    why.push("must not contain consecutive hyphens".into());
                }
                if text.starts_with('-') || text.ends_with('-') {
                    why.push("must not begin or end with a hyphen".into());
                }
                why
            }
            Self::Environment => {
                let why = "a valid environment variable name must consist only of printable ASCII \
                     characters other than '='";
                let good = !text.is_empty()
                    && text
                        .bytes()
                        .all(|c| (b' '..=b'~').contains(&c) && c != b'=');
                unless(good, why).into_iter().collect()
            }
        }
    }
}

/// Checks a new object, or the new state of one.
pub fn validate(object: &Value, kind: &Kind) -> Errors {
    let mut errors = Errors::default();
    metadata(&mut errors, object, kind);
    let spec = object.get("spec").unwrap_or(&Value::Null);
    match kind.kind {
        "Pod" => pod_spec(&mut errors, "spec", spec),
        "Deployment" | "ReplicaSet" | "StatefulSet" | "DaemonSet" => {
            workload(&mut errors, spec, kind)
        }
        "Job" => job_spec(&mut errors, "spec", spec),
        "CronJob" => {
            schedule(&mut errors, spec);
            errors.one_of(
                "spec",
                spec,
                "concurrencyPolicy",
                &["Allow", "Forbid", "Replace"],
            );
            errors.not_negative(
                "spec",
                spec,
                &[
                    "startingDeadlineSeconds",
                    "successfulJobsHistoryLimit",
                    "failedJobsHistoryLimit",
                ],
            );
            let job = at(spec, &["jobTemplate", "spec"]).unwrap_or(&Value::Null);
            job_spec(&mut errors, "spec.jobTemplate.spec", job);
        }
        "Service" => service(&mut errors, spec),
        "ConfigMap" => {
            for (key, _) in entries(object, &["data"]) {
                errors.name(format!("data[{key}]"), key, Rule::ConfigKey);
                if at(object, &["binaryData", key]).is_some() {
                    let why = format!("duplicate of key present in data: {key}");
                    errors.invalid(format!("data[{key}]"), &key.as_str().into(), &why);
                }
            }
            for (key, _) in entries(object, &["binaryData"]) {
                errors.name(format!("binaryData[{key}]"), key, Rule::ConfigKey);
            }
            size(&mut errors, object, &["data", "binaryData"]);
        }
        "Secret" => {
            for (key, _) in entries(object, &["data"]) {
                errors.name(format!("data[{key}]"), key, Rule::ConfigKey);
            }
            size(&mut errors, object, &["data"]);
            secret_keys(&mut errors, object);
        }
        "PersistentVolumeClaim" => claim_spec(&mut errors, "spec", spec),
        "PersistentVolume" => volume(&mut errors, spec),
        "Ingress" => ingress(&mut errors, spec),
        "NetworkPolicy" => network_policy(&mut errors, spec),
        "Role" | "ClusterRole" => rules(&mut errors, object, kind),
        "RoleBinding" | "ClusterRoleBinding" => binding(&mut errors, object, kind),
        "Lease" => lease(&mut errors, spec),
        "EndpointSlice" => endpoint_slice(&mut errors, object),
        "PodDisruptionBudget" => disruption_budget(&mut errors, spec),
        "ControllerRevision" => {
            match object.get("data") {
                Some(Value::Object(_)) => {}
                None | Some(Value::Null) => errors.required("data", "data is mandatory"),
                Some(_) => errors.required("data", "data must be a valid JSON object"),
            }
            if let Some(revision) = object.get("revision") {
                if revision.as_i64().is_some_and(|n| n < 0) {
                    errors.invalid("revision", revision, NOT_NEGATIVE);
                }
            }
        }
        "ReplicationController" => replication_controller(&mut errors, spec),
        "CSINode" => csi_node(&mut errors, spec),
        "Event" => event(&mut errors, object, kind),
        "Namespace" => {
            for (index, finalizer) in items(spec, &["finalizers"]).iter().enumerate() {
                let name = finalizer.as_str().unwrap_or_default();
                let field = format!("spec.finalizers[{index}]");
                errors.name(field.clone(), name, Rule::QualifiedName);
                let standard = matches!(name, "kubernetes" | "orphan" | "foregroundDeletion");
                if !name.contains('/') && !standard {
                    let why = "name is neither a standard finalizer name nor is it fully qualified";
                    errors.invalid(field, finalizer, why);
                }
            }
        }
        "StorageClass" => {
            if text(object, &["provisioner"]).is_empty() {
                errors.required("provisioner", "");
            }
            errors.one_of("", object, "reclaimPolicy", &["Delete", "Retain"]);
            errors.one_of(
                "",
                object,
                "volumeBindingMode",
                &["Immediate", "WaitForFirstConsumer"],
            );
        }
        _ => {}
    }
    errors
}

/// An object that is to go waits for what it has, and for nothing more.
fn no_new_finalizers(errors: &mut Errors, old: &Value, new: &Value) {
    if at(old, &["metadata", "deletionTimestamp"]).is_some() {
        let before: HashSet<&Value> = items(old, &["metadata", "finalizers"]).iter().collect();
        let added: Vec<String> = items(new, &["metadata", "finalizers"])
            .iter()
            .filter(|finalizer| !before.contains(finalizer))
            .map(shown)
            .collect();
        if !added.is_empty() {
            errors.forbidden(
                "metadata.finalizers",
                &format!(
                    "no new finalizers can be added if the object is being deleted, found new \
                     finalizers []string{{{}}}",
                    added.join(", ")
                ),
            );
        }
    }
}

/// Checks the change from `old` to `new`, both whole objects.
pub fn validate_update(old: &Value, new: &Value, kind: &Kind) -> Errors {
    let mut errors = Errors::default();
    no_new_finalizers(&mut errors, old, new);
    let mut now = validate(new, kind);
    if kind.kind == "EndpointSlice" && old.get("endpoints") == new.get("endpoints") {
        // They were good enough once.
        now.0.retain(|error| !error.field.starts_with("endpoints"));
    }
    let room = MOST - errors.0.len();
    errors.0.extend(now.0.into_iter().take(room));
    let none = Value::Null;
    let spec = |object: &'_ Value| object.get("spec").cloned().unwrap_or(Value::Null);
    let (old_spec, new_spec) = (spec(old), spec(new));
    match kind.kind {
        "Deployment" | "ReplicaSet" | "DaemonSet" => {
            errors.immutable("spec", &old_spec, &new_spec, "selector");
        }
        "StatefulSet" => {
            let fixed = |spec: &Value| {
                let mut spec = spec.clone();
                for field in [
                    "replicas",
                    "ordinals",
                    "template",
                    "updateStrategy",
                    "revisionHistoryLimit",
                    "persistentVolumeClaimRetentionPolicy",
                    "minReadySeconds",
                ] {
                    super::json::set(&mut spec, &[field], None);
                }
                spec
            };
            if fixed(&old_spec) != fixed(&new_spec) {
                errors.forbidden(
                    "spec",
                    "updates to statefulset spec for fields other than 'replicas', 'ordinals', \
                     'template', 'updateStrategy', 'revisionHistoryLimit', \
                     'persistentVolumeClaimRetentionPolicy' and 'minReadySeconds' are forbidden",
                );
            }
        }
        "Job" => {
            for field in [
                "selector",
                "completionMode",
                "podFailurePolicy",
                "backoffLimitPerIndex",
                "managedBy",
                "successPolicy",
            ] {
                errors.immutable("spec", &old_spec, &new_spec, field);
            }
            // A job that is suspended and has not started can still be placed.
            let suspended =
                old_spec["suspend"] == true && at(old, &["status", "startTime"]).is_none();
            if !suspended {
                errors.immutable("spec", &old_spec, &new_spec, "template");
            }
            if old_spec["completionMode"] != "Indexed" {
                errors.immutable("spec", &old_spec, &new_spec, "completions");
            }
        }
        "Pod" => pod_update(&mut errors, &old_spec, &new_spec),
        "Service" => {
            // An address belongs to a service until it becomes an external name.
            let old_ip = text(&old_spec, &["clusterIP"]);
            let new_ip = text(&new_spec, &["clusterIP"]);
            let external = |spec: &Value| text(spec, &["type"]) == "ExternalName";
            if !external(&old_spec)
                && !external(&new_spec)
                && !old_ip.is_empty()
                && old_ip != new_ip
            {
                let ips = new_spec.get("clusterIPs").unwrap_or(&none);
                errors.invalid("spec.clusterIPs[0]", ips, "may not change once set");
            }
        }
        "EndpointSlice" => {
            if old.get("addressType") != new.get("addressType") {
                let value = new.get("addressType").unwrap_or(&none);
                errors.invalid("addressType", value, "field is immutable");
            }
        }
        "ControllerRevision" => {
            if old.get("data") != new.get("data") {
                let value = new.get("data").unwrap_or(&none);
                errors.invalid("data", value, "field is immutable");
            }
        }
        "CSINode" => {
            // Only how many volumes a driver can have may change.
            let fixed = |driver: &Value| {
                let mut driver = driver.clone();
                super::json::set(&mut driver, &["allocatable"], None);
                driver
            };
            let drivers = items(&new_spec, &["drivers"]).iter();
            let now: HashMap<&str, &Value> =
                drivers.map(|one| (text(one, &["name"]), one)).collect();
            for old in items(&old_spec, &["drivers"]) {
                let new = now.get(text(old, &["name"]));
                if let Some(new) = new.filter(|new| fixed(old) != fixed(new)) {
                    errors.invalid("spec.drivers", new, "field is immutable");
                }
            }
        }
        "Event" if kind.group == super::events::GROUP => event_update(&mut errors, old, new, kind),
        "ConfigMap" | "Secret" if old.get("immutable") == Some(&Value::Bool(true)) => {
            const WHY: &str = "field is immutable when `immutable` is set";
            if new.get("immutable") != Some(&Value::Bool(true)) {
                errors.forbidden("immutable", WHY);
            }
            for field in ["data", "binaryData"] {
                if old.get(field) != new.get(field) {
                    errors.forbidden(field, WHY);
                }
            }
        }
        "PersistentVolumeClaim" => claim_update(&mut errors, old, &old_spec, &new_spec),
        "RoleBinding" | "ClusterRoleBinding" => {
            let new_ref = new.get("roleRef").unwrap_or(&none);
            if old.get("roleRef") != Some(new_ref) {
                // As the internal type of Kubernetes is written, without tags.
                let value = format!(
                    "{{\"APIGroup\":{},\"Kind\":{},\"Name\":{}}}",
                    new_ref["apiGroup"], new_ref["kind"], new_ref["name"]
                );
                errors.add(
                    "roleRef",
                    "FieldValueInvalid",
                    format!("Invalid value: {value}: cannot change roleRef"),
                );
            }
        }
        "StorageClass" => {
            for field in ["parameters", "provisioner", "reclaimPolicy"] {
                if old.get(field) != new.get(field) {
                    errors.forbidden(field, &format!("updates to {field} are forbidden."));
                }
            }
            if old.get("volumeBindingMode") != new.get("volumeBindingMode") {
                let value = new.get("volumeBindingMode").unwrap_or(&none);
                errors.invalid("volumeBindingMode", value, "field is immutable");
            }
        }
        _ => {}
    }
    if matches!(kind.kind, "Secret") && old.get("type") != new.get("type") {
        errors.invalid(
            "type",
            new.get("type").unwrap_or(&none),
            "field is immutable",
        );
    }
    errors
}

/// Checks a status that somebody writes; most of them can say what they want.
pub fn validate_status(old: &Value, object: &Value, kind: &Kind) -> Errors {
    let mut errors = Errors::default();
    no_new_finalizers(&mut errors, old, object);
    metadata(&mut errors, object, kind);
    let status = object.get("status").unwrap_or(&Value::Null);
    match kind.kind {
        "PodDisruptionBudget" => errors.not_negative(
            "status",
            status,
            &[
                "disruptionsAllowed",
                "currentHealthy",
                "desiredHealthy",
                "expectedPods",
            ],
        ),
        "ReplicationController" => {
            const COUNTS: &[&str] = &["fullyLabeledReplicas", "readyReplicas", "availableReplicas"];
            errors.not_negative("status", status, &["replicas"]);
            errors.not_negative("status", status, COUNTS);
            errors.not_negative("status", status, &["observedGeneration"]);
            let count = |field: &str| status.get(field).and_then(Value::as_i64).unwrap_or(0);
            for field in COUNTS {
                if count(field) > count("replicas") {
                    let why = "cannot be greater than status.replicas";
                    errors.invalid(format!("status.{field}"), &status[*field], why);
                }
            }
            if count("availableReplicas") > count("readyReplicas") {
                let (field, value) = ("status.availableReplicas", &status["availableReplicas"]);
                errors.invalid(field, value, "cannot be greater than readyReplicas");
            }
        }
        _ => {}
    }
    errors
}

const NOT_NEGATIVE: &str = "must be greater than or equal to 0";

/// `pkg/apis/coordination/validation`.
fn lease(errors: &mut Errors, spec: &Value) {
    if let Some(seconds) = spec.get("leaseDurationSeconds") {
        if seconds.as_i64().is_some_and(|n| n <= 0) {
            errors.invalid(
                "spec.leaseDurationSeconds",
                seconds,
                "must be greater than 0",
            );
        }
    }
    errors.not_negative("spec", spec, &["leaseTransitions"]);
}

/// `pkg/apis/discovery/validation`.
fn endpoint_slice(errors: &mut Errors, object: &Value) {
    let kind = text(object, &["addressType"]);
    if kind.is_empty() {
        errors.required("addressType", "");
    } else {
        errors.one_of("", object, "addressType", &["FQDN", "IPv4", "IPv6"]);
    }
    let too_many = |errors: &mut Errors, field: &str, count: usize, most: usize| {
        if count > most {
            let why = format!("Too many: {count}: must have at most {most} items");
            errors.add(field, "FieldValueTooMany", why);
        }
        count > most
    };
    let ports = items(object, &["ports"]);
    if !too_many(errors, "ports", ports.len(), 20_000) {
        let mut names = BTreeSet::new();
        for (index, port) in ports.iter().enumerate() {
            let (path, name) = (format!("ports[{index}]"), text(port, &["name"]));
            if !name.is_empty() {
                errors.name(format!("{path}.name"), name, Rule::Label);
            }
            if !names.insert(name) {
                errors.duplicate(format!("{path}.name"), &name.into());
            }
            errors.one_of(&path, port, "protocol", PROTOCOLS);
            if let Some(protocol) = port.get("appProtocol").and_then(Value::as_str) {
                errors.name(format!("{path}.appProtocol"), protocol, Rule::QualifiedName);
            }
        }
    }
    let endpoints = items(object, &["endpoints"]);
    if too_many(errors, "endpoints", endpoints.len(), 1000) {
        return;
    }
    for (index, endpoint) in endpoints.iter().enumerate() {
        let path = format!("endpoints[{index}]");
        let addresses = items(endpoint, &["addresses"]);
        let field = format!("{path}.addresses");
        if addresses.is_empty() {
            errors.required(field.clone(), "must contain at least 1 address");
        }
        too_many(errors, &field, addresses.len(), 100);
        for (index, address) in addresses.iter().enumerate() {
            let one = format!("{field}[{index}]");
            endpoint_address(errors, kind, &field, one, address);
        }
        if let Some(node) = endpoint.get("nodeName").and_then(Value::as_str) {
            errors.name(format!("{path}.nodeName"), node, Rule::Subdomain);
        }
        if let Some(name) = endpoint.get("hostname").and_then(Value::as_str) {
            errors.name(format!("{path}.hostname"), name, Rule::Label);
        }
        for (list, rule) in [
            ("forZones", Rule::LabelValue),
            ("forNodes", Rule::Subdomain),
        ] {
            let hints = items(endpoint, &["hints", list]);
            let field = format!("{path}.hints.{list}");
            if too_many(errors, &field, hints.len(), 8) {
                continue;
            }
            let mut names = BTreeSet::new();
            for (index, hint) in hints.iter().enumerate() {
                let (field, name) = (format!("{field}[{index}].name"), text(hint, &["name"]));
                if !names.insert(name) {
                    errors.duplicate(field.clone(), &name.into());
                }
                errors.name(field, name, rule);
            }
        }
    }
}

fn endpoint_address(errors: &mut Errors, kind: &str, all: &str, one: String, address: &Value) {
    use std::net::IpAddr;
    let written = address.as_str().unwrap_or_default();
    if kind == "FQDN" {
        let name = written.strip_suffix('.').unwrap_or(written);
        errors.name(one.clone(), name, Rule::Subdomain);
        if name.split('.').count() < 2 {
            let why = "should be a domain with at least two segments separated by dots";
            errors.invalid(one, address, why);
        }
        return;
    }
    if !matches!(kind, "IPv4" | "IPv6") {
        return;
    }
    let Ok(ip) = written.parse::<IpAddr>() else {
        let why = "must be a valid IP address, (e.g. 10.9.8.7 or 2001:db8::ffff)";
        errors.invalid(one, address, why);
        return;
    };
    if ip.is_ipv4() != (kind == "IPv4") {
        errors.invalid(all, address, &format!("must be an {kind} address"));
    }
    // Nothing that means the node itself.
    let link_local = match ip {
        IpAddr::V4(ip) => ip.is_link_local(),
        IpAddr::V6(ip) => ip.segments()[0] & 0xffc0 == 0xfe80,
    };
    let link_local_multicast = match ip {
        IpAddr::V4(ip) => ip.octets()[..3] == [224, 0, 0],
        IpAddr::V6(ip) => ip.segments()[0] & 0xff0f == 0xff02,
    };
    for (is, why) in [
        (
            ip.is_unspecified(),
            format!("may not be unspecified ({written})"),
        ),
        (
            ip.is_loopback(),
            "may not be in the loopback range (127.0.0.0/8, ::1/128)".to_string(),
        ),
        (
            link_local,
            "may not be in the link-local range (169.254.0.0/16, fe80::/10)".to_string(),
        ),
        (
            link_local_multicast,
            "may not be in the link-local multicast range (224.0.0.0/24, ff02::/10)".to_string(),
        ),
    ] {
        if is {
            errors.invalid(one.clone(), address, &why);
        }
    }
}

/// `pkg/apis/policy/validation`.
fn disruption_budget(errors: &mut Errors, spec: &Value) {
    let given = |field: &str| spec.get(field).filter(|value| !value.is_null());
    let limits = ["minAvailable", "maxUnavailable"];
    if limits.iter().all(|field| given(field).is_some()) {
        let why = "minAvailable and maxUnavailable cannot be both set";
        errors.invalid("spec", spec, why);
    }
    for field in limits {
        let Some(value) = given(field) else { continue };
        let path = format!("spec.{field}");
        let Some(share) = value.as_str() else {
            errors.not_negative("spec", spec, &[field]);
            continue;
        };
        let digits = share.strip_suffix('%').unwrap_or_default();
        if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
            errors.invalid(path, value, WRONG_SHARE);
        } else if !digits.parse::<u64>().is_ok_and(|share| share <= 100) {
            errors.invalid(path, value, "must not be greater than 100%");
        }
    }
    if let Some(chosen) = given("selector") {
        selector(errors, "spec.selector", chosen);
    }
    errors.one_of(
        "spec",
        spec,
        "unhealthyPodEvictionPolicy",
        &["AlwaysAllow", "IfHealthyBudget"],
    );
}

/// `ValidateReplicationControllerSpec`.
fn replication_controller(errors: &mut Errors, spec: &Value) {
    errors.not_negative("spec", spec, &["minReadySeconds", "replicas"]);
    let chosen = spec.get("selector").filter(|selector| {
        selector
            .as_object()
            .is_some_and(|labels| !labels.is_empty())
    });
    if chosen.is_none() {
        errors.required("spec.selector", "");
    }
    let Some(pod) = spec.get("template").filter(|pod| !pod.is_null()) else {
        errors.required("spec.template", "");
        return;
    };
    let empty = Value::Object(Default::default());
    let labels = at(pod, &["metadata", "labels"]).unwrap_or(&empty);
    if let Some(chosen) = chosen {
        if !selects(&serde_json::json!({ "matchLabels": chosen }), labels) {
            let why = "`selector` does not match template `labels`";
            errors.invalid("spec.template.metadata.labels", labels, why);
        }
    }
    template(errors, "spec.template", pod);
    errors.one_of(
        "spec.template.spec",
        &pod["spec"],
        "restartPolicy",
        &["Always"],
    );
}

/// `ValidateCSINode`.
fn csi_node(errors: &mut Errors, spec: &Value) {
    let mut names = BTreeSet::new();
    for (index, driver) in items(spec, &["drivers"]).iter().enumerate() {
        let path = format!("spec.drivers[{index}]");
        let (name, id) = (text(driver, &["name"]), text(driver, &["nodeID"]));
        if name.is_empty() {
            errors.required(format!("{path}.name"), "");
        }
        if name.len() > 63 {
            let why = "Too long: may not be more than 63 bytes".to_string();
            errors.add(format!("{path}.name"), "FieldValueTooLong", why);
        }
        errors.name(
            format!("{path}.name"),
            &name.to_lowercase(),
            Rule::Subdomain,
        );
        if id.is_empty() {
            errors.required(format!("{path}.nodeID"), "");
        } else if id.len() > 256 {
            let why = "must be 256 characters or less";
            errors.invalid(format!("{path}.nodeID"), &id.into(), why);
        }
        if let Some(limits) = driver.get("allocatable") {
            errors.not_negative(&format!("{path}.allocatable"), limits, &["count"]);
        }
        if !names.insert(name) {
            errors.duplicate(format!("{path}.name"), &name.into());
        }
        let mut keys = BTreeSet::new();
        for key in items(driver, &["topologyKeys"]) {
            let name = key.as_str().unwrap_or_default();
            if name.is_empty() {
                errors.required(path.clone(), "");
            }
            if !keys.insert(name) {
                errors.duplicate(path.clone(), key);
            }
            errors.name(path.clone(), name, Rule::QualifiedName);
        }
    }
}

/// `pkg/apis/core/validation/events.go`. The fields have the names of the core
/// group in what it says, but for one.
fn event(errors: &mut Errors, object: &Value, kind: &Kind) {
    let is_new = kind.group == super::events::GROUP;
    let object = &super::events::to_stored(object.clone(), kind);
    let namespace = text(object, &["metadata", "namespace"]);
    let about = text(object, &["involvedObject", "namespace"]);
    let controller_field = if is_new {
        "reportingController"
    } else {
        "reportingComponent"
    };
    let has = |field: &str| object.get(field).is_some_and(|value| !value.is_null());
    let other = |errors: &mut Errors| {
        let why = "does not match event.namespace";
        errors.invalid("involvedObject.namespace", &about.into(), why);
    };
    if has("eventTime") {
        if about.is_empty() && !matches!(namespace, "default" | "kube-system") {
            other(errors);
        }
        let controller = text(object, &["reportingComponent"]);
        if controller.is_empty() {
            errors.required(controller_field, "");
        }
        errors.name(controller_field, controller, Rule::QualifiedName);
        for (field, most) in [
            ("reportingInstance", 128),
            ("action", 128),
            ("reason", 128),
            ("message", 1024),
        ] {
            let value = text(object, &[field]);
            if value.is_empty() && field != "message" {
                errors.required(field, "");
            }
            if value.len() > most {
                let why = format!("can have at most {most} characters");
                errors.invalid(field, &"".into(), &why);
            }
        }
    } else if about.is_empty() && !matches!(namespace, "" | "default")
        || !about.is_empty() && about != namespace
    {
        other(errors);
    }
}

/// What a new event of the newer group has to have beside that.
fn new_event(errors: &mut Errors, object: &Value) {
    let has = |field: &str| object.get(field).is_some_and(|value| !value.is_null());
    series(errors, object);
    if !has("eventTime") {
        errors.required("eventTime", "");
    }
    let kind = text(object, &["type"]);
    if !matches!(kind, "Normal" | "Warning") {
        errors.invalid("type", &"".into(), &format!("has invalid value: {kind}"));
    }
    let source = ["component", "host"]
        .iter()
        .any(|field| !text(object, &["source", field]).is_empty());
    let count = object.get("count").is_some_and(|count| *count != 0);
    for (is_set, field) in [
        (has("firstTimestamp"), "firstTimestamp"),
        (has("lastTimestamp"), "lastTimestamp"),
        (count, "count"),
        (source, "source"),
    ] {
        if is_set {
            errors.invalid(field, &"".into(), "needs to be unset");
        }
    }
}

fn series(errors: &mut Errors, event: &Value) {
    let Some(series) = event.get("series").filter(|series| !series.is_null()) else {
        return;
    };
    if series["count"].as_i64().unwrap_or_default() < 2 {
        errors.invalid("series.count", &"".into(), "should be at least 2");
    }
    if series["lastObservedTime"].is_null() {
        errors.required("series.lastObservedTime", "");
    }
}

/// Of an event of the newer group only the series and the metadata change.
fn event_update(errors: &mut Errors, old: &Value, new: &Value, kind: &Kind) {
    let core = |event: &Value| super::events::to_stored(event.clone(), kind);
    let (old, new) = (core(old), core(new));
    if old.get("series") != new.get("series") {
        series(errors, &new);
    }
    for (field, name) in [
        ("involvedObject", "involvedObject"),
        ("reason", "reason"),
        ("message", "message"),
        ("source", "source"),
        ("firstTimestamp", "firstTimestamp"),
        ("lastTimestamp", "lastTimestamp"),
        ("count", "count"),
        ("type", "type"),
        ("eventTime", "eventTime"),
        ("action", "action"),
        ("related", "related"),
        ("reportingComponent", "reportingController"),
        ("reportingInstance", "reportingInstance"),
    ] {
        if old.get(field) != new.get(field) {
            let value = new.get(field).unwrap_or(&Value::Null);
            errors.invalid(name, value, "field is immutable");
        }
    }
}

/// Checks an object that is not there yet, beside [`validate`].
pub fn validate_new(object: &Value, kind: &Kind) -> Errors {
    let mut errors = validate(object, kind);
    if kind.group == super::events::GROUP {
        new_event(&mut errors, &super::events::to_stored(object.clone(), kind));
    }
    errors
}

fn metadata(errors: &mut Errors, object: &Value, kind: &Kind) {
    let rule = match kind.kind {
        "Namespace" | "StatefulSet" => Rule::Label,
        "Service" => Rule::ServiceName,
        _ if kind.group == RBAC => Rule::PathSegment,
        _ => Rule::Subdomain,
    };
    let name = text(object, &["metadata", "name"]);
    if name.is_empty() {
        errors.required("metadata.name", "name or generateName is required");
    } else if kind.kind != "Event" || kind.group == super::events::GROUP {
        errors.name("metadata.name", name, rule);
    }
    if kind.kind == "CronJob" && name.len() > 52 {
        errors.invalid(
            "metadata.name",
            &name.into(),
            "must be no more than 52 characters",
        );
    }
    labels(
        errors,
        "metadata.labels",
        object.pointer("/metadata/labels"),
    );
    annotations(
        errors,
        "metadata.annotations",
        object.pointer("/metadata/annotations"),
    );
    for (index, owner) in items(object, &["metadata", "ownerReferences"])
        .iter()
        .enumerate()
    {
        for field in ["apiVersion", "kind", "name", "uid"] {
            if text(owner, &[field]).is_empty() {
                let field = format!("metadata.ownerReferences[{index}].{field}");
                errors.invalid(field, &"".into(), "must not be empty");
            }
        }
    }
    for finalizer in items(object, &["metadata", "finalizers"]) {
        errors.name(
            "metadata.finalizers",
            finalizer.as_str().unwrap_or_default(),
            Rule::QualifiedName,
        );
    }
}

fn labels(errors: &mut Errors, path: &str, labels: Option<&Value>) {
    for (key, value) in labels.and_then(Value::as_object).into_iter().flatten() {
        errors.name(path, key, Rule::QualifiedName);
        errors.name(path, value.as_str().unwrap_or_default(), Rule::LabelValue);
    }
}

fn annotations(errors: &mut Errors, path: &str, annotations: Option<&Value>) {
    const MOST: usize = 256 * 1024;
    let mut size = 0;
    for (key, value) in annotations.and_then(Value::as_object).into_iter().flatten() {
        errors.name(path, &key.to_lowercase(), Rule::QualifiedName);
        size += key.len() + value.as_str().unwrap_or_default().len();
    }
    if size > MOST {
        let message = format!("Too long: may not be more than {MOST} bytes");
        errors.add(path, "FieldValueTooLong", message);
    }
}

/// All the data of a secret or a config map together.
fn size(errors: &mut Errors, object: &Value, fields: &[&str]) {
    const MOST: usize = 1024 * 1024;
    let size: usize = fields
        .iter()
        .flat_map(|field| entries(object, &[field]).map(move |(_, value)| (field, value)))
        .map(|(field, value)| {
            let text = value.as_str().unwrap_or_default();
            let encoded = *field == "binaryData" || object.get("type").is_some();
            if encoded {
                text.len() / 4 * 3
            } else {
                text.len()
            }
        })
        .sum();
    if size > MOST {
        let field = if object.get("type").is_some() {
            "data"
        } else {
            ""
        };
        errors.add(
            field,
            "FieldValueTooLong",
            format!("Too long: may not be more than {MOST} bytes"),
        );
    }
}

/// The keys that a type of secret has to have.
fn secret_keys(errors: &mut Errors, object: &Value) {
    let keys: &[&str] = match text(object, &["type"]) {
        "kubernetes.io/tls" => &["tls.crt", "tls.key"],
        "kubernetes.io/dockerconfigjson" => &[".dockerconfigjson"],
        "kubernetes.io/dockercfg" => &[".dockercfg"],
        "kubernetes.io/ssh-auth" => &["ssh-privatekey"],
        _ => &[],
    };
    for key in keys {
        if at(object, &["data", key]).is_none() {
            errors.required(format!("data[{key}]"), "");
        }
    }
}

fn is_blank(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        _ => false,
    }
}

const WRONG_SHARE: &str = "a valid percent string must be a numeric string followed by an ending \
     '%' (e.g. '1%',  or '93%', regex used for validation is '[0-9]+%')";
const PROTOCOLS: &[&str] = &["SCTP", "TCP", "UDP"];

/// The fields of a pod, or of the template of one, at `path`.
fn pod_spec(errors: &mut Errors, path: &str, spec: &Value) {
    let mut volumes = BTreeSet::new();
    for (index, volume) in items(spec, &["volumes"]).iter().enumerate() {
        let path = format!("{path}.volumes[{index}]");
        let name = text(volume, &["name"]);
        if name.is_empty() {
            errors.required(format!("{path}.name"), "");
        } else {
            errors.name(format!("{path}.name"), name, Rule::Label);
            if !volumes.insert(name) {
                errors.duplicate(format!("{path}.name"), &name.into());
            }
        }
        let sources: Vec<&String> = volume
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| k)
            .filter(|k| *k != "name")
            .collect();
        for source in sources.iter().skip(1) {
            errors.forbidden(
                format!("{path}.{source}"),
                "may not specify more than 1 volume type",
            );
        }
        for (source, field) in [
            ("secret", "secretName"),
            ("configMap", "name"),
            ("hostPath", "path"),
            ("persistentVolumeClaim", "claimName"),
        ] {
            if volume
                .get(source)
                .is_some_and(|source| is_blank(source.get(field)))
            {
                errors.required(format!("{path}.{source}.{field}"), "");
            }
        }
    }

    let mut names = BTreeSet::new();
    let host_network = spec.get("hostNetwork") == Some(&Value::Bool(true));
    if items(spec, &["containers"]).is_empty() {
        errors.required(format!("{path}.containers"), "");
    }
    for list in ["containers", "initContainers"] {
        let mut port_names = BTreeSet::new();
        for (index, one) in items(spec, &[list]).iter().enumerate() {
            let path = format!("{path}.{list}[{index}]");
            let name = text(one, &["name"]);
            if name.is_empty() {
                errors.required(format!("{path}.name"), "");
            } else {
                errors.name(format!("{path}.name"), name, Rule::Label);
                if !names.insert(name) {
                    errors.duplicate(format!("{path}.name"), &name.into());
                }
            }
            container(errors, &path, one, &volumes, host_network);
            if list == "containers" {
                port_names.clear();
            }
            for (index, port) in items(one, &["ports"]).iter().enumerate() {
                let name = text(port, &["name"]);
                if !name.is_empty() && !port_names.insert(name) {
                    errors.duplicate(format!("{path}.ports[{index}].name"), &name.into());
                }
            }
            if list == "initContainers" && !is_blank(one.get("restartPolicy")) {
                errors.one_of(&path, one, "restartPolicy", &["Always"]);
            }
        }
    }
    let policy = spec.get("restartPolicy").unwrap_or(&Value::Null);
    if is_blank(Some(policy)) {
        errors.required(format!("{path}.restartPolicy"), "");
    } else {
        errors.one_of(
            path,
            spec,
            "restartPolicy",
            &["Always", "OnFailure", "Never"],
        );
    }
    errors.one_of(
        path,
        spec,
        "dnsPolicy",
        &["ClusterFirst", "ClusterFirstWithHostNet", "Default", "None"],
    );
    errors.not_negative(path, spec, &["terminationGracePeriodSeconds"]);
    if let Some(value) = spec.get("activeDeadlineSeconds") {
        if value
            .as_i64()
            .is_some_and(|n| !(1..=i64::from(i32::MAX)).contains(&n))
        {
            let why = "must be between 1 and 2147483647, inclusive";
            errors.invalid(format!("{path}.activeDeadlineSeconds"), value, why);
        }
    }
    labels(
        errors,
        &format!("{path}.nodeSelector"),
        spec.get("nodeSelector"),
    );
    for (field, rule) in [
        ("serviceAccountName", Rule::Subdomain),
        ("nodeName", Rule::Subdomain),
        ("hostname", Rule::Label),
        ("subdomain", Rule::Label),
        ("runtimeClassName", Rule::Subdomain),
        ("priorityClassName", Rule::Subdomain),
    ] {
        let name = text(spec, &[field]);
        if !name.is_empty() {
            errors.name(format!("{path}.{field}"), name, rule);
        }
    }
    for (index, toleration) in items(spec, &["tolerations"]).iter().enumerate() {
        let path = format!("{path}.tolerations[{index}]");
        let operator = text(toleration, &["operator"]);
        let key = text(toleration, &["key"]);
        if key.is_empty() && operator != "Exists" {
            let why =
                "operator must be Exists when `key` is empty, which means \"match all values \
                 and all keys\"";
            errors.invalid(format!("{path}.operator"), &operator.into(), why);
        } else if !key.is_empty() {
            errors.name(format!("{path}.key"), key, Rule::QualifiedName);
        }
        match operator {
            "" | "Equal" => {}
            "Exists" => {
                if let Some(value) = toleration.get("value") {
                    let why = "value must be empty when `operator` is 'Exists'";
                    errors.invalid(format!("{path}.operator"), value, why);
                }
            }
            _ => errors.one_of(&path, toleration, "operator", &["Equal", "Exists"]),
        }
        if !text(toleration, &["effect"]).is_empty() {
            errors.one_of(
                &path,
                toleration,
                "effect",
                &["NoSchedule", "PreferNoSchedule", "NoExecute"],
            );
        }
        if toleration.get("tolerationSeconds").is_some()
            && text(toleration, &["effect"]) != "NoExecute"
        {
            let why = "effect must be 'NoExecute' when `tolerationSeconds` is set";
            errors.invalid(
                format!("{path}.effect"),
                &text(toleration, &["effect"]).into(),
                why,
            );
        }
    }
}

fn port_range(errors: &mut Errors, field: String, port: &Value) {
    if port
        .as_i64()
        .is_some_and(|port| !(1..=65535).contains(&port))
    {
        errors.invalid(field, port, "must be between 1 and 65535, inclusive");
    }
}

/// The port of a probe: a number, or the name of one.
fn port_or_name(errors: &mut Errors, field: String, port: Option<&Value>) {
    match port {
        Some(Value::String(name)) => errors.name(field, name, Rule::PortName),
        Some(port) => port_range(errors, field, port),
        None => errors.invalid(field, &0.into(), "must be between 1 and 65535, inclusive"),
    }
}

fn container(
    errors: &mut Errors,
    path: &str,
    one: &Value,
    volumes: &BTreeSet<&str>,
    host_network: bool,
) {
    let image = text(one, &["image"]);
    if image.is_empty() {
        errors.required(format!("{path}.image"), "");
    } else if image.trim() != image {
        errors.invalid(
            format!("{path}.image"),
            &image.into(),
            "must not have leading or trailing whitespace",
        );
    }
    for (index, port) in items(one, &["ports"]).iter().enumerate() {
        let path = format!("{path}.ports[{index}]");
        let name = text(port, &["name"]);
        if !name.is_empty() {
            errors.name(format!("{path}.name"), name, Rule::PortName);
        }
        match port.get("containerPort") {
            None => errors.required(format!("{path}.containerPort"), ""),
            Some(port) if *port == 0 => errors.required(format!("{path}.containerPort"), ""),
            Some(port) => port_range(errors, format!("{path}.containerPort"), port),
        }
        if let Some(host) = port.get("hostPort").filter(|host| **host != 0) {
            port_range(errors, format!("{path}.hostPort"), host);
            if host_network && Some(host) != port.get("containerPort") {
                let why = "must match `hostPort` when `hostNetwork` is true";
                let number = port.get("containerPort").unwrap_or(&Value::Null);
                errors.invalid(format!("{path}.containerPort"), number, why);
            }
        }
        errors.one_of(&path, port, "protocol", PROTOCOLS);
    }
    for (index, variable) in items(one, &["env"]).iter().enumerate() {
        let path = format!("{path}.env[{index}]");
        let name = text(variable, &["name"]);
        if name.is_empty() {
            errors.required(format!("{path}.name"), "");
        } else {
            errors.name(format!("{path}.name"), name, Rule::Environment);
        }
        let Some(source) = variable.get("valueFrom").and_then(Value::as_object) else {
            continue;
        };
        if !text(variable, &["value"]).is_empty() {
            let why = "may not be specified when `value` is not empty";
            errors.invalid(format!("{path}.valueFrom"), &"".into(), why);
        }
        if source.is_empty() {
            let why = "must specify one of: `fieldRef`, `resourceFieldRef`, `configMapKeyRef` or \
                 `secretKeyRef`";
            errors.invalid(format!("{path}.valueFrom"), &"".into(), why);
        } else if source.len() > 1 {
            let why = "may not have more than one field specified at a time";
            errors.invalid(format!("{path}.valueFrom"), &"".into(), why);
        }
        for (kind, source) in source {
            if kind.ends_with("KeyRef") && text(source, &["key"]).is_empty() {
                errors.required(format!("{path}.valueFrom.{kind}.key"), "");
            }
        }
    }
    let mut mounted = BTreeSet::new();
    for (index, mount) in items(one, &["volumeMounts"]).iter().enumerate() {
        let path = format!("{path}.volumeMounts[{index}]");
        let name = text(mount, &["name"]);
        if name.is_empty() {
            errors.required(format!("{path}.name"), "");
        } else if !volumes.contains(name) {
            errors.not_found(format!("{path}.name"), &name.into());
        }
        let mount_path = text(mount, &["mountPath"]);
        if mount_path.is_empty() {
            errors.required(format!("{path}.mountPath"), "");
        } else if !mounted.insert(mount_path) {
            errors.invalid(
                format!("{path}.mountPath"),
                &mount_path.into(),
                "must be unique",
            );
        }
    }
    for name in ["livenessProbe", "readinessProbe", "startupProbe"] {
        if let Some(probe) = one.get(name) {
            let path = format!("{path}.{name}");
            handler(errors, &path, probe);
            errors.not_negative(
                &path,
                probe,
                &[
                    "initialDelaySeconds",
                    "timeoutSeconds",
                    "periodSeconds",
                    "successThreshold",
                    "failureThreshold",
                ],
            );
            if name != "readinessProbe" && probe.get("successThreshold").is_some_and(|n| *n != 1) {
                let value = &probe["successThreshold"];
                errors.invalid(format!("{path}.successThreshold"), value, "must be 1");
            }
        }
    }
    for name in ["postStart", "preStop"] {
        if let Some(hook) = at(one, &["lifecycle", name]) {
            handler(errors, &format!("{path}.lifecycle.{name}"), hook);
        }
    }
    errors.one_of(
        path,
        one,
        "imagePullPolicy",
        &["Always", "IfNotPresent", "Never"],
    );
    errors.one_of(
        path,
        one,
        "terminationMessagePolicy",
        &["FallbackToLogsOnError", "File"],
    );
    resources(
        errors,
        &format!("{path}.resources"),
        one.get("resources").unwrap_or(&Value::Null),
    );
}

/// The one thing that a probe or a hook does.
fn handler(errors: &mut Errors, path: &str, probe: &Value) {
    let mut handlers = 0;
    for (name, action) in probe.as_object().into_iter().flatten() {
        match name.as_str() {
            "exec" => {
                if items(action, &["command"]).is_empty() {
                    errors.required(format!("{path}.exec.command"), "");
                }
            }
            "httpGet" => {
                if text(action, &["path"]).is_empty() {
                    errors.required(format!("{path}.httpGet.path"), "");
                }
                port_or_name(errors, format!("{path}.httpGet.port"), action.get("port"));
                errors.one_of(
                    &format!("{path}.httpGet"),
                    action,
                    "scheme",
                    &["HTTP", "HTTPS"],
                );
            }
            "tcpSocket" => {
                port_or_name(errors, format!("{path}.tcpSocket.port"), action.get("port"))
            }
            "grpc" => {
                port_range(
                    errors,
                    format!("{path}.grpc.port"),
                    action.get("port").unwrap_or(&Value::from(0)),
                );
            }
            "sleep" => {}
            _ => continue,
        }
        handlers += 1;
        if handlers > 1 {
            errors.forbidden(
                format!("{path}.{name}"),
                "may not specify more than 1 handler type",
            );
        }
    }
    if handlers == 0 {
        errors.required(path, "must specify a handler type");
    }
}

fn amount(value: &Value) -> Option<Quantity> {
    value.as_str().and_then(|text| Quantity::parse(text).ok())
}

/// The amounts that are asked for and allowed.
fn resources(errors: &mut Errors, path: &str, resources: &Value) {
    for list in ["limits", "requests"] {
        for (name, value) in entries(resources, &[list]) {
            let field = format!("{path}.{list}[{name}]");
            if amount(value).is_some_and(|q| q.is_negative()) {
                errors.invalid(field.clone(), value, "must be greater than or equal to 0");
            }
            let special = matches!(
                name.as_str(),
                "cpu" | "memory" | "ephemeral-storage" | "storage"
            ) || name.starts_with("hugepages-");
            if !special {
                if !name.contains('/') {
                    let why = "must be a standard resource type or fully qualified";
                    errors.invalid(field.clone(), &name.as_str().into(), why);
                }
                if amount(value).is_some_and(|q| !q.is_whole()) {
                    errors.invalid(field, value, "must be an integer");
                }
            }
        }
    }
    for (name, request) in entries(resources, &["requests"]) {
        let limit = at(resources, &["limits", name]);
        if let (Some(asked), Some(limit)) = (amount(request), limit) {
            if amount(limit).is_some_and(|allowed| asked > allowed) {
                let limit = limit.as_str().unwrap_or_default();
                let why = format!("must be less than or equal to {name} limit of {limit}");
                errors.invalid(format!("{path}.requests"), request, &why);
            }
        }
    }
}

/// Whether the requirements of a selector hold for labels.
pub fn selects(selector: &Value, labels: &Value) -> bool {
    let label = |key: &str| labels.get(key).and_then(Value::as_str);
    entries(selector, &["matchLabels"]).all(|(key, value)| label(key) == value.as_str())
        && items(selector, &["matchExpressions"])
            .iter()
            .all(|requirement| {
                let found = label(text(requirement, &["key"]));
                let listed = || {
                    let values = items(requirement, &["values"]);
                    values.iter().any(|value| value.as_str() == found)
                };
                match text(requirement, &["operator"]) {
                    "In" => found.is_some() && listed(),
                    "NotIn" => found.is_none() || !listed(),
                    "Exists" => found.is_some(),
                    "DoesNotExist" => found.is_none(),
                    _ => false,
                }
            })
}

fn is_empty_selector(selector: &Value) -> bool {
    entries(selector, &["matchLabels"]).next().is_none()
        && items(selector, &["matchExpressions"]).is_empty()
}

fn selector(errors: &mut Errors, path: &str, selector: &Value) {
    labels(
        errors,
        &format!("{path}.matchLabels"),
        selector.get("matchLabels"),
    );
    for (index, requirement) in items(selector, &["matchExpressions"]).iter().enumerate() {
        let path = format!("{path}.matchExpressions[{index}]");
        let values = items(requirement, &["values"]);
        let operator = text(requirement, &["operator"]);
        match operator {
            "In" | "NotIn" if values.is_empty() => errors.required(
                format!("{path}.values"),
                "must be specified when `operator` is 'In' or 'NotIn'",
            ),
            "Exists" | "DoesNotExist" if !values.is_empty() => errors.forbidden(
                format!("{path}.values"),
                "may not be specified when `operator` is 'Exists' or 'DoesNotExist'",
            ),
            "In" | "NotIn" | "Exists" | "DoesNotExist" => {}
            _ => {
                let why = "not a valid selector operator";
                errors.invalid(format!("{path}.operator"), &operator.into(), why);
            }
        }
        errors.name(
            format!("{path}.key"),
            text(requirement, &["key"]),
            Rule::QualifiedName,
        );
    }
}

fn template(errors: &mut Errors, path: &str, template: &Value) {
    labels(
        errors,
        &format!("{path}.metadata.labels"),
        template.pointer("/metadata/labels"),
    );
    annotations(
        errors,
        &format!("{path}.metadata.annotations"),
        template.pointer("/metadata/annotations"),
    );
    pod_spec(
        errors,
        &format!("{path}.spec"),
        template.get("spec").unwrap_or(&Value::Null),
    );
}

/// Deployments, replica sets, stateful sets and daemon sets.
fn workload(errors: &mut Errors, spec: &Value, kind: &Kind) {
    errors.not_negative(
        "spec",
        spec,
        &[
            "replicas",
            "minReadySeconds",
            "revisionHistoryLimit",
            "progressDeadlineSeconds",
        ],
    );
    let given = spec.get("selector").filter(|selector| !selector.is_null());
    match given {
        None => errors.required("spec.selector", ""),
        Some(chosen) => {
            selector(errors, "spec.selector", chosen);
            if is_empty_selector(chosen) {
                let name = if kind.kind == "ReplicaSet" {
                    "deployment"
                } else {
                    kind.singular
                };
                let why = format!("empty selector is invalid for {name}");
                errors.invalid("spec.selector", chosen, &why);
            }
        }
    }
    let empty = Value::Object(Default::default());
    let labels = at(spec, &["template", "metadata", "labels"]).unwrap_or(&empty);
    if given.is_none_or(|chosen| !is_empty_selector(chosen) && !selects(chosen, labels)) {
        let why = "`selector` does not match template `labels`";
        errors.invalid("spec.template.metadata.labels", labels, why);
    }
    let pod = spec.get("template").unwrap_or(&Value::Null);
    template(errors, "spec.template", pod);
    errors.one_of(
        "spec.template.spec",
        &pod["spec"],
        "restartPolicy",
        &["Always"],
    );
    let (field, supported): (_, &[&str]) = match kind.kind {
        "Deployment" => ("strategy", &["Recreate", "RollingUpdate"]),
        "DaemonSet" => ("updateStrategy", &["RollingUpdate", "OnDelete"]),
        "StatefulSet" => ("updateStrategy", &["RollingUpdate", "OnDelete"]),
        _ => return,
    };
    let strategy = spec.get(field).unwrap_or(&Value::Null);
    if kind.kind == "Deployment" {
        errors.one_of("spec.strategy", strategy, "type", supported);
        if text(strategy, &["type"]) == "Recreate" && strategy.get("rollingUpdate").is_some() {
            let why = "may not be specified when strategy `type` is 'Recreate'";
            errors.forbidden("spec.strategy.rollingUpdate", why);
        }
        let none = |name: &str| {
            let value = at(strategy, &["rollingUpdate", name]);
            value.is_some_and(|value| *value == 0 || *value == "0%")
        };
        if none("maxUnavailable") && none("maxSurge") {
            let value = &strategy["rollingUpdate"]["maxUnavailable"];
            let why = "may not be 0 when `maxSurge` is 0";
            errors.invalid("spec.strategy.rollingUpdate.maxUnavailable", value, why);
        }
    } else {
        errors.one_of(&format!("spec.{field}"), strategy, "type", supported);
    }
    for name in ["maxUnavailable", "maxSurge"] {
        if let Some(Value::String(share)) = at(strategy, &["rollingUpdate", name]) {
            let digits = share.strip_suffix('%').unwrap_or_default();
            if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                let field = format!("spec.{field}.rollingUpdate.{name}");
                errors.invalid(field, &share.as_str().into(), WRONG_SHARE);
            }
        }
    }
}

fn job_spec(errors: &mut Errors, path: &str, spec: &Value) {
    errors.not_negative(
        path,
        spec,
        &[
            "parallelism",
            "completions",
            "activeDeadlineSeconds",
            "backoffLimit",
            "ttlSecondsAfterFinished",
            "backoffLimitPerIndex",
            "maxFailedIndexes",
        ],
    );
    errors.one_of(path, spec, "completionMode", &["NonIndexed", "Indexed"]);
    if text(spec, &["completionMode"]) == "Indexed" && spec.get("completions").is_none() {
        errors.required(
            format!("{path}.completions"),
            "when completion mode is Indexed",
        );
    }
    let pod = spec.get("template").unwrap_or(&Value::Null);
    let policy = text(pod, &["spec", "restartPolicy"]);
    let field = format!("{path}.template.spec.restartPolicy");
    match policy {
        // Always is what the default makes of a job that says nothing.
        "" | "Always" => {
            template_but_policy(errors, path, pod);
            errors.required(field, "valid values: \"OnFailure\", \"Never\"");
        }
        "OnFailure" | "Never" => template(errors, &format!("{path}.template"), pod),
        other => {
            template_but_policy(errors, path, pod);
            errors.unsupported(field, &other.into(), &["OnFailure", "Never"]);
        }
    }
}

/// Checks the template of a job whose restart policy is an error of its own.
fn template_but_policy(errors: &mut Errors, path: &str, pod: &Value) {
    let mut pod = pod.clone();
    super::json::set(&mut pod, &["spec", "restartPolicy"], Some("Never".into()));
    template(errors, &format!("{path}.template"), &pod);
}

/// Checks the schedule of a cron job, in the words of the library that
/// Kubernetes uses (github.com/robfig/cron v3).
fn schedule(errors: &mut Errors, spec: &Value) {
    let schedule = text(spec, &["schedule"]);
    if schedule.is_empty() {
        errors.required("spec.schedule", "");
    } else if schedule.contains("TZ=") {
        let why = "cannot use TZ or CRON_TZ in schedule, use timeZone field instead";
        errors.invalid("spec.schedule", &schedule.into(), why);
    } else if let Err(why) = parse_schedule(schedule) {
        errors.invalid("spec.schedule", &schedule.into(), &why);
    }
}

fn parse_schedule(schedule: &str) -> Result<(), String> {
    if schedule.starts_with('@') {
        let known = [
            "@yearly",
            "@annually",
            "@monthly",
            "@weekly",
            "@daily",
            "@midnight",
            "@hourly",
        ];
        let every = schedule
            .strip_prefix("@every ")
            .is_some_and(|period| !period.is_empty());
        return if known.contains(&schedule) || every {
            Ok(())
        } else {
            Err(format!("unrecognized descriptor: {schedule}"))
        };
    }
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    if fields.len() != 5 {
        let found = fields.join(" ");
        return Err(format!(
            "expected exactly 5 fields, found {}: [{found}]",
            fields.len()
        ));
    }
    const MONTHS: &[&str] = &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const DAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let limits = [
        (0, 59, 0, &[][..]),
        (0, 23, 0, &[]),
        (1, 31, 0, &[]),
        (1, 12, 1, MONTHS),
        (0, 6, 0, DAYS),
    ];
    for (field, (lowest, highest, first, names)) in fields.iter().zip(limits) {
        for part in field.split(',') {
            let (range, step) = part
                .split_once('/')
                .map_or((part, None), |(r, s)| (r, Some(s)));
            let number = |text: &str| -> Result<usize, String> {
                let name = names
                    .iter()
                    .position(|name| text.eq_ignore_ascii_case(name));
                name.map(|at| at + first).map_or_else(
                    || text.parse().map_err(|_| format!("failed to parse int from {text}: strconv.Atoi: parsing {text:?}: invalid syntax")),
                    Ok,
                )
            };
            let (from, to) = match range.split_once('-') {
                _ if range == "*" || range == "?" => (lowest, highest),
                Some((from, to)) => (number(from)?, number(to)?),
                None => (number(range)?, number(range)?),
            };
            if from < lowest {
                return Err(format!(
                    "beginning of range ({from}) below minimum ({lowest}): {part}"
                ));
            }
            if to > highest {
                return Err(format!(
                    "end of range ({to}) above maximum ({highest}): {part}"
                ));
            }
            if from > to {
                return Err(format!(
                    "beginning of range ({from}) beyond end of range ({to}): {part}"
                ));
            }
            if let Some(step) = step {
                if number(step)? == 0 {
                    return Err(format!("step of range should be a positive number: {part}"));
                }
            }
        }
    }
    Ok(())
}

fn service(errors: &mut Errors, spec: &Value) {
    let kind = text(spec, &["type"]);
    let ports = items(spec, &["ports"]);
    let headless = text(spec, &["clusterIP"]) == "None";
    if ports.is_empty() && !headless && kind != "ExternalName" {
        errors.required("spec.ports", "");
    }
    if kind == "ExternalName" {
        let name = text(spec, &["externalName"]).trim_end_matches('.');
        if name.is_empty() {
            errors.required("spec.externalName", "");
        } else {
            errors.name("spec.externalName", name, Rule::Subdomain);
        }
    }
    if headless && matches!(kind, "NodePort" | "LoadBalancer") {
        let why = format!("may not be set to 'None' for {kind} services");
        errors.invalid("spec.clusterIPs[0]", &"None".into(), &why);
    }
    let (mut names, mut numbers) = (BTreeSet::new(), BTreeSet::new());
    for (index, port) in ports.iter().enumerate() {
        let path = format!("spec.ports[{index}]");
        let name = text(port, &["name"]);
        if name.is_empty() {
            if ports.len() > 1 {
                errors.required(format!("{path}.name"), "");
            }
        } else {
            errors.name(format!("{path}.name"), name, Rule::Label);
            if !names.insert(name) {
                errors.duplicate(format!("{path}.name"), &name.into());
            }
        }
        let number = port.get("port").cloned().unwrap_or_else(|| 0.into());
        port_range(errors, format!("{path}.port"), &number);
        errors.one_of(&path, port, "protocol", PROTOCOLS);
        port_or_name(errors, format!("{path}.targetPort"), port.get("targetPort"));
        if !numbers.insert((text(port, &["protocol"]), number.as_i64())) {
            let mut shown = serde_json::Map::new();
            for field in ["protocol", "port"] {
                shown.insert(field.into(), port.get(field).cloned().unwrap_or_default());
            }
            errors.duplicate(path, &Value::Object(shown));
        }
    }
    labels(errors, "spec.selector", spec.get("selector"));
    errors.one_of("spec", spec, "sessionAffinity", &["ClientIP", "None"]);
    errors.one_of(
        "spec",
        spec,
        "type",
        &["ClusterIP", "ExternalName", "LoadBalancer", "NodePort"],
    );
    errors.one_of("spec", spec, "externalTrafficPolicy", &["Cluster", "Local"]);
    errors.one_of("spec", spec, "internalTrafficPolicy", &["Cluster", "Local"]);
}

const ACCESS_MODES: &[&str] = &[
    "ReadOnlyMany",
    "ReadWriteMany",
    "ReadWriteOnce",
    "ReadWriteOncePod",
];

fn access_modes(errors: &mut Errors, path: &str, spec: &Value, detail: &str) {
    let modes = items(spec, &["accessModes"]);
    if modes.is_empty() {
        errors.required(format!("{path}.accessModes"), detail);
    }
    for mode in modes {
        if !ACCESS_MODES.contains(&mode.as_str().unwrap_or_default()) {
            errors.unsupported(format!("{path}.accessModes"), mode, ACCESS_MODES);
        }
    }
}

fn claim_spec(errors: &mut Errors, path: &str, spec: &Value) {
    access_modes(errors, path, spec, "at least 1 access mode is required");
    if let Some(chosen) = spec.get("selector") {
        selector(errors, &format!("{path}.selector"), chosen);
    }
    let field = format!("{path}.resources[storage]");
    match at(spec, &["resources", "requests", "storage"]) {
        None => errors.required(field, ""),
        Some(size) if amount(size).is_some_and(|q| q.is_negative() || q.is_zero()) => {
            errors.invalid(field, size, "must be greater than zero");
        }
        Some(_) => {}
    }
    let class = text(spec, &["storageClassName"]);
    if !class.is_empty() {
        errors.name(format!("{path}.storageClassName"), class, Rule::Subdomain);
    }
    errors.one_of(path, spec, "volumeMode", &["Block", "Filesystem"]);
}

fn claim_update(errors: &mut Errors, old: &Value, old_spec: &Value, new_spec: &Value) {
    let bound = text(old, &["status", "phase"]) == "Bound";
    let unbound = text(old_spec, &["volumeName"]).is_empty();
    let fixed = |spec: &Value| {
        let mut spec = spec.clone();
        super::json::set(&mut spec, &["volumeAttributesClassName"], None);
        if bound {
            super::json::set(&mut spec, &["resources", "requests"], None);
        }
        // The class of a claim that has none can still be filled in, and so
        // can the volume of one that is not bound.
        if old_spec.get("storageClassName").is_none() {
            super::json::set(&mut spec, &["storageClassName"], None);
        }
        if unbound {
            super::json::set(&mut spec, &["volumeName"], None);
        }
        spec
    };
    if fixed(old_spec) != fixed(new_spec) {
        errors.forbidden(
            "spec",
            "spec is immutable after creation except resources.requests and \
             volumeAttributesClassName for bound claims",
        );
    }
    let size = |spec: &Value| at(spec, &["resources", "requests", "storage"]).and_then(amount);
    if let (Some(old), Some(new)) = (size(old_spec), size(new_spec)) {
        if new < old {
            let why = "field can not be less than previous value";
            errors.forbidden("spec.resources.requests.storage", why);
        }
    }
}

fn volume(errors: &mut Errors, spec: &Value) {
    access_modes(errors, "spec", spec, "");
    if entries(spec, &["capacity"]).next().is_none() {
        errors.required("spec.capacity", "");
    } else if at(spec, &["capacity", "storage"]).is_none() {
        let capacity = spec.get("capacity").unwrap_or(&Value::Null);
        errors.unsupported("spec.capacity", capacity, &["storage"]);
    }
    errors.one_of(
        "spec",
        spec,
        "persistentVolumeReclaimPolicy",
        &["Delete", "Recycle", "Retain"],
    );
    errors.one_of("spec", spec, "volumeMode", &["Block", "Filesystem"]);
    // What is no source is a setting that every volume has.
    const SETTINGS: &[&str] = &[
        "capacity",
        "accessModes",
        "claimRef",
        "persistentVolumeReclaimPolicy",
        "storageClassName",
        "mountOptions",
        "volumeMode",
        "nodeAffinity",
        "volumeAttributesClassName",
    ];
    let sources: Vec<&String> = spec
        .as_object()
        .into_iter()
        .flat_map(|spec| spec.keys())
        .filter(|field| !SETTINGS.contains(&field.as_str()))
        .collect();
    if sources.is_empty() {
        errors.required("spec", "must specify a volume type");
    }
    for source in sources.iter().skip(1) {
        errors.forbidden(
            format!("spec.{source}"),
            "may not specify more than 1 volume type",
        );
    }
}

fn ingress(errors: &mut Errors, spec: &Value) {
    if items(spec, &["rules"]).is_empty() && spec.get("defaultBackend").is_none() {
        let rules = spec.get("rules").cloned().unwrap_or(Value::Null);
        let why = "either `defaultBackend` or `rules` must be specified";
        errors.invalid("spec", &rules, why);
    }
    if let Some(one) = spec.get("defaultBackend") {
        backend(errors, "spec.defaultBackend", one);
    }
    for (index, rule) in items(spec, &["rules"]).iter().enumerate() {
        let path = format!("spec.rules[{index}]");
        let host = text(rule, &["host"]);
        if host.parse::<std::net::IpAddr>().is_ok() {
            errors.invalid(
                format!("{path}.host"),
                &host.into(),
                "must be a DNS name, not an IP address",
            );
        } else if !host.is_empty() {
            errors.name(
                format!("{path}.host"),
                host.strip_prefix("*.").unwrap_or(host),
                Rule::Subdomain,
            );
        }
        let Some(http) = rule.get("http") else {
            continue;
        };
        if items(http, &["paths"]).is_empty() {
            errors.required(format!("{path}.http.paths"), "");
        }
        for (index, one) in items(http, &["paths"]).iter().enumerate() {
            let path = format!("{path}.http.paths[{index}]");
            let place = text(one, &["path"]);
            match text(one, &["pathType"]) {
                "" => {
                    errors.required(format!("{path}.pathType"), "pathType must be specified");
                    continue;
                }
                "Exact" | "Prefix" if !place.starts_with('/') => {
                    errors.invalid(
                        format!("{path}.path"),
                        &place.into(),
                        "must be an absolute path",
                    );
                }
                "Exact" | "Prefix" => {
                    for part in ["//", "/./", "/../", "%2f", "%2F"] {
                        if place.contains(part) {
                            let why = format!("must not contain '{part}'");
                            errors.invalid(format!("{path}.path"), &place.into(), &why);
                        }
                    }
                }
                "ImplementationSpecific" if !place.is_empty() && !place.starts_with('/') => {
                    errors.invalid(
                        format!("{path}.path"),
                        &place.into(),
                        "must be an absolute path",
                    );
                }
                _ => {}
            }
            errors.one_of(
                &path,
                one,
                "pathType",
                &["Exact", "ImplementationSpecific", "Prefix"],
            );
            backend(
                errors,
                &format!("{path}.backend"),
                one.get("backend").unwrap_or(&Value::Null),
            );
        }
    }
}

fn backend(errors: &mut Errors, path: &str, backend: &Value) {
    match (backend.get("service"), backend.get("resource")) {
        (Some(_), Some(_)) => {
            errors.invalid(
                path,
                &"".into(),
                "cannot set both resource and service backends",
            );
        }
        (None, None) => errors.invalid(path, &"".into(), "resource or service backend is required"),
        (Some(service), None) => {
            let name = text(service, &["name"]);
            if name.is_empty() {
                errors.required(format!("{path}.service.name"), "");
            } else {
                errors.name(format!("{path}.service.name"), name, Rule::ServiceName);
            }
            let number = at(service, &["port", "number"]).filter(|number| **number != 0);
            match (text(service, &["port", "name"]), number) {
                ("", None) => errors.required(path, "port name or number is required"),
                ("", Some(number)) => {
                    port_range(errors, format!("{path}.service.port.number"), number)
                }
                (_, Some(_)) => {
                    errors.invalid(path, &"".into(), "cannot set both port name & port number");
                }
                (name, None) => {
                    errors.name(format!("{path}.service.port.name"), name, Rule::PortName)
                }
            }
        }
        _ => {}
    }
}

fn network_policy(errors: &mut Errors, spec: &Value) {
    selector(
        errors,
        "spec.podSelector",
        spec.get("podSelector").unwrap_or(&Value::Null),
    );
    for (list, peers) in [("ingress", "from"), ("egress", "to")] {
        for (index, rule) in items(spec, &[list]).iter().enumerate() {
            let path = format!("spec.{list}[{index}]");
            for (index, port) in items(rule, &["ports"]).iter().enumerate() {
                let path = format!("{path}.ports[{index}]");
                errors.one_of(&path, port, "protocol", &["TCP", "UDP", "SCTP"]);
                if port.get("port").is_some() {
                    port_or_name(errors, format!("{path}.port"), port.get("port"));
                }
            }
            for (index, peer) in items(rule, &[peers]).iter().enumerate() {
                let path = format!("{path}.{peers}[{index}]");
                let count = peer.as_object().map_or(0, serde_json::Map::len);
                if count == 0 {
                    errors.required(path, "must specify a peer");
                } else if count > 1 && peer.get("ipBlock").is_some() {
                    errors.forbidden(path, "may not specify both ipBlock and another peer");
                }
            }
        }
    }
    for (index, kind) in items(spec, &["policyTypes"]).iter().enumerate() {
        if !matches!(kind.as_str(), Some("Ingress" | "Egress")) {
            errors.unsupported(
                format!("spec.policyTypes[{index}]"),
                kind,
                &["Ingress", "Egress"],
            );
        }
    }
}

fn rules(errors: &mut Errors, object: &Value, kind: &Kind) {
    for (index, rule) in items(object, &["rules"]).iter().enumerate() {
        let path = format!("rules[{index}]");
        let list = |field: &str| items(rule, &[field]);
        if list("verbs").is_empty() {
            errors.required(
                format!("{path}.verbs"),
                "verbs must contain at least one value",
            );
        }
        if !list("nonResourceURLs").is_empty() {
            let urls = &rule["nonResourceURLs"];
            let field = format!("{path}.nonResourceURLs");
            if kind.namespaced {
                errors.invalid(
                    field,
                    urls,
                    "namespaced rules cannot apply to non-resource URLs",
                );
            } else if !["apiGroups", "resources", "resourceNames"]
                .iter()
                .all(|f| list(f).is_empty())
            {
                let why = "rules cannot apply to both regular resources and non-resource URLs";
                errors.invalid(field, urls, why);
            }
            continue;
        }
        if list("apiGroups").is_empty() {
            errors.required(
                format!("{path}.apiGroups"),
                "resource rules must supply at least one api group",
            );
        }
        if list("resources").is_empty() {
            errors.required(
                format!("{path}.resources"),
                "resource rules must supply at least one resource",
            );
        }
    }
}

fn binding(errors: &mut Errors, object: &Value, kind: &Kind) {
    let role = object.get("roleRef").unwrap_or(&Value::Null);
    errors.one_of("roleRef", role, "apiGroup", &[RBAC]);
    let roles: &[&str] = if kind.namespaced {
        &["Role", "ClusterRole"]
    } else {
        &["ClusterRole"]
    };
    match role.get("kind") {
        None => errors.unsupported("roleRef.kind", &"".into(), roles),
        Some(_) => errors.one_of("roleRef", role, "kind", roles),
    }
    let name = text(role, &["name"]);
    if name.is_empty() {
        errors.required("roleRef.name", "");
    } else {
        errors.name("roleRef.name", name, Rule::PathSegment);
    }
    for (index, subject) in items(object, &["subjects"]).iter().enumerate() {
        let path = format!("subjects[{index}]");
        let name = text(subject, &["name"]);
        if name.is_empty() {
            errors.required(format!("{path}.name"), "");
        }
        match text(subject, &["kind"]) {
            "ServiceAccount" => {
                if !name.is_empty() {
                    errors.name(format!("{path}.name"), name, Rule::Subdomain);
                }
                if !text(subject, &["apiGroup"]).is_empty() {
                    errors.one_of(&path, subject, "apiGroup", &[""]);
                }
                // In a namespace it could be meant to be the one of the binding.
                if text(subject, &["namespace"]).is_empty() && !kind.namespaced {
                    errors.required(format!("{path}.namespace"), "");
                }
            }
            "User" | "Group" => errors.one_of(&path, subject, "apiGroup", &[RBAC]),
            other => errors.unsupported(
                format!("{path}.kind"),
                &other.into(),
                &["ServiceAccount", "User", "Group"],
            ),
        }
    }
}

/// Only a few fields of a pod can change after it was created.
fn pod_update(errors: &mut Errors, old: &Value, new: &Value) {
    let images = |spec: &Value, from: &Value| {
        let mut spec = spec.clone();
        for list in ["containers", "initContainers"] {
            let images: Vec<Value> = items(from, &[list])
                .iter()
                .map(|c| c.get("image").cloned().unwrap_or_default())
                .collect();
            let list = spec.get_mut(list).and_then(Value::as_array_mut);
            for (container, image) in list.into_iter().flatten().zip(images) {
                super::json::set(container, &["image"], Some(image));
            }
        }
        spec
    };
    let mut same = images(new, old);
    for field in [
        "activeDeadlineSeconds",
        "tolerations",
        "terminationGracePeriodSeconds",
    ] {
        super::json::set(&mut same, &[field], old.get(field).cloned());
    }
    // Scheduling gates can be taken away, and nodes be chosen while there are.
    let gates = |spec| items(spec, &["schedulingGates"]).iter();
    let before: HashSet<&Value> = gates(old).collect();
    if gates(new).all(|gate| before.contains(gate)) {
        super::json::set(
            &mut same,
            &["schedulingGates"],
            old.get("schedulingGates").cloned(),
        );
        if !before.is_empty() {
            super::json::set(
                &mut same,
                &["nodeSelector"],
                old.get("nodeSelector").cloned(),
            );
        }
    }
    if same != *old {
        errors.forbidden(
            "spec",
            "pod updates may not change fields other than \
             `spec.containers[*].image`,`spec.initContainers[*].image`,\
             `spec.activeDeadlineSeconds`,`spec.tolerations` (only additions to existing \
             tolerations),`spec.terminationGracePeriodSeconds` (allow it to be set to 1 if it was \
             previously negative)",
        );
    }
    let but_seconds = |spec| -> HashSet<Value> {
        let tolerations = items(spec, &["tolerations"]).iter().cloned();
        tolerations
            .map(|mut toleration| {
                super::json::set(&mut toleration, &["tolerationSeconds"], None);
                toleration
            })
            .collect()
    };
    if !but_seconds(old).is_subset(&but_seconds(new)) {
        errors.forbidden(
            "spec.tolerations",
            "existing toleration can not be modified except its tolerationSeconds",
        );
    }
}
