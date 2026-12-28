// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The former versions of DaemonSets and StatefulSets, each in a
//! ControllerRevision (`pkg/controller/history`).

use super::Ctx;
use super::common::*;
use cave_scheduler::client::informer::Object;
use cave_scheduler::client::selector::Selector;
use k8s_openapi::api::apps::v1::ControllerRevision;
use k8s_openapi::api::core::v1::PodTemplateSpec;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::runtime::RawExtension;
use serde_json::{Value, json};
use std::sync::Arc;

pub type Revision = Arc<ControllerRevision>;

/// What is kept of a version: its template, as a patch that puts it back.
pub fn data_of(t: &PodTemplateSpec) -> Value {
    let mut t = serde_json::to_value(t).unwrap_or_default();
    t["$patch"] = json!("replace");
    json!({"spec": {"template": t}})
}

/// Without what means nothing, so that the same template written by another
/// program is the same.
fn plain(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), plain(v)))
                .filter(|(k, v)| {
                    let empty = v.is_null()
                        || v.as_object().is_some_and(|m| m.is_empty())
                        || v.as_array().is_some_and(|a| a.is_empty());
                    // An empty source of a volume says which one it is.
                    !empty || k == "emptyDir"
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(plain).collect()),
        v => v.clone(),
    }
}

/// Which version it is; without a number it is older than all others.
pub fn number(r: &ControllerRevision) -> i64 {
    r.revision.unwrap_or(0)
}

pub fn same_data(r: &ControllerRevision, data: &Value) -> bool {
    plain(&r.data.0) == plain(data)
}

/// The template that a revision keeps.
pub fn template_of(r: &ControllerRevision) -> Option<PodTemplateSpec> {
    let mut t = r.data.0["spec"]["template"].clone();
    t.as_object_mut()?.remove("$patch");
    serde_json::from_value(t).ok()
}

/// The revisions of an owner, the oldest first.
pub async fn of<O: Kind>(ctx: &Ctx, owner: &O, sel: &LabelSelector) -> Result<Vec<Revision>> {
    let sel = Selector::of(Some(sel));
    let mut all = ctx.claim(owner, &ctx.s.revisions, &sel, |_| true).await?;
    sort(&mut all);
    Ok(all)
}

pub fn sort(all: &mut [Revision]) {
    all.sort_by_key(|r| {
        let t = r
            .metadata
            .creation_timestamp
            .as_ref()
            .map_or(0, |t| t.0.as_second());
        (number(r), t, r.metadata.name.clone())
    });
}

/// A new revision, not written yet. `label` is where the hash goes.
pub fn new<O: Kind>(
    owner: &O,
    t: &PodTemplateSpec,
    number: i64,
    collision: i32,
    label: &str,
) -> (ControllerRevision, String) {
    let data = data_of(t);
    let hash = template_hash(&data, Some(collision));
    let mut labels = t
        .metadata
        .as_ref()
        .and_then(|m| m.labels.clone())
        .unwrap_or_default();
    labels.insert(label.into(), hash.clone());
    let m = owner.md();
    let mut name = m.name.clone().unwrap_or_default();
    name.truncate(223);
    let r = ControllerRevision {
        metadata: ObjectMeta {
            name: Some(format!("{name}-{hash}")),
            namespace: m.namespace.clone(),
            labels: Some(labels),
            annotations: m.annotations.clone(),
            owner_references: Some(vec![controller_ref(owner)]),
            ..Default::default()
        },
        data: RawExtension(data),
        revision: Some(number),
    };
    (r, hash)
}

/// Gives a revision the highest number again.
pub async fn renumber(ctx: &Ctx, r: &Revision, number: i64) -> Result<Revision> {
    let mut new = (**r).clone();
    new.revision = Some(number);
    Ok(Arc::new(ctx.replace(&ctx.s.revisions, &new).await?))
}

/// Deletes the oldest of those that nobody needs, down to `keep`.
pub async fn trim(ctx: &Ctx, unused: &[Revision], keep: Option<i32>) -> Result {
    let keep = keep.unwrap_or(10);
    if keep < 0 {
        return Ok(());
    }
    let over = unused.len().saturating_sub(keep as usize);
    for r in &unused[..over] {
        ctx.delete(&ctx.s.revisions, &**r, None).await?;
    }
    Ok(())
}

