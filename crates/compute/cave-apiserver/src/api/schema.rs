// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The types of the Kubernetes API, as data.
//!
//! `schema/kubernetes-1.34.json` is written by `schema/generate.go` from the Go
//! types and the OpenAPI specification of Kubernetes 1.34. It says for every
//! type which fields there are and what they hold, which of them appear even
//! when they are empty, and how lists and maps are merged.

use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

/// What a field, an element of a list or a value of a map holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Type {
    String,
    Bool,
    Int32,
    Int64,
    Float,
    /// Base-64 text.
    Bytes,
    Quantity,
    /// An integer or a string.
    IntStr,
    Time,
    MicroTime,
    /// Whatever the client sends.
    Any,
    Object,
    List,
    Map,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListType {
    /// Replaced as a whole. The type of a list that names none.
    #[default]
    Atomic,
    /// Plain values, each at most once.
    Set,
    /// Objects that are told apart by `list_keys`.
    Map,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Node {
    #[serde(rename = "type")]
    pub kind: Type,
    #[serde(rename = "ref", default)]
    pub object: String,
    #[serde(default)]
    pub elem: Option<Box<Node>>,
    /// Left out of the JSON when it is empty.
    #[serde(default)]
    pub omit_empty: bool,
    /// `false`, 0 and "" are values here, not the lack of one.
    #[serde(default)]
    pub pointer: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub list_type: ListType,
    #[serde(default)]
    pub list_keys: Vec<String>,
    #[serde(default)]
    pub atomic_map: bool,
    #[serde(default)]
    pub patch_strategy: String,
    #[serde(default)]
    pub patch_key: String,
    #[serde(rename = "enum", default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub default: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Object {
    /// Replaced as a whole by an apply.
    #[serde(default)]
    pub atomic: bool,
    pub fields: BTreeMap<String, Node>,
    /// The names of the fields by their numbers in protobuf. One with a `+` is
    /// the name of a [`part`].
    #[serde(default)]
    pub proto: BTreeMap<u32, String>,
}

#[derive(Debug, Deserialize)]
struct File {
    source: String,
    types: HashMap<String, Object>,
    parts: HashMap<String, BTreeMap<u32, String>>,
}

static FILE: LazyLock<File> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../schema/kubernetes-1.34.json"))
        .expect("the schema is part of the program and `every_type_is_there` reads it")
});

/// Where the types come from.
pub fn source() -> &'static str {
    &FILE.source
}

/// All types by their name in the OpenAPI specification.
pub fn types() -> impl Iterator<Item = (&'static str, &'static Object)> {
    FILE.types
        .iter()
        .map(|(name, object)| (name.as_str(), object))
}

/// The type with this name. `every_type_is_there` holds for every name in the
/// file and in the table of kinds.
pub fn object(name: &str) -> &'static Object {
    static NONE: Object = Object {
        atomic: false,
        fields: BTreeMap::new(),
        proto: BTreeMap::new(),
    };
    FILE.types.get(name).unwrap_or(&NONE)
}

/// The fields, by their numbers in protobuf, of a message that is a part of an
/// object in JSON.
pub fn part(name: &str) -> Option<&'static BTreeMap<u32, String>> {
    FILE.parts.get(name)
}

/// A node for an object of this type, as the root of a walk.
pub fn root(name: &str) -> Node {
    Node {
        kind: Type::Object,
        object: name.to_string(),
        elem: None,
        omit_empty: false,
        pointer: false,
        required: true,
        list_type: ListType::Atomic,
        list_keys: Vec::new(),
        atomic_map: false,
        patch_strategy: String::new(),
        patch_key: String::new(),
        values: Vec::new(),
        default: String::new(),
    }
}

impl Node {
    /// The fields of the object this node holds; none if it holds none.
    pub fn fields(&self) -> &'static BTreeMap<String, Node> {
        &object(&self.object).fields
    }

    /// The node of a field of an object, or of a value of a map.
    pub fn child(&self, name: &str) -> Option<&Node> {
        match self.kind {
            Type::Object => self.fields().get(name),
            Type::Map => self.elem.as_deref(),
            _ => None,
        }
    }

    /// The name of the type in Go, as the messages of Kubernetes have it.
    pub fn go_type(&self) -> String {
        match self.kind {
            Type::String => "string".into(),
            Type::Bool => "bool".into(),
            Type::Int32 => "int32".into(),
            Type::Int64 => "int64".into(),
            Type::Float => "float64".into(),
            Type::Bytes => "[]uint8".into(),
            Type::Quantity => "resource.Quantity".into(),
            Type::IntStr => "intstr.IntOrString".into(),
            Type::Time => "v1.Time".into(),
            Type::MicroTime => "v1.MicroTime".into(),
            Type::Any => "runtime.RawExtension".into(),
            Type::Object => {
                let mut parts = self.object.rsplit('.');
                let name = parts.next().unwrap_or_default();
                let version = parts.next().unwrap_or_default();
                format!("{version}.{name}")
            }
            Type::List => format!("[]{}", self.elem_go_type()),
            Type::Map => format!("map[string]{}", self.elem_go_type()),
        }
    }

    fn elem_go_type(&self) -> String {
        self.elem.as_ref().map(|e| e.go_type()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_is_there() {
        fn check(node: &Node, at: &str) {
            match node.kind {
                Type::Object => assert!(FILE.types.contains_key(&node.object), "{at}"),
                Type::List | Type::Map => check(node.elem.as_ref().expect(at), at),
                _ => {}
            }
            assert_eq!(
                node.list_type == ListType::Map,
                !node.list_keys.is_empty(),
                "{at}"
            );
        }
        for (name, object) in types() {
            for (field, node) in &object.fields {
                check(node, &format!("{name}.{field}"));
            }
        }
        for kind in crate::api::kinds::KINDS {
            assert!(FILE.types.contains_key(kind.object), "{}", kind.kind);
        }
        assert!(source().starts_with("kubernetes/kubernetes v1.34"));
    }
}
