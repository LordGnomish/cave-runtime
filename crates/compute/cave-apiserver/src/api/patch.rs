// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! JSON patch (RFC 6902) and merge patch (RFC 7386).

use super::names::size;
use serde_json::Value;

/// The most operations a JSON patch may have, as in Kubernetes
/// (`endpoints/handlers/patch.go`, `maxJSONPatchOperations`).
pub const MOST_OPERATIONS: usize = 10_000;

/// The levels an object can have after a JSON patch, as many as a body.
const MOST_LEVELS: usize = 128;

/// The size of all values that a JSON patch copies and moves, as JSON
/// (`JSONPatchMaxCopyBytes`).
const MOST_COPIED: usize = 3 * 1024 * 1024;

/// How many elements of lists make room for others while a JSON patch is
/// applied.
const MOST_MOVED: usize = 16 * 1024 * 1024;

/// What is left of the limits of a JSON patch.
struct Left {
    copied: usize,
    moved: usize,
}

impl Left {
    fn copy(&mut self, value: &Value) -> Result<(), String> {
        let left = self.copied.checked_sub(size(value));
        self.copied = left.ok_or("the patch copies too much")?;
        Ok(())
    }

    fn make_room(&mut self, elements: usize) -> Result<(), String> {
        let left = self.moved.checked_sub(elements);
        self.moved = left.ok_or("the patch has too much to do")?;
        Ok(())
    }
}

/// Refuses a value that would have too many levels at `path`.
fn check_levels(path: &[String], value: &Value) -> Result<(), String> {
    fn fits(value: &Value, most: usize) -> bool {
        let below = |value: &Value| most > 0 && fits(value, most - 1);
        match value {
            Value::Array(items) => most > 0 && items.iter().all(below),
            Value::Object(fields) => most > 0 && fields.values().all(below),
            _ => true,
        }
    }
    match MOST_LEVELS.checked_sub(path.len()) {
        Some(most) if fits(value, most) => Ok(()),
        _ => Err("the patch nests too deep".into()),
    }
}

/// Applies a JSON patch. The error says what is wrong with an operation.
pub fn json_patch(target: &mut Value, patch: &Value) -> Result<(), String> {
    let operations = patch
        .as_array()
        .ok_or("a JSON patch is a list of operations")?;
    let mut left = Left {
        copied: MOST_COPIED,
        moved: MOST_MOVED,
    };
    for operation in operations {
        let member = |name: &str| {
            operation
                .get(name)
                .ok_or_else(|| format!("an operation has no {name:?}"))
        };
        let pointer = |name: &str| -> Result<Vec<String>, String> {
            parse_pointer(member(name)?.as_str().ok_or("a path is text")?)
        };
        let path = pointer("path")?;
        match member("op")?.as_str().unwrap_or_default() {
            "add" => add(target, &path, member("value")?.clone(), &mut left)?,
            "remove" => {
                take(target, &path, &mut left)?;
            }
            "replace" => {
                let value = member("value")?;
                check_levels(&path, value)?;
                *find(target, &path)? = value.clone();
            }
            "move" => {
                let from = pointer("from")?;
                if path.len() > from.len() && path.starts_with(&from) {
                    return Err("a value cannot be moved into itself".into());
                }
                let value = take(target, &from, &mut left)?;
                left.copy(&value)?;
                add(target, &path, value, &mut left)?;
            }
            "copy" => {
                let value = find(target, &pointer("from")?)?;
                left.copy(value)?;
                let value = value.clone();
                add(target, &path, value, &mut left)?;
            }
            "test" => {
                // What is not there is null for a test, as in the library
                // that Kubernetes uses.
                let expected = member("value")?;
                let equal = match find(target, &path) {
                    Ok(found) => same(found, expected),
                    Err(_) => expected.is_null(),
                };
                if !equal {
                    return Err(format!("testing value /{} failed", path.join("/")));
                }
            }
            other => return Err(format!("there is no operation {other:?}")),
        }
    }
    Ok(())
}

/// Equal as JSON: 1 and 1.0 are one number.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(name, x)| y.get(name).is_some_and(|y| same(x, y)))
        }
        _ => a == b,
    }
}

