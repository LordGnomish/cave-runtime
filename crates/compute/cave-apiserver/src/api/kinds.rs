// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The kinds the server has, with their names in paths and on the command line.

/// One kind of object.
#[derive(Debug)]
pub struct Kind {
    /// `kind` in the JSON.
    pub kind: &'static str,
    /// What `Resource::kind` and the store call it.
    pub stored: &'static str,
    /// Empty for the core group.
    pub group: &'static str,
    pub version: &'static str,
    /// The resource, as it is called in a path.
    pub plural: &'static str,
    pub singular: &'static str,
    pub short: &'static [&'static str],
    pub categories: &'static [&'static str],
    pub namespaced: bool,
    /// Has a `/status` route.
    pub status: bool,
    /// Has a `/scale` route.
    pub scale: bool,
    /// Counts the changes of its spec in `metadata.generation`.
    pub generation: bool,
    /// The name of its type in the schema.
    pub object: &'static str,
}

const NONE: &[&str] = &[];
const ALL: &[&str] = &["all"];

macro_rules! kinds {
    ($($group:literal $version:literal $kind:literal $plural:literal $singular:literal
       $short:expr, $categories:expr, [$($flag:ident)*], $object:literal;)*) => {
        &[$(Kind {
            kind: $kind,
            stored: stored($kind),
            group: $group,
            version: $version,
            plural: $plural,
            singular: $singular,
            short: $short,
            categories: $categories,
            $($flag: true,)*
            object: $object,
            ..NO_KIND
        }),*]
    };
}

const NO_KIND: Kind = Kind {
    kind: "",
    stored: "",
    group: "",
    version: "",
    plural: "",
    singular: "",
    short: NONE,
    categories: NONE,
    namespaced: false,
    status: false,
    scale: false,
    generation: false,
    object: "",
};

