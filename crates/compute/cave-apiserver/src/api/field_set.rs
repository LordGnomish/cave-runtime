// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Sets of fields, and what a server-side apply does with them.
//!
//! Follows sigs.k8s.io/structured-merge-diff v6.3.0 (Apache-2.0): `fieldpath`
//! for the sets and `typed` for the four walks over an object. A field is part
//! of an object, an element of a list that has keys, or a value of a list that
//! is a set. What is atomic is one field, whatever is in it.

use super::names::{self, shortened};
use super::schema::{ListType, Node, Type};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// One step of a path, in the form of `managedFields`: `f:spec`,
/// `k:{"name":"main"}` or `v:"example.com/finalizer"`.
pub type Element = String;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Set {
    members: BTreeSet<Element>,
    children: BTreeMap<Element, Set>,
}

/// The step to a field of an object.
pub fn field(name: &str) -> Element {
    format!("f:{name}")
}

impl Set {
    /// The set with these paths of field names.
    pub fn of(paths: &[&[&str]]) -> Self {
        let mut set = Self::default();
        for path in paths {
            set.insert(&path.iter().map(|name| field(name)).collect::<Vec<_>>());
        }
        set
    }

    pub fn insert(&mut self, path: &[Element]) {
        match path {
            [] => {}
            [last] => {
                self.members.insert(last.clone());
            }
            [first, rest @ ..] => self.children.entry(first.clone()).or_default().insert(rest),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty() && self.children.values().all(Self::is_empty)
    }

    fn below(&self, element: &str) -> Option<&Self> {
        self.children.get(element).filter(|set| !set.is_empty())
    }

    pub fn union(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.extend(other);
        out
    }

    /// Adds everything in `other`.
    pub fn extend(&mut self, other: &Self) {
        self.members.extend(other.members.iter().cloned());
        for (element, set) in &other.children {
            self.children
                .entry(element.clone())
                .or_default()
                .extend(set);
        }
    }

    pub fn intersection(&self, other: &Self) -> Self {
        let mut out = Self {
            members: self.members.intersection(&other.members).cloned().collect(),
            children: BTreeMap::new(),
        };
        for (element, set) in &self.children {
            if let Some(other) = other.children.get(element) {
                let both = set.intersection(other);
                if !both.is_empty() {
                    out.children.insert(element.clone(), both);
                }
            }
        }
        out
    }

    pub fn difference(&self, other: &Self) -> Self {
        let mut out = Self {
            members: self.members.difference(&other.members).cloned().collect(),
            children: BTreeMap::new(),
        };
        for (element, set) in &self.children {
            let rest = match other.children.get(element) {
                Some(other) => set.difference(other),
                None => set.clone(),
            };
            if !rest.is_empty() {
                out.children.insert(element.clone(), rest);
            }
        }
        out
    }

    /// Only what is at or below this field of the object.
    pub fn only(&self, name: &str) -> Self {
        let element = field(name);
        let mut out = Self::default();
        if self.members.contains(&element) {
            out.members.insert(element.clone());
        }
        if let Some(set) = self.children.get(&element) {
            out.children.insert(element, set.clone());
        }
        out
    }

    /// Without what is at or below the field that this path leads to.
    pub fn without(mut self, path: &[&str]) -> Self {
        let [name, rest @ ..] = path else {
            return Self::default();
        };
        let element = field(name);
        if rest.is_empty() {
            self.members.remove(&element);
        }
        if let Some(below) = self.children.remove(&element) {
            let below = below.without(rest);
            if !below.is_empty() {
                self.children.insert(element, below);
            }
        }
        self
    }

    /// With every named field that something below it is in the set of.
    fn with_named_fields(&self, node: Option<&Node>) -> Self {
        let mut out = Self {
            members: self.members.clone(),
            children: BTreeMap::new(),
        };
        for (element, set) in &self.children {
            let below = node.and_then(|node| match element.strip_prefix("f:") {
                Some(name) => {
                    if node.kind == Type::Object && node.fields().contains_key(name) {
                        out.members.insert(element.clone());
                    }
                    node.child(name)
                }
                None => node.elem.as_deref(),
            });
            out.children
                .insert(element.clone(), set.with_named_fields(below));
        }
        out
    }

    /// The paths in the set as Kubernetes shows them in a message, or the first
    /// ones if there are many.
    pub fn paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.add_paths("", &mut out);
        out
    }