pub fn name(r: &ControllerRevision) -> &str {
    r.md().name.as_deref().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::apps::v1::{DaemonSet, Deployment};

    /// A template with something of each kind that is often there.
    fn template() -> PodTemplateSpec {
        serde_json::from_value(json!({
            "metadata": {"labels": {"app": "web"}, "annotations": {"example.com/a": "1"}},
            "spec": {
                "serviceAccountName": "web",
                "terminationGracePeriodSeconds": 30,
                "nodeSelector": {"kubernetes.io/os": "linux"},
                "securityContext": {"runAsNonRoot": true, "fsGroup": 1000},
                "tolerations": [{"key": "a", "operator": "Exists", "effect": "NoSchedule"}],
                "initContainers": [{"name": "first", "image": "example.com/first:1"}],
                "containers": [{
                    "name": "web",
                    "image": "example.com/web:1",
                    "command": ["/web"],
                    "ports": [{"containerPort": 8080, "protocol": "TCP"}],
                    "env": [
                        {"name": "A", "value": "1"},
                        {"name": "B", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}}
                    ],
                    "resources": {"requests": {"cpu": "100m"}, "limits": {"memory": "64Mi"}},
                    "readinessProbe": {"httpGet": {"path": "/", "port": 8080}, "periodSeconds": 5},
                    "livenessProbe": {"grpc": {"port": 9000}},
                    "volumeMounts": [{"name": "c", "mountPath": "/c", "readOnly": true}]
                }],
                "volumes": [
                    {"name": "c", "configMap": {"name": "c", "defaultMode": 420,
                        "items": [{"key": "k", "path": "p"}]}},
                    {"name": "s", "secret": {"secretName": "s", "defaultMode": 420}},
                    {"name": "e", "emptyDir": {}},
                    {"name": "p", "projected": {"defaultMode": 420, "sources": [
                        {"serviceAccountToken": {"path": "t", "expirationSeconds": 3607}},
                        {"downwardAPI": {"items": [
                            {"path": "n", "fieldRef": {"fieldPath": "metadata.name"}}
                        ]}}
                    ]}}
                ]
            }
        }))
        .unwrap()
    }

    /// The names of ReplicaSets and revisions that a cluster has already come
    /// from the bytes of the template: another library has to write the same.
    /// Recorded with k8s-openapi 0.28.
    #[test]
    fn a_template_has_the_hash_it_had() {
        let t = template();
        assert_eq!(template_hash(&t, None), "68bc9b7f9");
        assert_eq!(template_hash(&t, Some(1)), "6d7bd87c66");
        let set: DaemonSet = serde_json::from_value(json!({
            "metadata": {"name": "d", "namespace": "default", "uid": "u"},
            "spec": {"selector": {}, "template": {}}
        }))
        .unwrap();
        let (revision, hash) = new(&set, &t, 3, 0, "controller-revision-hash");
        assert_eq!(hash, "c66485598");
        let written = serde_json::to_value(&revision).unwrap();
        assert_eq!(written["metadata"]["name"], "d-c66485598");
        assert_eq!(written["revision"], 3);
        let mut kept = serde_json::to_value(&t).unwrap();
        kept["$patch"] = json!("replace");
        assert_eq!(written["data"], json!({"spec": {"template": kept}}));
        assert_eq!(template_of(&revision), Some(t));
    }

    /// The bytes of a Deployment as it goes over the network.
    #[test]
    fn a_deployment_is_written_as_before() {
        let text = concat!(
            r#"{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"web"},"#,
            r#""spec":{"replicas":2,"selector":{"matchLabels":{"app":"web"}},"#,
            r#""template":{"metadata":{"labels":{"app":"web"}},"#,
            r#""spec":{"containers":[{"image":"example.com/web:1","name":"web"}]}}},"#,
            r#""status":{"conditions":[{"status":"True","type":"Available"}],"replicas":2}}"#,
        );
        let d: Deployment = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&d).unwrap(), text);
    }

    /// A revision without `data` keeps nothing, so it is never the same.
    #[test]
    fn a_revision_without_data_is_no_version() {
        let r: ControllerRevision =
            serde_json::from_value(json!({"metadata": {"name": "a"}, "revision": 1})).unwrap();
        assert!(!same_data(&r, &data_of(&template())));
        assert!(!same_data(&r, &data_of(&PodTemplateSpec::default())));
        assert_eq!(template_of(&r), None);
    }
}
