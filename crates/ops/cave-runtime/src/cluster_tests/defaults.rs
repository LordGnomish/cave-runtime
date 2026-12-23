// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The administrator and the namespaces a cluster starts with.

use super::{administrator, new_cluster};
use crate::cluster_runtime::ClusterRuntime;
use cave_apiserver::access::{Access, Decision, Identity};
use cave_apiserver::resources::{ClusterRole, ObjectMeta, Resource};
use cave_apiserver::store::{ResourceStore, Snapshot};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

/// `manifests/rbac.yaml` as `cluster init` wrote it before: the lines of
/// `roleRef` have lost their indentation, so it is no valid YAML.
pub const RBAC_BEFORE: &str = r#"# Default RBAC: cluster-admin role + binding for the bootstrap admin user.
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

/// Starts on `folder`, as far as the store.
async fn started(folder: &Path) -> Arc<ResourceStore> {
    let runtime = ClusterRuntime::load(Some(folder)).await.unwrap();
    runtime.expect("a cluster").apiserver_store
}

/// Whether `who` may do everything, going by a few things that nothing else
/// than everything gives.
fn has_everything(store: &Arc<ResourceStore>, who: &Identity) -> bool {
    let access = Access::new(store.clone());
    [
        ("GET", "/api"),
        ("GET", "/api/v1/secrets"),
        ("DELETE", "/api/v1/namespaces/default"),
        ("PUT", "/apis/apps/v1/namespaces/a/deployments/b/scale"),
        ("GET", "/api/v1/cluster/members"),
    ]
    .iter()
    .all(|(method, path)| {
        let method = method.parse().unwrap();
        let decision = access.decide(Some(who), &method, &path.parse().unwrap());
        matches!(decision, Decision::Allowed)
    })
}

fn namespaces(store: &ResourceStore) -> Vec<String> {
    let all = store.list("Namespace", "");
    all.iter().map(|n| n.name().to_owned()).collect()
}

#[tokio::test]
async fn a_cluster_starts_with_its_administrator_and_four_namespaces() {
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let store = started(tmp.path()).await;
    let expected = ["cave-system", "default", "kube-public", "kube-system"];
    assert_eq!(namespaces(&store), expected);
    assert!(has_everything(&store, &administrator()));
    // The certificates of the other components are in the same group.
    for user in ["system:scheduler", "system:kubelet", "system:admin2"] {
        let other = Identity {
            user: user.into(),
            ..administrator()
        };
        assert!(!has_everything(&store, &other), "{user}");
    }
}

/// What `init` writes is what a person would apply with `kubectl`.
#[test]
fn the_binding_in_the_file_names_its_role() {
    use serde::Deserialize as _;
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let text = fs::read_to_string(tmp.path().join("manifests/rbac.yaml")).unwrap();
    let objects: Vec<serde_yaml::Value> = serde_yaml::Deserializer::from_str(&text)
        .map(|document| serde_yaml::Value::deserialize(document).unwrap())
        .collect();
    assert_eq!(objects.len(), 2);
    assert_eq!(objects[1]["kind"], "ClusterRoleBinding");
    assert_eq!(objects[1]["roleRef"]["kind"], "ClusterRole");
    assert_eq!(
        objects[1]["roleRef"]["name"],
        objects[0]["metadata"]["name"]
    );
}

/// Folders from before: nobody has read the two files until now, so they are
/// as `init` wrote them, or gone.
#[tokio::test]
async fn a_cluster_from_before_has_its_administrator() {
    for file in [Some(RBAC_BEFORE), None] {
        let tmp = TempDir::new().unwrap();
        new_cluster(tmp.path());
        let manifests = tmp.path().join("manifests");
        match file {
            Some(text) => fs::write(manifests.join("rbac.yaml"), text).unwrap(),
            None => fs::remove_dir_all(manifests).unwrap(),
        }
        let store = started(tmp.path()).await;
        assert!(has_everything(&store, &administrator()));
        assert_eq!(namespaces(&store).len(), 4);
    }
}

