// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Strategic merge patch: a merge patch that knows the types, so that lists
//! are merged by the key of their elements.
//!
//! Follows kubernetes/kubernetes v1.34.0, `staging/src/k8s.io/apimachinery/
//! pkg/util/strategicpatch/patch.go` (Apache-2.0).

use super::schema::{Node, Type};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const DIRECTIVE: &str = "$patch";
const RETAIN_KEYS: &str = "$retainKeys";
const DELETE_FROM_LIST: &str = "$deleteFromPrimitiveList/";
const ORDER: &str = "$setElementOrder/";

type Result<T> = std::result::Result<T, String>;

/// Applies `patch` to an object of the type of `node`.
pub fn strategic_merge_patch(original: Value, patch: Value, node: &Node) -> Result<Value> {
    match (original, patch) {
        (Value::Object(original), Value::Object(patch)) => {
            Ok(Value::Object(merge_map(original, patch, node)?))
        }
        _ => Err("Invalid JSON document".into()),
    }
}

/// How a list is merged: element by element, and by which key.
fn strategy(node: Option<&Node>) -> (bool, &str) {
    let Some(node) = node else {
        return (false, "");
    };
    let merges = node
        .patch_strategy
        .split(',')
        .any(|strategy| strategy == "merge");
    (merges, &node.patch_key)
}

fn no_key(item: &Value, key: &str) -> String {
    format!("map: {item} does not contain declared merge key: {key}")
}

fn no_object(value: &Value) -> String {
    format!("expected a map, but received {value}")
}

/// What tells an element from the others: the value of its key, or itself.
fn identity<'a>(item: &'a Value, key: &str) -> Option<&'a Value> {
    match item {
        Value::Object(fields) => fields.get(key),
        value => Some(value),
    }
}

/// Where the elements of a list are, by their identities; the first one if
/// there are several.
fn positions<'a>(list: &'a [Value], key: &str) -> HashMap<&'a Value, usize> {
    let mut found = HashMap::new();
    for (index, item) in list.iter().enumerate() {
        if let Some(identity) = identity(item, key) {
            found.entry(identity).or_insert(index);
        }
    }
    found
}

fn merge_map(
    mut original: Map<String, Value>,
    mut patch: Map<String, Value>,
    node: &Node,
) -> Result<Map<String, Value>> {
    if let Some(directive) = patch.remove(DIRECTIVE) {
        return match directive.as_str() {
            Some("replace") => Ok(patch),
            Some("delete") => Ok(Map::new()),
            _ => Err(format!("unknown patch type: {directive}")),
        };
    }
    retain_keys(&mut original, &mut patch)?;
    in_order(&mut original, &mut patch, node)?;

    for (name, value) in patch {
        if let Some(name) = name.strip_prefix(DELETE_FROM_LIST) {
            if let (Some(Value::Array(items)), Value::Array(gone)) = (original.get_mut(name), value)
            {
                let gone: HashSet<&Value> = gone.iter().collect();
                items.retain(|item| !gone.contains(item));
            }
            continue;
        }
        if value.is_null() {
            original.remove(&name);
            continue;
        }
        let below = node.child(&name);
        let merged = match (original.remove(&name), value) {
            (Some(Value::Object(old)), Value::Object(new)) => match below {
                Some(below) if below.patch_strategy != "replace" => {
                    Some(Value::Object(merge_map(old, new, below)?))
                }
                Some(_) => Some(Value::Object(new)),
                None => {
                    return Err(format!(
                        "unable to find api field in struct for the json field {name:?}"
                    ))
                }
            },
            (Some(Value::Array(old)), Value::Array(new)) => match strategy(below) {
                (true, key) => Some(Value::Array(merge_list(old, new, key, below)?)),
                _ => Some(Value::Array(new)),
            },
            (_, mut value) => {
                discard_nulls(&mut value);
                without_directives(value)
            }
        };
        if let Some(merged) = merged {
            original.insert(name, merged);
        }
    }
    Ok(original)
}