/// The store has called an event `KubeEvent` since its first file.
const fn stored(kind: &'static str) -> &'static str {
    match kind.as_bytes() {
        b"Event" => "KubeEvent",
        _ => kind,
    }
}

pub const RBAC: &str = "rbac.authorization.k8s.io";

/// In the order of the groups in `/apis`.
#[rustfmt::skip]
// One of the rows has every flag, so the base gives it nothing.
#[allow(clippy::needless_update)]
pub static KINDS: &[Kind] = kinds! {
    "" "v1" "ConfigMap" "configmaps" "configmap" &["cm"], NONE, [namespaced], "io.k8s.api.core.v1.ConfigMap";
    "" "v1" "Endpoints" "endpoints" "endpoints" &["ep"], NONE, [namespaced], "io.k8s.api.core.v1.Endpoints";
    "" "v1" "Event" "events" "event" &["ev"], NONE, [namespaced], "io.k8s.api.core.v1.Event";
    "" "v1" "LimitRange" "limitranges" "limitrange" &["limits"], NONE, [namespaced], "io.k8s.api.core.v1.LimitRange";
    "" "v1" "Namespace" "namespaces" "namespace" &["ns"], NONE, [status], "io.k8s.api.core.v1.Namespace";
    "" "v1" "Node" "nodes" "node" &["no"], NONE, [status], "io.k8s.api.core.v1.Node";
    "" "v1" "PersistentVolumeClaim" "persistentvolumeclaims" "persistentvolumeclaim" &["pvc"], NONE, [namespaced status], "io.k8s.api.core.v1.PersistentVolumeClaim";
    "" "v1" "PersistentVolume" "persistentvolumes" "persistentvolume" &["pv"], NONE, [status], "io.k8s.api.core.v1.PersistentVolume";
    "" "v1" "Pod" "pods" "pod" &["po"], ALL, [namespaced status generation], "io.k8s.api.core.v1.Pod";
    "" "v1" "ReplicationController" "replicationcontrollers" "replicationcontroller" &["rc"], ALL, [namespaced status scale generation], "io.k8s.api.core.v1.ReplicationController";
    "" "v1" "ResourceQuota" "resourcequotas" "resourcequota" &["quota"], NONE, [namespaced status], "io.k8s.api.core.v1.ResourceQuota";
    "" "v1" "Secret" "secrets" "secret" NONE, NONE, [namespaced], "io.k8s.api.core.v1.Secret";
    "" "v1" "ServiceAccount" "serviceaccounts" "serviceaccount" &["sa"], NONE, [namespaced], "io.k8s.api.core.v1.ServiceAccount";
    "" "v1" "Service" "services" "service" &["svc"], ALL, [namespaced status], "io.k8s.api.core.v1.Service";
    "apps" "v1" "ControllerRevision" "controllerrevisions" "controllerrevision" NONE, NONE, [namespaced], "io.k8s.api.apps.v1.ControllerRevision";
    "apps" "v1" "DaemonSet" "daemonsets" "daemonset" &["ds"], ALL, [namespaced status generation], "io.k8s.api.apps.v1.DaemonSet";
    "apps" "v1" "Deployment" "deployments" "deployment" &["deploy"], ALL, [namespaced status scale generation], "io.k8s.api.apps.v1.Deployment";
    "apps" "v1" "ReplicaSet" "replicasets" "replicaset" &["rs"], ALL, [namespaced status scale generation], "io.k8s.api.apps.v1.ReplicaSet";
    "apps" "v1" "StatefulSet" "statefulsets" "statefulset" &["sts"], ALL, [namespaced status scale generation], "io.k8s.api.apps.v1.StatefulSet";
    "events.k8s.io" "v1" "Event" "events" "event" &["ev"], NONE, [namespaced], "io.k8s.api.events.v1.Event";
    "batch" "v1" "CronJob" "cronjobs" "cronjob" &["cj"], ALL, [namespaced status generation], "io.k8s.api.batch.v1.CronJob";
    "batch" "v1" "Job" "jobs" "job" NONE, ALL, [namespaced status generation], "io.k8s.api.batch.v1.Job";
    "networking.k8s.io" "v1" "Ingress" "ingresses" "ingress" &["ing"], NONE, [namespaced status generation], "io.k8s.api.networking.v1.Ingress";
    "networking.k8s.io" "v1" "NetworkPolicy" "networkpolicies" "networkpolicy" &["netpol"], NONE, [namespaced generation], "io.k8s.api.networking.v1.NetworkPolicy";
    "policy" "v1" "PodDisruptionBudget" "poddisruptionbudgets" "poddisruptionbudget" &["pdb"], NONE, [namespaced status generation], "io.k8s.api.policy.v1.PodDisruptionBudget";
    "rbac.authorization.k8s.io" "v1" "ClusterRoleBinding" "clusterrolebindings" "clusterrolebinding" NONE, NONE, [], "io.k8s.api.rbac.v1.ClusterRoleBinding";
    "rbac.authorization.k8s.io" "v1" "ClusterRole" "clusterroles" "clusterrole" NONE, NONE, [], "io.k8s.api.rbac.v1.ClusterRole";
    "rbac.authorization.k8s.io" "v1" "RoleBinding" "rolebindings" "rolebinding" NONE, NONE, [namespaced], "io.k8s.api.rbac.v1.RoleBinding";
    "rbac.authorization.k8s.io" "v1" "Role" "roles" "role" NONE, NONE, [namespaced], "io.k8s.api.rbac.v1.Role";
    "storage.k8s.io" "v1" "CSINode" "csinodes" "csinode" NONE, NONE, [], "io.k8s.api.storage.v1.CSINode";
    "storage.k8s.io" "v1" "StorageClass" "storageclasses" "storageclass" &["sc"], NONE, [], "io.k8s.api.storage.v1.StorageClass";
    "coordination.k8s.io" "v1" "Lease" "leases" "lease" NONE, NONE, [namespaced], "io.k8s.api.coordination.v1.Lease";
    "discovery.k8s.io" "v1" "EndpointSlice" "endpointslices" "endpointslice" NONE, NONE, [namespaced generation], "io.k8s.api.discovery.v1.EndpointSlice";
};

/// The kind with this name, as the JSON or as the store has it. For an event
/// it is the one of the core group, which is the one that is stored.
pub fn by_kind(name: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.kind == name || k.stored == name)
}

/// The kind of a resource in a group, by its plural.
pub fn by_plural(group: &str, plural: &str) -> Option<&'static Kind> {
    KINDS
        .iter()
        .find(|k| k.group == group && k.plural == plural)
}

/// The groups that have a name, in their order.
pub fn groups() -> Vec<&'static str> {
    let mut groups: Vec<&str> = KINDS.iter().map(|k| k.group).collect();
    groups.dedup();
    groups.retain(|group| !group.is_empty());
    groups
}

impl Kind {
    /// `v1`, or `apps/v1`.
    pub fn api_version(&self) -> String {
        if self.group.is_empty() {
            self.version.to_string()
        } else {
            format!("{}/{}", self.group, self.version)
        }
    }

    /// The path in front of the resource: `/api/v1`, or `/apis/apps/v1`.
    pub fn root(&self) -> String {
        if self.group.is_empty() {
            format!("/api/{}", self.version)
        } else {
            format!("/apis/{}/{}", self.group, self.version)
        }
    }

    /// `pods`, or `deployments.apps`: the resource in a message.
    pub fn qualified_plural(&self) -> String {
        qualified(self.plural, self.group)
    }

    /// `Pod`, or `Deployment.apps`: the kind in a message.
    pub fn qualified_kind(&self) -> String {
        qualified(self.kind, self.group)
    }
}

fn qualified(name: &str, group: &str) -> String {
    if group.is_empty() {
        name.to_string()
    } else {
        format!("{name}.{group}")
    }
}