fn parse_pointer(path: &str) -> Result<Vec<String>, String> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let path = path
        .strip_prefix('/')
        .ok_or_else(|| format!("{path:?} is no path"))?;
    Ok(path
        .split('/')
        .map(|step| step.replace("~1", "/").replace("~0", "~"))
        .collect())
}

fn missing(step: &str) -> String {
    format!("nothing is at {step:?}")
}

fn index(step: &str, length: usize) -> Result<usize, String> {
    let canonical = step == "0" || !step.starts_with(['0', '+']);
    step.parse()
        .ok()
        .filter(|index| canonical && *index < length)
        .ok_or_else(|| missing(step))
}

fn find<'a>(target: &'a mut Value, path: &[String]) -> Result<&'a mut Value, String> {
    path.iter().try_fold(target, |value, step| match value {
        Value::Object(fields) => fields.get_mut(step).ok_or_else(|| missing(step)),
        Value::Array(items) => {
            let index = index(step, items.len())?;
            Ok(&mut items[index])
        }
        _ => Err(missing(step)),
    })
}

fn add(target: &mut Value, path: &[String], value: Value, left: &mut Left) -> Result<(), String> {
    check_levels(path, &value)?;
    let Some((last, path)) = path.split_last() else {
        *target = value;
        return Ok(());
    };
    match find(target, path)? {
        Value::Object(fields) => {
            fields.insert(last.clone(), value);
        }
        Value::Array(items) if last == "-" => items.push(value),
        Value::Array(items) => {
            let index = index(last, items.len() + 1)?;
            left.make_room(items.len() - index)?;
            items.insert(index, value);
        }
        _ => return Err(missing(last)),
    }
    Ok(())
}

fn take(target: &mut Value, path: &[String], left: &mut Left) -> Result<Value, String> {
    let Some((last, path)) = path.split_last() else {
        return Ok(target.take());
    };
    match find(target, path)? {
        Value::Object(fields) => fields.remove(last).ok_or_else(|| missing(last)),
        Value::Array(items) => {
            let index = index(last, items.len())?;
            left.make_room(items.len() - index)?;
            Ok(items.remove(index))
        }
        _ => Err(missing(last)),
    }
}