/// Takes away every field that `$retainKeys` does not name.
fn retain_keys(original: &mut Map<String, Value>, patch: &mut Map<String, Value>) -> Result<()> {
    const WRONG: &str = "invalid patch format of retainKeys";
    let Some(keys) = patch.remove(RETAIN_KEYS) else {
        return Ok(());
    };
    let keys = keys.as_array().ok_or(WRONG)?;
    let keys: HashSet<&str> = keys.iter().filter_map(Value::as_str).collect();
    let retained = |name: &String| keys.contains(name.as_str());
    for (name, value) in patch.iter() {
        let special = name.starts_with(DELETE_FROM_LIST) || name.starts_with(ORDER);
        if !value.is_null() && !special && !retained(name) {
            return Err(WRONG.into());
        }
    }
    original.retain(|name, _| retained(name));
    Ok(())
}

/// Merges the lists that the patch gives an order for, and orders them.
fn in_order(
    original: &mut Map<String, Value>,
    patch: &mut Map<String, Value>,
    node: &Node,
) -> Result<()> {
    let orders: Vec<String> = patch
        .keys()
        .filter(|name| name.starts_with(ORDER))
        .cloned()
        .collect();
    for name in orders {
        const WRONG: &str = "invalid patch format of setElementOrder list";
        let Some(Value::Array(order)) = patch.remove(&name) else {
            return Err(WRONG.into());
        };
        let name = &name[ORDER.len()..];
        let below = node
            .child(name)
            .filter(|node| node.kind == Type::List)
            .ok_or_else(|| {
                format!("unable to find api field in struct for the json field {name:?}")
            })?;
        let (merges, key) = strategy(Some(below));
        let list = |value: Option<&Value>| match value {
            None => Ok(None),
            Some(Value::Array(items)) => Ok(Some(items.clone())),
            Some(_) => Err(WRONG.to_string()),
        };
        let (old, new) = (list(original.get(name))?, list(patch.get(name))?);
        check_order(new.as_deref().unwrap_or_default(), &order, key)?;
        let merged = match (old.clone(), new) {
            (None, None) => continue,
            (Some(old), None) => old,
            (None, Some(new)) => match without_directives(Value::Array(new)) {
                Some(Value::Array(items)) => items,
                _ => continue,
            },
            (Some(old), Some(new)) if merges => merge_list(old, new, key, Some(below))?,
            (Some(_), Some(new)) => new,
        };
        let old = old.unwrap_or_default();
        original.insert(
            name.into(),
            Value::Array(arrange(merged, &order, &old, key)?),
        );
        patch.remove(name);
    }
    Ok(())
}

/// The elements of a patch have to come in the order it asks for.
fn check_order(patch: &[Value], order: &[Value], key: &str) -> Result<()> {
    if patch.is_empty() || order.is_empty() {
        return Ok(());
    }
    let mut order_left = order.iter();
    for item in patch.iter().filter(|item| item.get(DIRECTIVE).is_none()) {
        let wanted = identity(item, key).ok_or_else(|| no_key(item, key))?;
        if !order_left.any(|other| identity(other, key) == Some(wanted)) {
            return Err(format!(
                "The order in patch list:\n{patch:?}\n doesn't match {ORDER} list:\n{order:?}\n"
            ));
        }
    }
    Ok(())
}

/// Puts the elements that `order` names in its order, and the others where
/// they were between them (`normalizeElementOrder`).
fn arrange(merged: Vec<Value>, order: &[Value], before: &[Value], key: &str) -> Result<Vec<Value>> {
    if let Some(item) = merged.iter().find(|item| identity(item, key).is_none()) {
        return Err(no_key(item, key));
    }
    let (order, before) = (positions(order, key), positions(before, key));
    let place = |positions: &HashMap<&Value, usize>, item: &Value| {
        let identity = identity(item, key)?;
        positions.get(identity).copied()
    };
    let (mut named, mut others): (Vec<Value>, Vec<Value>) = merged
        .into_iter()
        .partition(|item| place(&order, item).is_some());
    named.sort_by_key(|item| place(&order, item));
    // Those that were not there come last, in the order they have.
    others.sort_by_key(|item| place(&before, item).unwrap_or(usize::MAX));
    let mut out = Vec::with_capacity(named.len() + others.len());
    let (mut named, mut others) = (named.into_iter().peekable(), others.into_iter().peekable());
    loop {
        let other_first = match (others.peek(), named.peek()) {
            (None, None) => return Ok(out),
            (None, _) => false,
            (_, None) => true,
            (Some(a), Some(b)) => {
                matches!((place(&before, a), place(&before, b)),
                    (Some(a), Some(b)) if a < b)
            }
        };
        out.extend(if other_first {
            others.next()
        } else {
            named.next()
        });
    }
}