    fn add_paths(&self, before: &str, out: &mut Vec<String>) {
        for element in self.members.iter().take(names::MOST) {
            names::add(out, || format!("{before}{}", show(element)));
        }
        for (element, set) in &self.children {
            if out.len() >= names::MOST {
                return;
            }
            if !set.is_empty() {
                set.add_paths(&shortened(format!("{before}{}", show(element))), out);
            }
        }
    }

    /// The JSON of `fieldsV1`.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        for element in &self.members {
            out.insert(element.clone(), Value::Object(Map::new()));
        }
        for (element, set) in &self.children {
            if set.is_empty() {
                continue;
            }
            let mut below = set.to_json();
            if self.members.contains(element) {
                if let Value::Object(below) = &mut below {
                    below.insert(".".into(), Value::Object(Map::new()));
                }
            }
            out.insert(element.clone(), below);
        }
        Value::Object(out)
    }

    /// Reads `fieldsV1`; `None` if it is something else.
    pub fn from_json(json: &Value) -> Option<Self> {
        let mut out = Self::default();
        for (element, below) in json.as_object()? {
            if element == "." {
                continue;
            }
            let element = canonical(element)?;
            let fields = below.as_object()?;
            if fields.is_empty() || fields.contains_key(".") {
                out.members.insert(element.clone());
            }
            let below = Self::from_json(below)?;
            if !below.is_empty() {
                out.children.insert(element, below);
            }
        }
        Some(out)
    }
}

/// An element in the one form it has here: the keys in their order.
fn canonical(element: &str) -> Option<Element> {
    let (kind, rest) = element.split_at_checked(2)?;
    match kind {
        "f:" | "i:" => Some(element.to_string()),
        "v:" => Some(format!("v:{}", serde_json::from_str::<Value>(rest).ok()?)),
        "k:" => {
            let keys: BTreeMap<String, Value> = serde_json::from_str(rest).ok()?;
            Some(key_element(&keys))
        }
        _ => None,
    }
}

fn key_element(keys: &BTreeMap<String, Value>) -> Element {
    let keys: Vec<String> = keys
        .iter()
        .map(|(name, value)| format!("{}:{value}", Value::from(name.as_str())))
        .collect();
    format!("k:{{{}}}", keys.join(","))
}

fn show(element: &str) -> String {
    match element.split_at_checked(2) {
        Some(("f:", name)) => format!(".{name}"),
        Some(("v:", value)) => format!("[={value}]"),
        Some(("k:", keys)) => {
            let keys: BTreeMap<String, Value> = serde_json::from_str(keys).unwrap_or_default();
            let keys: Vec<String> = keys.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!("[{}]", keys.join(","))
        }
        _ => format!("[{}]", element.trim_start_matches("i:")),
    }
}

/// The step to an element of a list that is a set or has keys.
fn element_of(list: &Node, item: &Value) -> Result<Element, String> {
    if list.list_type == ListType::Set {
        return match item {
            Value::Object(_) => {
                Err("associative list without keys has an element that's a map type".into())
            }
            Value::Array(_) => Err("not supported: associative list with lists as elements".into()),
            Value::Null => {
                Err("associative list without keys has an element that's an explicit null".into())
            }
            value => Ok(format!("v:{value}")),
        };
    }
    let Value::Object(fields) = item else {
        return Err(if item.is_null() {
            "associative list with keys may not have a null element".into()
        } else {
            "associative list with keys may not have non-map elements".into()
        });
    };
    let mut keys = BTreeMap::new();
    for name in &list.list_keys {
        if let Some(value) = fields.get(name) {
            keys.insert(name.clone(), value.clone());
        } else if let Some(node) = list.elem.as_ref().and_then(|elem| elem.child(name)) {
            if !node.default.is_empty() {
                keys.insert(name.clone(), node.default.as_str().into());
            }
        }
    }
    if keys.is_empty() {
        return Err(format!(
            "associative list with keys has an element that omits all key fields {:?} (and \
             doesn't have default values for any key fields)",
            list.list_keys
        )
        .replace("\", \"", "\" \""));
    }
    Ok(key_element(&keys))
}

/// How a walk goes on below a value.
enum Below<'a> {
    /// Not at all: the value is one field.
    Leaf,
    Fields,
    Items(&'a Node),
}

