// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a cluster has in it at the beginning: the role of its administrator
//! with the binding to it, and four namespaces.
//!
//! `cluster init` writes them into `manifests/`, and a start puts them into
//! the store of the apiserver, each of them once. From then on they belong to
//! the cluster: one that somebody deletes stays away, and one that somebody
//! changes stays as it is, so a start never writes over an object.
//!
//! What was put in is noted in the store itself, in the ConfigMap [`NOTE`], and
//! not in a file beside it: so the note is as old as the store it is about,
//! whichever backup or log that is from. Who wants one of the objects back
//! deletes its line there and starts again.

use anyhow::{Context, Result, anyhow};
use cave_apiserver::access::{Access, Identity};
use cave_apiserver::error::ApiError;
use cave_apiserver::resources::{
    ClusterRole, ClusterRoleBinding, ConfigMap, Namespace, NamespaceStatus, ObjectMeta, PolicyRule,
    Resource, Role, RoleBinding, RoleRef, Subject,
};
use cave_apiserver::store::ResourceStore;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use tracing::warn;

/// The namespace and the name of the ConfigMap that notes what was put in.
const NOTE: (&str, &str) = ("kube-system", "cave-cluster-defaults");

/// The user in the administrator's certificate.
pub const ADMINISTRATOR: &str = "system:admin";

/// The group of every certificate that `cluster init` makes for a component,
/// the administrator's among them.
pub fn group_of(cluster: &str) -> String {
    format!("cave-cluster:{cluster}")
}

/// `manifests/rbac.yaml`.
pub const RBAC: &str = r#"# The role of the administrator, and the binding to it.
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: cluster-admin
rules:
- apiGroups: ["*"]
  resources: ["*"]
  verbs: ["*"]
- nonResourceURLs: ["*"]
  verbs: ["*"]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: cave-cluster-admin
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: cluster-admin
subjects:
- kind: User
  name: system:admin
  apiGroup: rbac.authorization.k8s.io
"#;

/// `manifests/namespaces.yaml`.
pub const NAMESPACES: &str = "\
apiVersion: v1
kind: Namespace
metadata:
  name: default
---
apiVersion: v1
kind: Namespace
metadata:
  name: kube-system
---
apiVersion: v1
kind: Namespace
metadata:
  name: kube-public
---
apiVersion: v1
kind: Namespace
metadata:
  name: cave-system
";

/// The reference to the role as `cluster init` wrote it until now, without the
/// indentation that makes it one, and as it should be.
const ROLE_REF_BEFORE: &str = "roleRef:\napiGroup: rbac.authorization.k8s.io\n\
                               kind: ClusterRole\nname: cluster-admin\n";
const ROLE_REF: &str = "roleRef:\n  apiGroup: rbac.authorization.k8s.io\n  \
                        kind: ClusterRole\n  name: cluster-admin\n";

/// Puts the objects of `manifests/` in `folder` into `store` that no start has
/// put there before. Says whether there were any.
pub fn put_in(store: &Arc<ResourceStore>, folder: &Path, cluster: &str) -> Result<bool> {
    let objects = manifests(folder)?;
    let (namespace, name) = NOTE;
    let note = match store.get("ConfigMap", namespace, name) {
        Ok(Resource::ConfigMap(note)) => Some(note.data),
        _ => None,
    };
    let first = note.is_none();
    let mut noted = note.unwrap_or_default();
    let mut missing = objects.clone();
    missing.retain(|object| !noted.contains_key(&line_of(object)));
    if missing.is_empty() {
        return Ok(false);
    }
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    for object in missing {
        let line = line_of(&object);
        let how = match store.create(object) {
            Ok(_) => "put here",
            Err(ApiError::AlreadyExists { .. }) => "was here already",
            Err(e) => return Err(anyhow!("{line}: {e}")),
        };
        noted.insert(line, format!("{how} at the start of {now}"));
    }
    if first {
        keep_the_administrator(store, objects, cluster)?;
    }
    let mut metadata = ObjectMeta::new(name, namespace);
    metadata.annotations.insert(
        "cave-runtime/about".into(),
        "a start of the cluster puts each of these into the store once; without its line one is \
         put there again"
            .into(),
    );
    store
        .create_or_replace(Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata,
            data: noted,
        }))
        .map_err(|e| anyhow!("{namespace}/{name}: {e}"))?;
    Ok(true)
}

/// The key of an object in the note. A key has no colon and no slash in it.
fn line_of(object: &Resource) -> String {
    let namespace = match object.namespace() {
        "" => String::new(),
        namespace => format!("{namespace}."),
    };
    let line = format!("{}.{namespace}{}", object.kind(), object.name());
    line.replace(
        |c: char| !c.is_ascii_alphanumeric() && !"-_.".contains(c),
        "_",
    )
}

