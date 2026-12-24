// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What there is: the groups, their resources and their types, for clients
//! that ask before they do something.
//!
//! The older modules `discovery`, `discovery_v2` and `openapi_v3` of this crate
//! hold what somebody registers with them. These documents are made of the
//! table of kinds and of the schema, so they cannot say anything else than what
//! the paths of the server do.

use super::kinds::{groups, Kind, KINDS};
use super::schema::{self, ListType, Node, Type};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// The version of Kubernetes whose API this is.
pub const VERSION: &str = "v1.34.0";

const VERBS: [&str; 8] = [
    "create",
    "delete",
    "deletecollection",
    "get",
    "list",
    "patch",
    "update",
    "watch",
];

fn verbs(kind: &Kind) -> Vec<&'static str> {
    let mut verbs = VERBS.to_vec();
    if kind.kind == "Namespace" {
        // `pkg/registry/core/namespace/storage` has no such verb.
        verbs.retain(|verb| *verb != "deletecollection");
    }
    verbs
}

/// `/version`.
pub fn version() -> Value {
    json!({
        "major": "1",
        "minor": "34",
        "gitVersion": format!("{VERSION}+cave"),
        "gitCommit": "",
        "gitTreeState": "",
        "buildDate": "1970-01-01T00:00:00Z",
        "goVersion": "",
        "compiler": "rustc",
        "platform": format!("{}/{}", std::env::consts::OS, go_arch()),
    })
}

fn go_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// `/api`.
pub fn core_versions() -> Value {
    json!({
        "kind": "APIVersions",
        "versions": ["v1"],
        "serverAddressByClientCIDRs": [{ "clientCIDR": "0.0.0.0/0", "serverAddress": "" }],
    })
}

/// `/apis/{group}`, `None` if there is no such group.
pub fn group(name: &str) -> Option<Value> {
    let mut group = group_without_kind(name)?;
    group["kind"] = "APIGroup".into();
    group["apiVersion"] = "v1".into();
    Some(group)
}

fn group_without_kind(name: &str) -> Option<Value> {
    let kind = KINDS
        .iter()
        .find(|kind| kind.group == name && !name.is_empty())?;
    let version = json!({ "groupVersion": kind.api_version(), "version": kind.version });
    Some(json!({ "name": name, "versions": [version], "preferredVersion": version }))
}

/// `/apis`.
pub fn group_list() -> Value {
    let groups: Vec<Value> = groups()
        .into_iter()
        .filter_map(group_without_kind)
        .collect();
    json!({ "kind": "APIGroupList", "apiVersion": "v1", "groups": groups })
}

/// A route below an object, with the kind of what is sent there.
struct Subresource {
    name: &'static str,
    /// The group, the version and the kind of the body, if it is another one.
    body: Option<(&'static str, &'static str, &'static str)>,
    verbs: &'static [&'static str],
}

fn subresources(kind: &Kind) -> Vec<Subresource> {
    const CHANGE: &[&str] = &["get", "patch", "update"];
    let mut all = Vec::new();
    if kind.kind == "Namespace" {
        all.push(Subresource {
            name: "finalize",
            body: None,
            verbs: &["update"],
        });
    }
    if kind.kind == "Pod" {
        all.push(Subresource {
            name: "binding",
            body: Some(("", "v1", "Binding")),
            verbs: &["create"],
        });
        all.push(Subresource {
            name: "eviction",
            body: Some(("policy", "v1", "Eviction")),
            verbs: &["create"],
        });
    }
    if kind.scale {
        all.push(Subresource {
            name: "scale",
            body: Some(("autoscaling", "v1", "Scale")),
            verbs: CHANGE,
        });
    }
    if kind.status {
        all.push(Subresource {
            name: "status",
            body: None,
            verbs: CHANGE,
        });
    }
    all
}

fn of_group_version(api_version: &str) -> impl Iterator<Item = &'static Kind> + '_ {
    KINDS
        .iter()
        .filter(move |kind| kind.api_version() == api_version)
}