fn merge_list(
    mut original: Vec<Value>,
    patch: Vec<Value>,
    key: &str,
    node: Option<&Node>,
) -> Result<Vec<Value>> {
    if original.is_empty() && patch.is_empty() {
        return Ok(original);
    }
    if !original.iter().chain(&patch).any(Value::is_object) {
        // Plain values: each one once.
        let before = original.clone();
        let mut there: HashSet<&Value> = before.iter().collect();
        for value in &patch {
            if there.insert(value) {
                original.push(value.clone());
            }
        }
        return arrange(original, &patch, &before, "");
    }
    if key.is_empty() {
        return Err("cannot merge lists without merge key".into());
    }
    let mut changes = Vec::new();
    let mut replace = false;
    let mut gone = HashSet::new();
    for item in patch {
        match item
            .get(DIRECTIVE)
            .map(|directive| directive.as_str().unwrap_or_default())
        {
            None => changes.push(item),
            Some("replace") => replace = true,
            Some("delete") => {
                let wanted = item.get(key).ok_or_else(|| no_key(&item, key))?;
                gone.insert(wanted.clone());
            }
            Some("merge") => {
                return Err("merging lists cannot yet be specified in the patch".into())
            }
            Some(_) => return Err(format!("unknown patch type: {item}")),
        }
    }
    original.retain(|item| !item.get(key).is_some_and(|key| gone.contains(key)));
    if replace {
        return arrange(changes, &[], &[], key);
    }
    let before = original.clone();
    let elem = node.and_then(|node| node.elem.as_deref());
    let mut there = positions(&before, key);
    for item in &changes {
        let Value::Object(change) = item else {
            return Err(no_object(item));
        };
        if !change.contains_key(key) {
            return Err(no_key(item, key));
        }
        match (
            identity(item, key).and_then(|it| there.get(it)).copied(),
            elem,
        ) {
            (Some(at), Some(elem)) => {
                let Value::Object(old) = original[at].take() else {
                    return Err(no_object(item));
                };
                original[at] = Value::Object(merge_map(old, change.clone(), elem)?);
            }
            (at, _) => {
                if let (None, Some(identity)) = (at, identity(item, key)) {
                    there.insert(identity, original.len());
                }
                original.push(item.clone());
            }
        }
    }
    arrange(original, &changes, &before, key)
}

fn discard_nulls(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|_, value| !value.is_null());
            fields.values_mut().for_each(discard_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(discard_nulls),
        _ => {}
    }
}

/// `value` without the parts that only say how to merge; `None` if it is one.
fn without_directives(value: Value) -> Option<Value> {
    match value {
        Value::Object(fields) if fields.contains_key(DIRECTIVE) => None,
        Value::Object(fields) => Some(Value::Object(
            fields
                .into_iter()
                .filter(|(name, _)| {
                    name != RETAIN_KEYS
                        && !name.starts_with(ORDER)
                        && !name.starts_with(DELETE_FROM_LIST)
                })
                .filter_map(|(name, value)| Some((name, without_directives(value)?)))
                .collect(),
        )),
        Value::Array(items) => Some(Value::Array(
            items.into_iter().filter_map(without_directives).collect(),
        )),
        value => Some(value),
    }
}

#[cfg(test)]
mod tests {
    use super::super::schema::root;
    use super::*;
    use serde_json::json;

    fn pod(original: Value, patch: Value) -> Result<Value> {
        let node = root("io.k8s.api.core.v1.Pod");
        let spec = |spec| json!({ "spec": spec });
        strategic_merge_patch(spec(original), spec(patch), &node).map(|mut pod| pod["spec"].take())
    }