/// The store of a cluster that exists already can have another object under one
/// of these names. It stays; but if the files give the administrator
/// everything, the first start with them does so, too.
fn keep_the_administrator(
    store: &Arc<ResourceStore>,
    objects: Vec<Resource>,
    cluster: &str,
) -> Result<()> {
    let administrator = Identity {
        user: ADMINISTRATOR.into(),
        groups: vec![group_of(cluster)],
    };
    let has_everything = |store: &Arc<ResourceStore>| {
        let access = Access::new(store.clone());
        access.may_do_everything(&administrator)
    };
    let alone = Arc::new(ResourceStore::new());
    for object in objects {
        let _ = alone.create(object);
    }
    if !has_everything(&alone) || has_everything(store) {
        return Ok(());
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("cave-cluster-admin-{}", &id[..8]);
    warn!(
        %name,
        "the store has another ClusterRole cluster-admin or ClusterRoleBinding \
         cave-cluster-admin than manifests/rbac.yaml: the administrator has a role and a binding \
         of this name instead"
    );
    for object in read(
        &RBAC
            .replace("cave-cluster-admin", &name)
            .replace("name: cluster-admin", &format!("name: {name}")),
    )? {
        store.create(object).map_err(|e| anyhow!("{name}: {e}"))?;
    }
    Ok(())
}

// ── The files ────────────────────────────────────────────────────────────────

/// The objects in the two files. One that is not there says what `init` would
/// have written: until now nobody read it, so its absence means nothing.
fn manifests(folder: &Path) -> Result<Vec<Resource>> {
    let mut objects = Vec::new();
    for (name, text) in [("rbac.yaml", RBAC), ("namespaces.yaml", NAMESPACES)] {
        let file = folder.join("manifests").join(name);
        let text = match fs::read_to_string(&file) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(text.to_owned()),
            read => read,
        };
        let read = text.map_err(anyhow::Error::from).and_then(|t| read(&t));
        objects.extend(read.with_context(|| format!("cannot read {}", file.display()))?);
    }
    Ok(objects)
}

/// The objects in a text with the names of Kubernetes.
fn read(text: &str) -> Result<Vec<Resource>> {
    let text = text.replace(ROLE_REF_BEFORE, ROLE_REF);
    let mut objects = Vec::new();
    for document in serde_yaml::Deserializer::from_str(&text) {
        // An empty document is not an object.
        if let Some(manifest) = Option::<Manifest>::deserialize(document)? {
            objects.extend(manifest.into_resource()?);
        }
    }
    Ok(objects)
}

/// An object as it is written in YAML. The apiserver has other names for the
/// fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(default)]
    api_version: String,
    kind: String,
    metadata: Metadata,
    #[serde(default)]
    rules: Vec<Rule>,
    role_ref: Option<Reference>,
    #[serde(default)]
    subjects: Vec<Named>,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    labels: HashMap<String, String>,
    #[serde(default)]
    annotations: HashMap<String, String>,
}

/// A word that is not known here could be one that takes something away.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    api_groups: Vec<String>,
    resources: Vec<String>,
    verbs: Vec<String>,
    resource_names: Vec<String>,
    #[serde(rename = "nonResourceURLs")]
    non_resource_urls: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reference {
    #[serde(default)]
    api_group: String,
    kind: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Named {
    kind: String,
    name: String,
    namespace: Option<String>,
    api_group: Option<String>,
}

impl Manifest {
    /// `None` for a kind that is not read here.
    fn into_resource(self) -> Result<Option<Resource>> {
        let Self {
            api_version, kind, ..
        } = self;
        let in_a_namespace = matches!(kind.as_str(), "Role" | "RoleBinding");
        let namespace = match (in_a_namespace, self.metadata.namespace.as_str()) {
            (false, _) => "",
            // As `kubectl apply` has it.
            (true, "") => "default",
            (true, namespace) => namespace,
        };
        let mut metadata = ObjectMeta::new(&self.metadata.name, namespace);
        metadata.labels = self.metadata.labels;
        metadata.annotations = self.metadata.annotations;
        let rules = self.rules.into_iter().map(PolicyRule::from).collect();
        let subjects = self.subjects.into_iter().map(Subject::from).collect();
        let role_ref = || {
            let role = self
                .role_ref
                .ok_or_else(|| anyhow!("a {kind} without roleRef"));
            role.map(|role| RoleRef {
                api_group: role.api_group,
                kind: role.kind,
                name: role.name,
            })
        };
        Ok(Some(match kind.as_str() {
            "Namespace" => Resource::Namespace(Namespace {
                api_version,
                metadata,
                status: NamespaceStatus {
                    phase: "Active".into(),
                },
                kind,
            }),
            "Role" => Resource::Role(Role {
                api_version,
                metadata,
                rules,
                kind,
            }),
            "ClusterRole" => Resource::ClusterRole(ClusterRole {
                api_version,
                metadata,
                rules,
                aggregation_rule: None,
                kind,
            }),
            "RoleBinding" => Resource::RoleBinding(RoleBinding {
                api_version,
                metadata,
                subjects,
                role_ref: role_ref()?,
                kind,
            }),
            "ClusterRoleBinding" => Resource::ClusterRoleBinding(ClusterRoleBinding {
                api_version,
                metadata,
                subjects,
                role_ref: role_ref()?,
                kind,
            }),
            _ => {
                let name = &metadata.name;
                warn!(%kind, %name, "not read from manifests/: only namespaces, roles and bindings are");
                return Ok(None);
            }
        }))
    }
}

impl From<Rule> for PolicyRule {
    fn from(rule: Rule) -> Self {
        Self {
            api_groups: rule.api_groups,
            resources: rule.resources,
            verbs: rule.verbs,
            resource_names: rule.resource_names,
            non_resource_urls: rule.non_resource_urls,
        }
    }
}

impl From<Named> for Subject {
    fn from(named: Named) -> Self {
        Self {
            kind: named.kind,
            name: named.name,
            namespace: named.namespace,
            api_group: named.api_group,
        }
    }
}