/// The fields a `kubectl` cache compares: it changes when the types do.
fn storage_hash(kind: &Kind) -> String {
    let kind = super::kinds::by_kind(kind.stored).unwrap_or(kind);
    let hash = Sha256::digest(format!("{}/{}/{}", kind.group, kind.version, kind.kind));
    super::base64::encode(&hash[..8])
}

/// `/api/v1` or `/apis/{group}/{version}`.
pub fn resource_list(api_version: &str) -> Option<Value> {
    let mut resources = Vec::new();
    for kind in of_group_version(api_version) {
        let mut resource = json!({
            "name": kind.plural,
            "singularName": kind.singular,
            "namespaced": kind.namespaced,
            "kind": kind.kind,
            "verbs": verbs(kind),
            "storageVersionHash": storage_hash(kind),
        });
        if !kind.short.is_empty() {
            resource["shortNames"] = json!(kind.short);
        }
        if !kind.categories.is_empty() {
            resource["categories"] = json!(kind.categories);
        }
        resources.push(resource);
        for sub in subresources(kind) {
            let mut resource = json!({
                "name": format!("{}/{}", kind.plural, sub.name),
                "singularName": "",
                "namespaced": kind.namespaced,
                "kind": sub.body.map_or(kind.kind, |(_, _, kind)| kind),
                "verbs": sub.verbs,
            });
            if let Some((group, version, _)) = sub.body.filter(|(group, ..)| *group != kind.group) {
                resource["group"] = group.into();
                resource["version"] = version.into();
            }
            resources.push(resource);
        }
    }
    (!resources.is_empty()).then(|| {
        json!({
            "kind": "APIResourceList",
            "apiVersion": "v1",
            "groupVersion": api_version,
            "resources": resources,
        })
    })
}

/// All of it in one answer: `/api` or `/apis` as an
/// `APIGroupDiscoveryList` of `apidiscovery.k8s.io/v2`.
pub fn aggregated(core: bool) -> Value {
    let names = if core { vec![""] } else { groups() };
    let items: Vec<Value> = names
        .into_iter()
        .map(|group| {
            let kinds: Vec<&Kind> = KINDS.iter().filter(|kind| kind.group == group).collect();
            let resources: Vec<Value> = kinds
                .iter()
                .map(|kind| {
                    let scope = if kind.namespaced { "Namespaced" } else { "Cluster" };
                    let response = |(group, version, kind): (&str, &str, &str)| {
                        json!({ "group": group, "version": version, "kind": kind })
                    };
                    let own = (kind.group, kind.version, kind.kind);
                    let mut resource = json!({
                        "resource": kind.plural,
                        "responseKind": response(own),
                        "scope": scope,
                        "singularResource": kind.singular,
                        "verbs": verbs(kind),
                    });
                    if !kind.short.is_empty() {
                        resource["shortNames"] = json!(kind.short);
                    }
                    if !kind.categories.is_empty() {
                        resource["categories"] = json!(kind.categories);
                    }
                    let below: Vec<Value> = subresources(kind)
                        .iter()
                        .map(|sub| {
                            json!({
                                "subresource": sub.name,
                                "responseKind": response(sub.body.unwrap_or(own)),
                                "verbs": sub.verbs,
                            })
                        })
                        .collect();
                    if !below.is_empty() {
                        resource["subresources"] = below.into();
                    }
                    resource
                })
                .collect();
            let version = kinds.first().map_or("v1", |kind| kind.version);
            let mut metadata = json!({ "creationTimestamp": null });
            if !group.is_empty() {
                metadata["name"] = group.into();
            }
            json!({
                "metadata": metadata,
                "versions": [{ "version": version, "resources": resources, "freshness": "Current" }],
            })
        })
        .collect();
    json!({
        "kind": "APIGroupDiscoveryList",
        "apiVersion": "apidiscovery.k8s.io/v2",
        "metadata": {},
        "items": items,
    })
}

// ── OpenAPI ───────────────────────────────────────────────────────────────────