/// Somebody who has added to the old file finds that in the store, too.
#[tokio::test]
async fn what_somebody_has_added_to_the_files_is_there() {
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let added = "---\napiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\n\
                 metadata:\n  name: readers\n  namespace: demo\nroleRef:\n  \
                 apiGroup: rbac.authorization.k8s.io\n  kind: ClusterRole\n  name: readers\n\
                 subjects:\n- kind: Group\n  name: developers\n---\n\
                 apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\n\
                 metadata:\n  name: readers\nrules:\n- apiGroups: [\"\"]\n  \
                 resources: [pods]\n  verbs: [list]\n";
    let file = tmp.path().join("manifests/rbac.yaml");
    fs::write(&file, format!("{RBAC_BEFORE}{added}")).unwrap();
    let store = started(tmp.path()).await;
    assert!(has_everything(&store, &administrator()));
    let developer = Identity {
        user: "alice".into(),
        groups: vec!["developers".into()],
    };
    let access = Access::new(store);
    for (namespace, expected) in [("demo", true), ("other", false)] {
        let path = format!("/api/v1/namespaces/{namespace}/pods");
        let decision = access.decide(
            Some(&developer),
            &axum::http::Method::GET,
            &path.parse().unwrap(),
        );
        assert_eq!(matches!(decision, Decision::Allowed), expected);
    }
}

#[tokio::test]
async fn a_file_that_cannot_be_read_ends_the_start_and_is_named() {
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let file = tmp.path().join("manifests/rbac.yaml");
    fs::write(&file, "kind: ClusterRole\nmetadata: [").unwrap();
    let Err(error) = ClusterRuntime::load(Some(tmp.path())).await else {
        panic!("it starts")
    };
    let error = format!("{error:#}");
    assert!(error.contains(file.to_str().unwrap()), "{error}");
}

/// They belong to the cluster once they are in it.
#[tokio::test]
async fn what_was_deleted_or_changed_stays_that_way() {
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let runtime = ClusterRuntime::load(Some(tmp.path())).await;
    let runtime = runtime.unwrap().unwrap();
    let store = &runtime.apiserver_store;
    store
        .delete("ClusterRoleBinding", "", "cave-cluster-admin")
        .unwrap();
    store.delete("Namespace", "", "kube-public").unwrap();
    let Ok(Resource::ClusterRole(mut role)) = store.get("ClusterRole", "", "cluster-admin") else {
        panic!("there is the role")
    };
    role.rules.truncate(1);
    store.update(Resource::ClusterRole(role)).unwrap();
    runtime.shutdown_persist().await.unwrap();

    for _ in 0..2 {
        let store = started(tmp.path()).await;
        assert!(!has_everything(&store, &administrator()));
        assert_eq!(
            namespaces(&store),
            ["cave-system", "default", "kube-system"]
        );
        assert_eq!(store.count("ClusterRoleBinding"), 0);
        let Ok(Resource::ClusterRole(role)) = store.get("ClusterRole", "", "cluster-admin") else {
            panic!("there is the role")
        };
        assert_eq!(role.rules.len(), 1);
    }
}

/// The first start has noted it on the disk before anybody can ask for
/// something, so it does not matter how it ends.
#[tokio::test]
async fn a_second_start_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let held = |store: Arc<ResourceStore>| serde_json::to_value(store.list_all()).unwrap();
    let first = held(started(tmp.path()).await);
    assert_eq!(held(started(tmp.path()).await), first);
}

/// The store of a cluster that exists already can have another object under one
/// of these names. It stays there, and the administrator has what `init` gave
/// them.
#[tokio::test]
async fn an_object_with_one_of_the_names_does_not_lock_the_administrator_out() {
    let tmp = TempDir::new().unwrap();
    new_cluster(tmp.path());
    let role = |rules| {
        Resource::ClusterRole(ClusterRole {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "ClusterRole".into(),
            metadata: ObjectMeta::new("cluster-admin", ""),
            rules,
            aggregation_rule: None,
        })
    };
    let before = ResourceStore::new();
    before.create(role(vec![])).unwrap();
    let folder = tmp.path().join("apiserver");
    fs::create_dir_all(&folder).unwrap();
    let snapshot: Snapshot = before.snapshot();
    let snapshot = serde_json::to_vec(&snapshot).unwrap();
    fs::write(folder.join("snapshot.json"), snapshot).unwrap();

    for _ in 0..2 {
        let store = started(tmp.path()).await;
        assert!(has_everything(&store, &administrator()));
        let Ok(Resource::ClusterRole(role)) = store.get("ClusterRole", "", "cluster-admin") else {
            panic!("there is the role")
        };
        assert!(role.rules.is_empty());
    }
}
