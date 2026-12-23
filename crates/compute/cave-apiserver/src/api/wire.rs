// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The JSON of Kubernetes for the types of [`crate::resources`].
//!
//! These types hold less than Kubernetes has: a port here is a number, there
//! it can be a name. Reading is lenient, because the object was checked with
//! the schema before: what does not fit becomes the empty value, and stays as
//! it is in the whole object that the view belongs to.

use super::json::fields;
use crate::resources::ObjectMeta;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use uuid::Uuid;

pub fn is_zero(number: &u64) -> bool {
    *number == 0
}

pub fn is_no_time(time: &DateTime<Utc>) -> bool {
    *time == DateTime::<Utc>::default()
}

fn as_port(value: &Value) -> Option<u16> {
    u16::try_from(value.as_u64()?).ok()
}

/// A port as a number; 0 for one that has a name.
pub fn port<'de, D: Deserializer<'de>>(from: D) -> Result<u16, D::Error> {
    Ok(as_port(&Value::deserialize(from)?).unwrap_or_default())
}

pub fn optional_port<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u16>, D::Error> {
    Ok(as_port(&Value::deserialize(from)?))
}

pub fn optional_uid<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Uuid>, D::Error> {
    Ok(Option::<String>::deserialize(from)?.and_then(|text| text.parse().ok()))
}

/// A uid is any text for Kubernetes, though it only gives UUIDs itself.
pub mod uid {
    use super::*;

    pub fn serialize<S: Serializer>(uid: &Uuid, to: S) -> Result<S::Ok, S::Error> {
        if uid.is_nil() {
            "".serialize(to)
        } else {
            uid.serialize(to)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Uuid, D::Error> {
        Ok(optional_uid(from)?.unwrap_or_default())
    }
}

/// `resourceVersion`: text for Kubernetes, a number in the old files.
pub mod version {
    use super::*;

    pub fn serialize<S: Serializer>(version: &u64, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(version)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<u64, D::Error> {
        let version = Value::deserialize(from)?;
        let text = version.as_str().and_then(|text| text.parse().ok());
        Ok(version.as_u64().or(text).unwrap_or_default())
    }
}

/// A time to the second.
pub mod time {
    use super::*;

    pub fn serialize<S: Serializer>(time: &DateTime<Utc>, to: S) -> Result<S::Ok, S::Error> {
        crate::api::decode::write_time(*time).serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<DateTime<Utc>, D::Error> {
        DateTime::deserialize(from)
    }
}

pub mod optional_time {
    use super::*;

    pub fn serialize<S: Serializer>(
        time: &Option<DateTime<Utc>>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        time.map(crate::api::decode::write_time).serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Option<DateTime<Utc>>, D::Error> {
        Option::deserialize(from)
    }
}

/// An integer or a share, `1` or `25%`, as text.
pub mod number_or_text {
    use super::*;

    pub fn serialize<S: Serializer>(value: &String, to: S) -> Result<S::Ok, S::Error> {
        match value.parse::<i32>() {
            Ok(number) => number.serialize(to),
            Err(_) => value.serialize(to),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
        Ok(match Value::deserialize(from)? {
            Value::String(text) => text,
            Value::Null => String::new(),
            other => other.to_string(),
        })
    }
}

/// The metadata of a template, which is no object: it has no uid, no version
/// and no time of its own.
pub fn template_metadata<S: Serializer>(metadata: &ObjectMeta, to: S) -> Result<S::Ok, S::Error> {
    let mut written = serde_json::to_value(metadata).unwrap_or_default();
    let written = fields(&mut written);
    for name in ["uid", "resourceVersion", "generation", "creationTimestamp"] {
        written.remove(name);
    }
    written.serialize(to)
}

/// `value` without the fields that are null.
pub fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let set = fields.iter().filter(|(_, value)| !value.is_null());
            Value::Object(
                set.map(|(name, value)| (name.clone(), without_nulls(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(without_nulls).collect()),
        value => value.clone(),
    }
}

/// Makes base 64 of text that is none. The data of a secret in an old file is
/// what its client sent, and nothing said that it has to be encoded.
pub fn make_base64(text: &mut String) {
    if super::base64::decode(text).is_err() {
        *text = super::base64::encode(text.as_bytes());
    }
}

/// `whole` with the changes that turn the view `before` into the view `now`.
/// `before` is a part of `whole`: it has every element of a list, but not every
/// field.
pub fn carry_over(whole: &Value, before: &Value, now: &Value) -> Value {
    if before == now {
        return whole.clone();
    }
    match (whole, before, now) {
        (Value::Object(whole), Value::Object(before), Value::Object(now)) => {
            let mut out: Map<String, Value> = whole
                .iter()
                .filter(|(name, _)| !before.contains_key(*name) || now.contains_key(*name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            for (name, now) in now {
                if before.get(name) == Some(now) {
                    continue; // Also if `whole` does not say it.
                }
                let value = match (whole.get(name), before.get(name)) {
                    (Some(whole), Some(before)) => carry_over(whole, before, now),
                    _ => now.clone(),
                };
                out.insert(name.clone(), value);
            }
            Value::Object(out)
        }
        (Value::Array(whole), Value::Array(before), Value::Array(now)) => {
            let mut left: Vec<usize> = (0..whole.len().min(before.len())).collect();
            let mut take = |found: &dyn Fn(usize) -> bool| {
                let at = left.iter().position(|&index| found(index))?;
                Some(left.remove(at))
            };
            let mut origins: Vec<Option<usize>> = now
                .iter()
                .map(|item| take(&|index| before[index] == *item))
                .collect();
            for (origin, item) in origins.iter_mut().zip(now) {
                if origin.is_none() {
                    *origin = take(&|index| is_same_element(&before[index], item));
                }
            }
            let items = now.iter().zip(origins).map(|(now, origin)| match origin {
                Some(index) => carry_over(&whole[index], &before[index], now),
                None => now.clone(),
            });
            Value::Array(items.collect())
        }
        _ => now.clone(),
    }
}

/// Whether two objects in two states of a list stand for one thing.
fn is_same_element(a: &Value, b: &Value) -> bool {
    const KEYS: [&str; 7] = [
        "name",
        "type",
        "uid",
        "key",
        "ip",
        "containerPort",
        "mountPath",
    ];
    let key = KEYS.iter().find(|key| a.get(**key).is_some());
    key.is_some_and(|key| a.get(*key) == b.get(*key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_of_the_view_leaves_the_rest_of_the_object() {
        let whole = json!({
            "a": 1, "hidden": true,
            "list": [{ "name": "x", "image": "1", "tty": true }, { "name": "y", "image": "1", "stdin": true }],
        });
        let before = json!({
            "a": 1, "list": [{ "name": "x", "image": "1" }, { "name": "y", "image": "1" }] });
        let now = json!({
            "b": 2, "list": [{ "name": "z", "image": "1" }, { "name": "y", "image": "2" }] });
        assert_eq!(
            carry_over(&whole, &before, &now),
            json!({
                "b": 2, "hidden": true,
                "list": [{ "name": "z", "image": "1" }, { "name": "y", "image": "2", "stdin": true }],
            })
        );
        assert_eq!(carry_over(&whole, &before, &before), whole);
    }
}
