// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The kinds the server has, by their names on the command line and in a
//! manifest, and where they are.

use anyhow::{Result, bail};

/// A kind: its group, its name, and the names of its resource.
#[derive(Debug, PartialEq, Eq)]
pub struct Kind {
    /// Empty for `v1`.
    pub group: &'static str,
    pub kind: &'static str,
    pub plural: &'static str,
    pub short: &'static [&'static str],
    pub namespaced: bool,
}

const RBAC: &str = "rbac.authorization.k8s.io";

const fn kind(
    group: &'static str,
    kind: &'static str,
    plural: &'static str,
    short: &'static [&'static str],
    namespaced: bool,
) -> Kind {
    Kind {
        group,
        kind,
        plural,
        short,
        namespaced,
    }
}

/// Every kind of the server. All of them have the version `v1`.
#[rustfmt::skip]
pub const KINDS: &[Kind] = &[
    kind("", "ConfigMap", "configmaps", &["cm"], true),
    kind("", "Endpoints", "endpoints", &["ep", "endpoint"], true),
    kind("", "Event", "events", &["ev"], true),
    kind("", "LimitRange", "limitranges", &["limits"], true),
    kind("", "Namespace", "namespaces", &["ns"], false),
    kind("", "Node", "nodes", &["no"], false),
    kind("", "PersistentVolumeClaim", "persistentvolumeclaims", &["pvc", "pvcs"], true),
    kind("", "PersistentVolume", "persistentvolumes", &["pv", "pvs"], false),
    kind("", "Pod", "pods", &["po"], true),
    kind("", "ReplicationController", "replicationcontrollers", &["rc"], true),
    kind("", "ResourceQuota", "resourcequotas", &["quota"], true),
    kind("", "Secret", "secrets", &[], true),
    kind("", "ServiceAccount", "serviceaccounts", &["sa"], true),
    kind("", "Service", "services", &["svc"], true),
    kind("apps", "ControllerRevision", "controllerrevisions", &[], true),
    kind("apps", "DaemonSet", "daemonsets", &["ds"], true),
    kind("apps", "Deployment", "deployments", &["deploy"], true),
    kind("apps", "ReplicaSet", "replicasets", &["rs"], true),
    kind("apps", "StatefulSet", "statefulsets", &["sts"], true),
    kind("events.k8s.io", "Event", "events", &["ev"], true),
    kind("batch", "CronJob", "cronjobs", &["cj"], true),
    kind("batch", "Job", "jobs", &[], true),
    kind("networking.k8s.io", "Ingress", "ingresses", &["ing"], true),
    kind("networking.k8s.io", "NetworkPolicy", "networkpolicies", &["netpol"], true),
    kind("policy", "PodDisruptionBudget", "poddisruptionbudgets", &["pdb"], true),
    kind(RBAC, "ClusterRoleBinding", "clusterrolebindings", &[], false),
    kind(RBAC, "ClusterRole", "clusterroles", &[], false),
    kind(RBAC, "RoleBinding", "rolebindings", &[], true),
    kind(RBAC, "Role", "roles", &[], true),
    kind("storage.k8s.io", "CSINode", "csinodes", &[], false),
    kind("storage.k8s.io", "StorageClass", "storageclasses", &["sc"], false),
    kind("coordination.k8s.io", "Lease", "leases", &[], true),
    kind("discovery.k8s.io", "EndpointSlice", "endpointslices", &[], true),
];

impl Kind {
    /// The kind with a name of the command line: `pod`, `pods`, `po`, or with
    /// the group, `deployments.apps`.
    pub fn named(name: &str) -> Result<&'static Self> {
        let name = name.to_lowercase();
        let (plain, group) = name.split_once('.').unwrap_or((&name, ""));
        let found = KINDS.iter().find(|kind| {
            (group.is_empty() || group == kind.group)
                && (plain == kind.plural
                    || plain == kind.kind.to_lowercase()
                    || kind.short.contains(&plain))
        });
        if let Some(kind) = found {
            return Ok(kind);
        }
        let all: Vec<&str> = KINDS.iter().map(|kind| kind.plural).collect();
        bail!(
            "unsupported resource '{name}' — supported: {} (plus common short names)",
            all.join(", ")
        )
    }

    /// The kind of an object in a manifest.
    pub fn of(api_version: &str, kind: &str) -> Result<&'static Self> {
        let found = KINDS
            .iter()
            .find(|known| known.kind == kind && known.api_version() == api_version);
        match found {
            Some(kind) => Ok(kind),
            None => bail!("no matches for kind \"{kind}\" in version \"{api_version}\""),
        }
    }

    pub fn api_version(&self) -> String {
        match self.group {
            "" => "v1".into(),
            group => format!("{group}/v1"),
        }
    }

    /// `pod`, or `deployment.apps`.
    pub fn singular(&self) -> String {
        let name = self.kind.to_lowercase();
        match self.group {
            "" => name,
            group => format!("{name}.{group}"),
        }
    }

    /// The path of the objects in a namespace, or in all for `None`.
    pub fn path(&self, namespace: Option<&str>) -> String {
        let root = match self.group {
            "" => "/api/v1".to_string(),
            group => format!("/apis/{group}/v1"),
        };
        match namespace {
            Some(namespace) if self.namespaced => {
                format!("{root}/namespaces/{}/{}", encode(namespace), self.plural)
            }
            _ => format!("{root}/{}", self.plural),
        }
    }

    /// The path of one object.
    pub fn path_of(&self, namespace: &str, name: &str) -> String {
        format!("{}/{}", self.path(Some(namespace)), encode(name))
    }
}

/// The path of a resource by its name on the command line.
pub fn path(resource: &str, name: Option<&str>, namespace: Option<&str>) -> Result<String> {
    let kind = Kind::named(resource)?;
    let namespace = namespace.unwrap_or("default");
    Ok(match name {
        Some(name) => kind.path_of(namespace, name),
        None => kind.path(Some(namespace)),
    })
}

/// A text as one part of a path or of a query, whatever is in it.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte.into());
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kinds_are_the_ones_of_the_server() {
        let theirs = cave_apiserver::api::kinds::KINDS;
        assert_eq!(KINDS.len(), theirs.len());
        for (ours, theirs) in KINDS.iter().zip(theirs) {
            assert_eq!(
                (ours.kind, ours.plural, ours.namespaced),
                (theirs.kind, theirs.plural, theirs.namespaced)
            );
            assert_eq!(ours.api_version(), theirs.api_version());
            assert!(theirs.short.iter().all(|short| ours.short.contains(short)));
        }
    }

    #[test]
    fn a_kind_has_many_names() {
        for name in ["deploy", "deployment", "Deployments", "deployments.apps"] {
            assert_eq!(Kind::named(name).unwrap().kind, "Deployment", "{name}");
        }
        assert!(Kind::named("deployments.batch").is_err());
        assert!(Kind::of("apps/v1", "Deployment").is_ok());
        assert!(Kind::of("apps/v1beta1", "Deployment").is_err());
    }
}