fn below(node: &Node) -> Below<'_> {
    match node.kind {
        Type::Object if !node.atomic_map && !super::schema::object(&node.object).atomic => {
            Below::Fields
        }
        Type::Map if !node.atomic_map => Below::Fields,
        Type::List if node.list_type != ListType::Atomic => match &node.elem {
            Some(elem) => Below::Items(elem),
            None => Below::Leaf,
        },
        _ => Below::Leaf,
    }
}

fn is_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(fields)) => fields.is_empty(),
        _ => false,
    }
}

fn items(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// Checks a configuration that is to be applied: every field has to be known
/// and of the right type, and no element of a list may be there twice. The
/// errors are the ones for a message.
pub fn check(value: &Value, node: &Node, errors: &mut Vec<String>) {
    check_at(value, node, &mut Vec::new(), errors);
}

fn check_at(value: &Value, node: &Node, path: &mut Vec<Element>, errors: &mut Vec<String>) {
    let at = |path: &[Element]| -> String { path.iter().map(|element| show(element)).collect() };
    let mut wrong = |expected: &str| {
        names::add(errors, || {
            let got = match value {
                Value::String(text) => format!("&value.valueUnstructured{{Value:{text:?}}}"),
                other => format!("&value.valueUnstructured{{Value:{other}}}"),
            };
            format!("{}: expected {expected}, got {got}", at(path))
        });
    };
    match (node.kind, value) {
        (_, Value::Null) | (Type::Any, _) => {}
        (Type::Object | Type::Map, Value::Object(fields)) => {
            for (name, value) in fields {
                path.push(field(name));
                match node.child(name) {
                    Some(node) => check_at(value, node, path, errors),
                    None => names::add(errors, || {
                        format!("{}: field not declared in schema", at(path))
                    }),
                }
                path.pop();
            }
        }
        (Type::List, Value::Array(items)) => {
            let mut seen = BTreeSet::new();
            for (index, item) in items.iter().enumerate() {
                let element = if node.list_type == ListType::Atomic {
                    format!("i:{index}")
                } else {
                    match element_of(node, item) {
                        Ok(element) => element,
                        Err(why) => {
                            names::add(errors, || format!("{}: element {index}: {why}", at(path)));
                            return;
                        }
                    }
                };
                if !seen.insert(element.clone()) {
                    names::add(errors, || {
                        let shown = show(&element);
                        format!("{}: duplicate entries for key {shown}", at(path))
                    });
                }
                if let Some(elem) = &node.elem {
                    path.push(element);
                    check_at(item, elem, path, errors);
                    path.pop();
                }
            }
        }
        (Type::Object | Type::Map, _) => wrong("map"),
        (Type::List, _) => wrong("list"),
        (_, Value::Object(_) | Value::Array(_)) => wrong("any scalar"),
        (Type::String | Type::Bytes | Type::Time | Type::MicroTime, value)
            if !value.is_string() =>
        {
            wrong("string");
        }
        (Type::Int32 | Type::Int64 | Type::Float, value) if !value.is_number() => {
            wrong("numeric (int or float)");
        }
        (Type::Bool, value) if !value.is_boolean() => wrong("boolean"),
        _ => {}
    }
}

/// Every field that `value` sets.
pub fn fields_of(value: &Value, node: &Node) -> Set {
    let mut set = Set::default();
    collect(value, node, &mut Vec::new(), &mut set);
    set
}

fn collect(value: &Value, node: &Node, path: &mut Vec<Element>, set: &mut Set) {
    match below(node) {
        Below::Leaf => set.insert(path),
        Below::Fields => {
            let Value::Object(fields) = value else { return };
            for (name, value) in fields {
                path.push(field(name));
                if let Some(node) = node.child(name) {
                    collect(value, node, path, set);
                }
                let empty = value.is_null() || value.as_object().is_some_and(Map::is_empty);
                if empty || node.kind == Type::Map {
                    set.insert(path);
                }
                path.pop();
            }
        }
        Below::Items(elem) => {
            let found: Vec<_> = items(Some(value))
                .iter()
                .filter_map(|item| Some((element_of(node, item).ok()?, item)))
                .collect();
            let mut times: HashMap<&Element, usize> = HashMap::new();
            for (element, _) in &found {
                *times.entry(element).or_default() += 1;
            }
            for (element, item) in &found {
                path.push(element.clone());
                // An element that is there twice is one field.
                if times.get(element) == Some(&1) {
                    collect(item, elem, path, set);
                }
                set.insert(path);
                path.pop();
            }
        }
    }
}

/// The fields that differ between two states of an object.
#[derive(Debug, Default)]
pub struct Comparison {
    pub added: Set,
    pub modified: Set,
    pub removed: Set,
}

pub fn compare(old: &Value, new: &Value, node: &Node) -> Comparison {
    let mut found = Comparison::default();
    differ(Some(old), Some(new), node, &mut Vec::new(), &mut found);
    found
}

fn differ(
    old: Option<&Value>,
    new: Option<&Value>,
    node: &Node,
    path: &mut Vec<Element>,
    found: &mut Comparison,
) {
    let below = below(node);
    if matches!(below, Below::Leaf) || is_empty(old) && is_empty(new) {
        match (old, new) {
            (None, None) => {}
            (None, _) => found.added.insert(path),
            (_, None) => found.removed.insert(path),
            (old, new) if old != new => found.modified.insert(path),
            _ => {}
        }
        return;
    }
    match below {
        Below::Leaf => {}
        Below::Fields => {
            let old = old.and_then(Value::as_object);
            let new = new.and_then(Value::as_object);
            let names: BTreeSet<&String> = old
                .into_iter()
                .chain(new)
                .flat_map(|fields| fields.keys())
                .collect();
            for name in names {
                let Some(node) = node.child(name) else {
                    continue;
                };
                path.push(field(name));
                let (old, new) = (old.and_then(|o| o.get(name)), new.and_then(|n| n.get(name)));
                differ(old, new, node, path, found);
                path.pop();
            }
        }
        Below::Items(elem) => {
            let mut elements: BTreeMap<Element, (Vec<&Value>, Vec<&Value>)> = BTreeMap::new();
            for item in items(old) {
                if let Ok(element) = element_of(node, item) {
                    elements.entry(element).or_default().0.push(item);
                }
            }
            for item in items(new) {
                if let Ok(element) = element_of(node, item) {
                    elements.entry(element).or_default().1.push(item);
                }
            }
            for (element, (old, new)) in elements {
                path.push(element);
                match (&old[..], &new[..]) {
                    ([] | [_], [] | [_]) => {
                        differ(
                            old.first().copied(),
                            new.first().copied(),
                            elem,
                            path,
                            found,
                        );
                    }
                    ([_, _, ..], [_, _, ..]) => {
                        if old != new {
                            found.modified.insert(path);
                        }
                    }
                    ([_, _, ..], _) => {
                        if let Some(new) = new.first() {
                            differ(None, Some(new), elem, path, found);
                        }
                        found.removed.insert(path);
                    }
                    (_, _) => {
                        if let Some(old) = old.first() {
                            differ(Some(old), None, elem, path, found);
                        }
                        found.added.insert(path);
                    }
                }
                path.pop();
            }
        }
    }
    match (old, new) {
        (None, _) => found.added.insert(path),
        (_, None) => found.removed.insert(path),
        _ => {}
    }
}

/// `live` with what `applied` sets.
pub fn merge(live: &Value, applied: &Value, node: &Node) -> Value {
    merged(Some(live), Some(applied), node).unwrap_or(Value::Null)
}

fn merged(live: Option<&Value>, applied: Option<&Value>, node: &Node) -> Option<Value> {
    let below = below(node);
    if matches!(below, Below::Leaf) || is_empty(live) && is_empty(applied) {
        return applied.or(live).cloned();
    }
    match below {
        Below::Leaf => None,
        Below::Fields => {
            let live = live.and_then(Value::as_object);
            let applied = applied.and_then(Value::as_object);
            let names: BTreeSet<&String> = live
                .into_iter()
                .chain(applied)
                .flat_map(|fields| fields.keys())
                .collect();
            let mut out = Map::new();
            for name in names {
                let live = live.and_then(|fields| fields.get(name));
                let applied = applied.and_then(|fields| fields.get(name));
                let value = match node.child(name) {
                    Some(node) => merged(live, applied, node),
                    None => applied.or(live).cloned(),
                };
                if let Some(value) = value {
                    out.insert(name.clone(), value);
                }
            }
            (!out.is_empty()).then_some(Value::Object(out))
        }
        Below::Items(elem) => {
            let out = merged_items(items(live), items(applied), node, elem);
            (!out.is_empty()).then_some(Value::Array(out))
        }
    }
}

/// Merges two lists so that the elements of `applied` keep their order and
/// the others stay where they are, as far as both can be had (`merge.go`,
/// `visitListItems`).
fn merged_items(live: &[Value], applied: &[Value], node: &Node, elem: &Node) -> Vec<Value> {
    let named = |list: &[Value]| -> Vec<(Element, Value)> {
        let mut named = Vec::new();
        for item in list {
            if let Ok(element) = element_of(node, item) {
                named.push((element, item.clone()));
            }
        }
        named
    };
    let (left, right) = (named(live), named(applied));
    // The elements by their names; one that is there twice is not merged.
    let mut ours: HashMap<&str, Option<&Value>> = HashMap::new();
    for (element, value) in &left {
        let there = ours.entry(element);
        there
            .and_modify(|value| *value = None)
            .or_insert(Some(value));
    }
    let theirs: HashSet<&str> = right.iter().map(|(element, _)| element.as_str()).collect();
    let single = |name: &str| ours.get(name).copied().flatten();

    let mut shared = right
        .iter()
        .map(|(e, _)| e)
        .filter(|e| ours.contains_key(e.as_str()));
    let mut next_shared = shared.next();
    let mut done: BTreeSet<&Element> = BTreeSet::new();
    let mut out = Vec::new();
    let (mut l, mut r) = (0, 0);
    while l < left.len() || r < right.len() {
        if l < left.len() && r < right.len() {
            let name = &left[l].0;
            if *name == right[r].0 {
                done.insert(name);
                out.extend(merged(single(name), Some(&right[r].1), elem));
                l += 1;
                r += 1;
                next_shared = shared.next();
                continue;
            }
            if theirs.contains(name.as_str()) && next_shared.is_some_and(|next| next != name) {
                l += 1;
                continue;
            }
        }
        if l < left.len() {
            let name = &left[l].0;
            if !theirs.contains(name.as_str()) {
                out.push(left[l].1.clone());
                l += 1;
                continue;
            } else if done.contains(name) {
                l += 1;
            }
        }
        if r < right.len() {
            let name = &right[r].0;
            done.insert(name);
            out.extend(merged(single(name), Some(&right[r].1), elem));
            r += 1;
            if next_shared == Some(name) {
                next_shared = shared.next();
            }
        }
    }
    out
}

/// `value` without the fields in `gone`.
pub fn remove(value: &Value, gone: &Set, node: &Node) -> Value {
    match (below(node), value) {
        (Below::Fields, Value::Object(fields)) => {
            let mut out = Map::new();
            for (name, value) in fields {
                let element = field(name);
                if gone.members.contains(&element) {
                    continue;
                }
                let value = match (gone.below(&element), node.child(name)) {
                    (Some(gone), Some(node)) => remove(value, gone, node),
                    _ => value.clone(),
                };
                out.insert(name.clone(), value);
            }
            if out.is_empty() && !fields.is_empty() {
                Value::Null
            } else {
                Value::Object(out)
            }
        }
        (Below::Items(elem), Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                let Ok(element) = element_of(node, item) else {
                    continue;
                };
                if gone.members.contains(&element) {
                    continue;
                }
                out.push(match gone.below(&element) {
                    Some(gone) => remove(item, gone, elem),
                    None => item.clone(),
                });
            }
            if out.is_empty() {
                Value::Null
            } else {
                Value::Array(out)
            }
        }
        _ => value.clone(),
    }
}

/// Takes out of `merged` what a manager applied the last time (`last`), does
/// not apply now and nobody else has (`owned` is what all managers have now,
/// this one included). `update.go`, `prune`.
pub fn prune(merged: &Value, last: &Set, owned: &Set, node: &Node) -> Value {
    if last.is_empty() {
        return merged.clone();
    }
    let named = |set: &Set| set.with_named_fields(Some(node));
    let last = named(last);
    let all = named(&fields_of(merged, node));
    let kept = |value: &Value| named(&fields_of(value, node));

    let pruned = remove(merged, &last, node);
    let pruned = remove(
        merged,
        &all.difference(&kept(&pruned).union(&named(owned))),
        node,
    );
    remove(
        merged,
        &all.difference(&kept(&pruned)).intersection(&last),
        node,
    )
}