/// Applies a merge patch: null takes a field away, and a list is replaced.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    let fields = super::json::fields(target);
    for (name, value) in patch {
        if value.is_null() {
            fields.remove(name);
        } else {
            merge_patch(fields.entry(name.clone()).or_insert(Value::Null), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The examples of RFC 6902, appendix A.
    #[test]
    fn the_examples_of_the_json_patch() {
        let fails = Value::Null;
        for (example, document, patch, expected) in [
            (
                "A.1",
                json!({ "foo": "bar" }),
                json!([{ "op": "add", "path": "/baz", "value": "qux" }]),
                json!({ "baz": "qux", "foo": "bar" }),
            ),
            (
                "A.2",
                json!({ "foo": ["bar", "baz"] }),
                json!([{ "op": "add", "path": "/foo/1", "value": "qux" }]),
                json!({ "foo": ["bar", "qux", "baz"] }),
            ),
            (
                "A.3",
                json!({ "baz": "qux", "foo": "bar" }),
                json!([{ "op": "remove", "path": "/baz" }]),
                json!({ "foo": "bar" }),
            ),
            (
                "A.4",
                json!({ "foo": ["bar", "qux", "baz"] }),
                json!([{ "op": "remove", "path": "/foo/1" }]),
                json!({ "foo": ["bar", "baz"] }),
            ),
            (
                "A.5",
                json!({ "baz": "qux", "foo": "bar" }),
                json!([{ "op": "replace", "path": "/baz", "value": "boo" }]),
                json!({ "baz": "boo", "foo": "bar" }),
            ),
            (
                "A.6",
                json!({ "foo": { "bar": "baz", "waldo": "fred" }, "qux": { "corge": "grault" } }),
                json!([{ "op": "move", "from": "/foo/waldo", "path": "/qux/thud" }]),
                json!({ "foo": { "bar": "baz" }, "qux": { "corge": "grault", "thud": "fred" } }),
            ),
            (
                "A.7",
                json!({ "foo": ["all", "grass", "cows", "eat"] }),
                json!([{ "op": "move", "from": "/foo/1", "path": "/foo/3" }]),
                json!({ "foo": ["all", "cows", "eat", "grass"] }),
            ),
            (
                "A.8",
                json!({ "baz": "qux", "foo": ["a", 2, "c"] }),
                json!([{ "op": "test", "path": "/baz", "value": "qux" },
                       { "op": "test", "path": "/foo/1", "value": 2 }]),
                json!({ "baz": "qux", "foo": ["a", 2, "c"] }),
            ),
            (
                "A.9",
                json!({ "baz": "qux" }),
                json!([{ "op": "test", "path": "/baz", "value": "bar" }]),
                fails.clone(),
            ),
            (
                "A.10",
                json!({ "foo": "bar" }),
                json!([{ "op": "add", "path": "/child", "value": { "grandchild": {} } }]),
                json!({ "foo": "bar", "child": { "grandchild": {} } }),
            ),
            (
                "A.12",
                json!({ "foo": "bar" }),
                json!([{ "op": "add", "path": "/baz/bat", "value": "qux" }]),
                fails.clone(),
            ),
            (
                "A.14",
                json!({ "/": 9, "~1": 10 }),
                json!([{ "op": "test", "path": "/~01", "value": 10 }]),
                json!({ "/": 9, "~1": 10 }),
            ),
            (
                "A.15",
                json!({ "/": 9, "~1": 10 }),
                json!([{ "op": "test", "path": "/~01", "value": "10" }]),
                fails.clone(),
            ),
            (
                "A.16",
                json!({ "foo": ["bar"] }),
                json!([{ "op": "add", "path": "/foo/-", "value": ["abc", "def"] }]),
                json!({ "foo": ["bar", ["abc", "def"]] }),
            ),
            (
                "an index too high",
                json!({ "foo": ["bar"] }),
                json!([{ "op": "add", "path": "/foo/2", "value": 1 }]),
                fails,
            ),
        ] {
            let mut patched = document;
            let result = json_patch(&mut patched, &patch);
            assert_eq!(result.is_err(), expected.is_null(), "{example}: {result:?}");
            if !expected.is_null() {
                assert_eq!(patched, expected, "{example}");
            }
        }
    }

    /// The examples of RFC 7386, appendix A.
    #[test]
    fn the_examples_of_the_merge_patch() {
        for (document, patch, expected) in [
            (
                json!({ "a": "b" }),
                json!({ "a": "c" }),
                json!({ "a": "c" }),
            ),
            (
                json!({ "a": "b" }),
                json!({ "b": "c" }),
                json!({ "a": "b", "b": "c" }),
            ),
            (json!({ "a": "b" }), json!({ "a": null }), json!({})),
            (
                json!({ "a": "b", "b": "c" }),
                json!({ "a": null }),
                json!({ "b": "c" }),
            ),
            (
                json!({ "a": ["b"] }),
                json!({ "a": "c" }),
                json!({ "a": "c" }),
            ),
            (
                json!({ "a": { "b": "c" } }),
                json!({ "a": { "b": "d", "c": null } }),
                json!({ "a": { "b": "d" } }),
            ),
            (
                json!({ "a": [{ "b": "c" }] }),
                json!({ "a": [1] }),
                json!({ "a": [1] }),
            ),
            (json!(["a", "b"]), json!(["c", "d"]), json!(["c", "d"])),
            (json!({ "a": "b" }), json!(["c"]), json!(["c"])),
            (
                json!({ "e": null }),
                json!({ "a": 1 }),
                json!({ "e": null, "a": 1 }),
            ),
            (
                json!([1, 2]),
                json!({ "a": "b", "c": null }),
                json!({ "a": "b" }),
            ),
            (
                json!({}),
                json!({ "a": { "bb": { "ccc": null } } }),
                json!({ "a": { "bb": {} } }),
            ),
        ] {
            let mut patched = document.clone();
            merge_patch(&mut patched, &patch);
            assert_eq!(patched, expected, "{document} with {patch}");
        }
    }
}