/// `/openapi/v3`: where the document of each group is.
pub fn openapi_index() -> Value {
    let mut paths = Map::new();
    let versions: BTreeSet<String> = KINDS.iter().map(Kind::api_version).collect();
    for version in versions {
        let path = if version.contains('/') {
            format!("apis/{version}")
        } else {
            format!("api/{version}")
        };
        let hash: String = Sha256::digest(openapi(&version).unwrap_or_default().to_string())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        let url = format!("/openapi/v3/{path}?hash={hash}");
        paths.insert(path, json!({ "serverRelativeURL": url }));
    }
    json!({ "paths": paths })
}

/// `/openapi/v3/api/v1` or `/openapi/v3/apis/{group}/{version}`: the paths of
/// a group and the types they use.
pub fn openapi(api_version: &str) -> Option<Value> {
    let kinds: Vec<&Kind> = of_group_version(api_version).collect();
    let first = kinds.first()?;
    let mut paths = Map::new();
    let mut used = BTreeSet::new();
    for kind in &kinds {
        let below = if kind.namespaced {
            "/namespaces/{namespace}"
        } else {
            ""
        };
        let list = format!("{}{below}/{}", first.root(), kind.plural);
        if kind.namespaced {
            let all = format!("{}/{}", first.root(), kind.plural);
            paths.insert(all, path_item(kind, false, kind.object, &["get"]));
        }
        paths.insert(
            format!("{list}/{{name}}"),
            path_item(
                kind,
                kind.namespaced,
                kind.object,
                &["get", "put", "patch", "delete"],
            ),
        );
        for sub in subresources(kind) {
            let methods: &[&str] = if sub.verbs == ["create"] {
                &["post"]
            } else if sub.verbs == ["update"] {
                &["put"]
            } else {
                &["get", "put", "patch"]
            };
            let object = match sub.body {
                Some((group, version, name)) => {
                    let group = if group.is_empty() { "core" } else { group };
                    format!("io.k8s.api.{group}.{version}.{name}")
                }
                None => kind.object.to_string(),
            };
            let path = format!("{list}/{{name}}/{}", sub.name);
            paths.insert(path, path_item(kind, kind.namespaced, &object, methods));
            collect(&schema::root(&object), &mut used);
        }
        paths.insert(
            list,
            path_item(
                kind,
                kind.namespaced,
                kind.object,
                &["get", "post", "delete"],
            ),
        );
        collect(&schema::root(kind.object), &mut used);
    }
    for name in ["DeleteOptions", "Status"] {
        collect(
            &schema::root(&format!("io.k8s.apimachinery.pkg.apis.meta.v1.{name}")),
            &mut used,
        );
    }
    let mut schemas: Map<String, Value> = used
        .iter()
        .map(|name| (name.clone(), object_schema(name)))
        .collect();
    for kind in kinds {
        if let Some(schema) = schemas.get_mut(kind.object) {
            schema["x-kubernetes-group-version-kind"] = json!([group_version_kind(kind)]);
        }
    }
    Some(json!({
        "openapi": "3.0.0",
        "info": { "title": "Kubernetes", "version": format!("{VERSION}+cave") },
        "paths": paths,
        "components": { "schemas": schemas },
    }))
}

fn group_version_kind(kind: &Kind) -> Value {
    json!({ "group": kind.group, "version": kind.version, "kind": kind.kind })
}