    fn names(list: &Value) -> Vec<&str> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect()
    }

    /// `patch_test.go`, "merge lists of maps", "delete map from nested merging
    /// list", "replace merging list of maps".
    #[test]
    fn a_list_with_a_key_is_merged_by_it() {
        let original = || {
            json!({ "containers": [
            { "name": "a", "image": "a:1", "args": ["x"] }, { "name": "b", "image": "b:1" }] })
        };
        let merged = pod(
            original(),
            json!({ "containers": [
            { "name": "c", "image": "c:1" }, { "name": "a", "image": "a:2" }] }),
        );
        assert_eq!(
            merged.unwrap(),
            json!({ "containers": [
            { "name": "c", "image": "c:1" }, { "name": "a", "image": "a:2", "args": ["x"] },
            { "name": "b", "image": "b:1" }] })
        );
        let deleted = pod(
            original(),
            json!({ "containers": [{ "name": "a", "$patch": "delete" }] }),
        );
        assert_eq!(names(&deleted.unwrap()["containers"]), ["b"]);
        let replaced = pod(
            original(),
            json!({ "containers": [{ "$patch": "replace" }, { "name": "c" }] }),
        );
        assert_eq!(
            replaced.unwrap(),
            json!({ "containers": [{ "name": "c" }] })
        );
        let refused = pod(original(), json!({ "containers": [{ "image": "c" }] })).unwrap_err();
        assert!(
            refused.contains("does not contain declared merge key: name"),
            "{refused}"
        );
    }

    /// "add an item in the middle", "the order of the live list is kept".
    #[test]
    fn the_order_of_a_patch_counts_for_what_it_names() {
        let list = |names: &[&str]| -> Value {
            names.iter().map(|name| json!({ "name": name })).collect()
        };
        for (live, patch, order, expected) in [
            (
                &["a", "b", "c"][..],
                &["d"][..],
                &["a", "d", "b", "c"][..],
                &["a", "d", "b", "c"][..],
            ),
            (&["a", "x", "b"], &[], &["b", "a"], &["x", "b", "a"]),
            (
                &["x", "a", "b"],
                &["c"],
                &["a", "b", "c"],
                &["x", "a", "b", "c"],
            ),
        ] {
            let mut change = json!({ "$setElementOrder/containers": list(order) });
            if !patch.is_empty() {
                change["containers"] = list(patch);
            }
            let merged = pod(json!({ "containers": list(live) }), change).unwrap();
            assert_eq!(
                names(&merged["containers"]),
                expected,
                "{live:?} {patch:?} {order:?}"
            );
        }
        let wrong =
            json!({ "$setElementOrder/containers": list(&["a"]), "containers": list(&["b"]) });
        assert!(pod(json!({ "containers": list(&["a"]) }), wrong).is_err());
    }

    /// "retainKeys map should clear defaulted field", "retainKeys map ... with
    /// patch item not present in retainKeys".
    #[test]
    fn retained_keys_are_the_only_ones_left() {
        let live = json!({ "volumes": [{ "name": "v", "emptyDir": {} }] });
        let patch = json!({ "volumes": [
            { "name": "v", "$retainKeys": ["name", "secret"], "secret": { "secretName": "s" } }] });
        assert_eq!(
            pod(live.clone(), patch).unwrap(),
            json!({ "volumes": [{ "name": "v", "secret": { "secretName": "s" } }] })
        );
        let wrong = json!({ "volumes": [{ "name": "v", "$retainKeys": ["name"], "secret": {} }] });
        assert_eq!(
            pod(live, wrong).unwrap_err(),
            "invalid patch format of retainKeys"
        );
    }

    #[test]
    fn plain_values_are_merged_and_taken_away() {
        let node = root("io.k8s.api.core.v1.ConfigMap");
        let object = |finalizers| json!({ "metadata": { "finalizers": finalizers } });
        let mut patch = object(json!(["c", "a"]));
        patch["metadata"]["$deleteFromPrimitiveList/finalizers"] = json!(["b"]);
        let merged = strategic_merge_patch(object(json!(["a", "b"])), patch, &node).unwrap();
        assert_eq!(merged, object(json!(["c", "a"])));
    }
}