/// The operations on one path, with the parameters that clients look for.
fn path_item(kind: &Kind, in_namespace: bool, object: &str, methods: &[&str]) -> Value {
    let reference = json!({ "$ref": format!("#/components/schemas/{object}") });
    let content = json!({ "application/json": { "schema": reference } });
    let mut item = Map::new();
    for method in methods {
        let mut names = Vec::new();
        if *method != "get" {
            names.push("dryRun");
        }
        if matches!(*method, "post" | "put" | "patch") {
            names.extend(["fieldManager", "fieldValidation"]);
        }
        if *method == "patch" {
            names.push("force");
        }
        let parameters: Vec<Value> = names
            .iter()
            .map(|name| {
                let kind = if *name == "force" { "boolean" } else { "string" };
                json!({ "name": name, "in": "query", "schema": { "type": kind, "uniqueItems": true } })
            })
            .collect();
        let mut operation = json!({
            "parameters": parameters,
            "responses": { "200": { "description": "OK", "content": content } },
            "x-kubernetes-group-version-kind": group_version_kind(kind),
        });
        match *method {
            "post" | "put" => {
                operation["requestBody"] = json!({ "required": true, "content": content })
            }
            "patch" => {
                let types = [
                    "application/apply-patch+yaml",
                    "application/json-patch+json",
                    "application/merge-patch+json",
                    "application/strategic-merge-patch+json",
                ];
                let content: Map<String, Value> = types
                    .iter()
                    .map(|t| (t.to_string(), json!({ "schema": { "type": "object" } })))
                    .collect();
                operation["requestBody"] = json!({ "required": true, "content": content });
            }
            _ => {}
        }
        item.insert(method.to_string(), operation);
    }
    let path_parameter = |name: &str| json!({ "name": name, "in": "path", "required": true, "schema": { "type": "string", "uniqueItems": true } });
    if in_namespace {
        item.insert("parameters".into(), json!([path_parameter("namespace")]));
    }
    Value::Object(item)
}

/// The names of all types that `node` leads to.
fn collect(node: &Node, used: &mut BTreeSet<String>) {
    if node.kind == Type::Object && used.insert(node.object.clone()) {
        node.fields()
            .values()
            .for_each(|field| collect(field, used));
    }
    if let Some(elem) = &node.elem {
        collect(elem, used);
    }
}

fn object_schema(name: &str) -> Value {
    let object = schema::object(name);
    let properties: Map<String, Value> = object
        .fields
        .iter()
        .map(|(name, node)| (name.clone(), node_schema(node)))
        .collect();
    let required: Vec<&String> = object
        .fields
        .iter()
        .filter(|(_, node)| node.required)
        .map(|(name, _)| name)
        .collect();
    let mut schema = json!({ "type": "object", "properties": properties });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    if object.atomic {
        schema["x-kubernetes-map-type"] = "atomic".into();
    }
    schema
}

fn node_schema(node: &Node) -> Value {
    let elem = || {
        node.elem
            .as_ref()
            .map_or(json!({}), |elem| node_schema(elem))
    };
    let mut schema = match node.kind {
        Type::String => json!({ "type": "string" }),
        Type::Bool => json!({ "type": "boolean" }),
        Type::Int32 => json!({ "type": "integer", "format": "int32" }),
        Type::Int64 => json!({ "type": "integer", "format": "int64" }),
        Type::Float => json!({ "type": "number", "format": "double" }),
        Type::Bytes => json!({ "type": "string", "format": "byte" }),
        Type::Quantity => json!({ "oneOf": [{ "type": "string" }, { "type": "number" }] }),
        Type::IntStr => {
            json!({ "format": "int-or-string", "oneOf": [{ "type": "integer" }, { "type": "string" }] })
        }
        Type::Time | Type::MicroTime => json!({ "type": "string", "format": "date-time" }),
        Type::Any => json!({ "type": "object" }),
        Type::Object => {
            json!({ "allOf": [{ "$ref": format!("#/components/schemas/{}", node.object) }] })
        }
        Type::List => json!({ "type": "array", "items": elem() }),
        Type::Map => json!({ "type": "object", "additionalProperties": elem() }),
    };
    if node.kind == Type::List {
        schema["x-kubernetes-list-type"] = match node.list_type {
            ListType::Atomic => "atomic",
            ListType::Set => "set",
            ListType::Map => "map",
        }
        .into();
        if !node.list_keys.is_empty() {
            schema["x-kubernetes-list-map-keys"] = json!(node.list_keys);
        }
    }
    if node.atomic_map {
        schema["x-kubernetes-map-type"] = "atomic".into();
    }
    if !node.patch_strategy.is_empty() {
        schema["x-kubernetes-patch-strategy"] = node.patch_strategy.as_str().into();
    }
    if !node.patch_key.is_empty() {
        schema["x-kubernetes-patch-merge-key"] = node.patch_key.as_str().into();
    }
    if !node.default.is_empty() {
        schema["default"] = node.default.as_str().into();
    }
    schema
}
