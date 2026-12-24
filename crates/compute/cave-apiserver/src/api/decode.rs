// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From what a client has sent to what the server keeps.
//!
//! [`decode`] checks the JSON of a client against the types of Kubernetes, as
//! the decoder of the API server does: a value of the wrong type is an error, a
//! field that no type has is dropped and named, and values that can be written
//! in several ways (quantities, times) get the one form Kubernetes gives them.
//!
//! [`normalise`] writes an object the way Go writes it: a field that is empty
//! and has no meaning when it is empty is left out, and one that is always
//! written is there.

use super::json::Fields;
use super::names::{self, joined, shortened, Step};
use super::quantity::Quantity;
use super::schema::{Node, Type};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use serde_json::{Map, Value};

/// Checks `value` and returns it with the fields the type has. The names of
/// the others are added to `unknown`, or of some of them if there are many.
///
/// The error is the one of the Go decoder.
pub fn decode(value: Value, node: &Node, unknown: &mut Vec<String>) -> Result<Value, String> {
    let mut walk = Walk {
        unknown,
        steps: Vec::new(),
        field: Vec::new(),
        inside: node.go_type(),
    };
    walk.value(value, node)
}

/// Reads what is a number or a boolean in YAML 1.1, which manifests are
/// written in, and a text in YAML 1.2: `0644` in octal, `yes`, `no`, `on` and
/// `off`. Only fields that are no text are looked at.
pub fn plain_scalars(value: Value, node: &Node) -> Value {
    match (node.kind, value) {
        (Type::Object, Value::Object(mut fields)) => {
            for (name, node) in node.fields() {
                if let Some(value) = fields.get_mut(name) {
                    *value = plain_scalars(value.take(), node);
                }
            }
            Value::Object(fields)
        }
        (Type::Map, Value::Object(mut entries)) => {
            if let Some(elem) = &node.elem {
                for value in entries.values_mut() {
                    *value = plain_scalars(value.take(), elem);
                }
            }
            Value::Object(entries)
        }
        (Type::List, Value::Array(mut items)) => {
            if let Some(elem) = &node.elem {
                for value in &mut items {
                    *value = plain_scalars(value.take(), elem);
                }
            }
            Value::Array(items)
        }
        (Type::Int32 | Type::Int64, Value::String(text)) => {
            let octal = text
                .strip_prefix('0')
                .filter(|digits| !digits.starts_with(['+', '-']));
            match octal.map(|digits| i64::from_str_radix(digits, 8)) {
                Some(Ok(number)) => number.into(),
                _ => Value::String(text),
            }
        }
        (Type::Bool, Value::String(text)) => match text.as_str() {
            "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => true.into(),
            "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => false.into(),
            _ => Value::String(text),
        },
        (_, value) => value,
    }
}

/// The levels a value without a type has at most. The reader of JSON has a
/// limit, too, and a stored object is read as a part of something larger.
const MOST_LEVELS: usize = 64;

fn has_more_levels(value: &Value, most: usize) -> bool {
    let is_deeper = |value: &Value| most == 0 || has_more_levels(value, most - 1);
    match value {
        Value::Array(items) => most == 0 || items.iter().any(is_deeper),
        Value::Object(fields) => most == 0 || fields.values().any(is_deeper),
        _ => false,
    }
}

struct Walk<'a> {
    unknown: &'a mut Vec<String>,
    /// The steps to the value.
    steps: Vec<Step>,
    /// The names of the fields around the value, for errors.
    field: Vec<String>,
    /// The Go type of the object the value is in.
    inside: String,
}

impl Walk<'_> {
    fn mismatch(&self, value: &Value, node: &Node) -> String {
        let found = match value {
            Value::Null => "null".to_string(),
            Value::Bool(_) => "bool".into(),
            Value::Number(n)
                if n.is_f64() || matches!(node.kind, Type::Int32) && n.as_i64().is_some() =>
            {
                format!("number {n}")
            }
            Value::Number(_) => "number".into(),
            Value::String(_) => "string".into(),
            Value::Array(_) => "array".into(),
            Value::Object(_) => "object".into(),
        };
        let expected = node.go_type();
        if self.field.is_empty() {
            return format!("json: cannot unmarshal {found} into Go value of type {expected}");
        }
        let inside = self.inside.rsplit('.').next().unwrap_or_default();
        let field = self.field.join(".");
        format!(
            "json: cannot unmarshal {found} into Go struct field {inside}.{field} of type {expected}"
        )
    }

    fn value(&mut self, value: Value, node: &Node) -> Result<Value, String> {
        if value.is_null() {
            return Ok(value);
        }
        match (node.kind, value) {
            (Type::Object, Value::Object(fields)) => self.object(fields, node),
            (Type::Map, Value::Object(entries)) => {
                let Some(elem) = &node.elem else {
                    return Ok(Value::Object(entries));
                };
                let mut out = Map::new();
                for (key, value) in entries {
                    self.steps.push(Step::Field(key.clone()));
                    let value = self.value(value, elem)?;
                    self.steps.pop();
                    // Go reads a null as the zero value of the element.
                    let value = if value.is_null() { zero(elem) } else { value };
                    out.insert(key, value);
                }
                Ok(Value::Object(out))
            }
            (Type::List, Value::Array(items)) => {
                let Some(elem) = &node.elem else {
                    return Ok(Value::Array(items));
                };
                let mut out = Vec::with_capacity(items.len());
                for (index, value) in items.into_iter().enumerate() {
                    self.steps.push(Step::Index(index));
                    let value = self.value(value, elem)?;
                    self.steps.pop();
                    out.push(if value.is_null() { zero(elem) } else { value });
                }
                Ok(Value::Array(out))
            }
            (Type::Any, value) if has_more_levels(&value, MOST_LEVELS) => Err(format!(
                "{}: a value has at most {MOST_LEVELS} levels",
                shortened(joined(&self.steps))
            )),
            (Type::Any, value)
            | (Type::String, value @ Value::String(_))
            | (Type::Bool, value @ Value::Bool(_))
            | (Type::Float, value @ Value::Number(_)) => Ok(value),
            (Type::Int32 | Type::Int64 | Type::IntStr, Value::Number(number)) => {
                match whole(&number) {
                    Some(n) if node.kind == Type::Int64 || i32::try_from(n).is_ok() => Ok(n.into()),
                    _ => Err(self.mismatch(&Value::Number(number), node)),
                }
            }
            (Type::IntStr, value @ Value::String(_)) => Ok(value),
            (Type::Bytes, Value::String(text)) => match super::base64::decode(&text) {
                Ok(_) => Ok(Value::String(text)),
                Err(at) => Err(format!("illegal base64 data at input byte {at}")),
            },
            (Type::Quantity, Value::String(text)) => quantity(&text),
            (Type::Quantity, Value::Number(number)) => quantity(&number.to_string()),
            (Type::Time, Value::String(text)) => Ok(write_time(parse_time(&text)?).into()),
            (Type::MicroTime, Value::String(text)) => {
                let time = parse_micro_time(&text)?;
                Ok(time.to_rfc3339_opts(SecondsFormat::Micros, true).into())
            }
            (_, value) => Err(self.mismatch(&value, node)),
        }
    }

    fn object(&mut self, fields: Fields, node: &Node) -> Result<Value, String> {
        let known = node.fields();
        let around = std::mem::replace(&mut self.inside, node.go_type());
        let mut out = Map::new();
        for (name, value) in fields {
            self.steps.push(Step::Field(name.clone()));
            let Some(node) = known.get(&name) else {
                names::add(self.unknown, || joined(&self.steps));
                self.steps.pop();
                continue;
            };
            self.field.push(name.clone());
            let value = self.value(value, node)?;
            self.field.pop();
            self.steps.pop();
            out.insert(name, value);
        }
        self.inside = around;
        Ok(Value::Object(out))
    }
}

/// A number as an integer, if it is one: `3` and `3.0`.
fn whole(number: &serde_json::Number) -> Option<i64> {
    number.as_i64().or_else(|| {
        let float = number.as_f64()?;
        // Between these every float that has no fraction is an exact integer.
        (float.fract() == 0.0 && float.abs() < 9_007_199_254_740_992.0).then_some(float as i64)
    })
}

fn quantity(text: &str) -> Result<Value, String> {
    Ok(Quantity::parse(text)?.to_string().into())
}

/// Reads a time. In UTC its year has four digits, as in Go
/// (`Time.MarshalJSON`).
fn parse_time(text: &str) -> Result<DateTime<Utc>, String> {
    let time = DateTime::parse_from_rfc3339(text).map_err(|_| {
        format!(
            "parsing time {text:?} as \"2006-01-02T15:04:05Z07:00\": cannot parse {text:?} \
             as \"2006\""
        )
    })?;
    let time = time.to_utc();
    if !(0..=9999).contains(&time.year()) {
        return Err(format!(
            "parsing time {text:?}: year outside of range [0,9999]"
        ));
    }
    Ok(time)
}

/// A time with six decimals, as Kubernetes wants it for these fields. More are
/// taken, and cut off.
fn parse_micro_time(text: &str) -> Result<DateTime<Utc>, String> {
    let time = parse_time(text)?;
    let decimals = text.split_once('.').map_or(0, |(_, rest)| {
        rest.bytes().take_while(u8::is_ascii_digit).count()
    });
    if decimals < 6 {
        return Err(format!(
            "parsing time {text:?} as \"2006-01-02T15:04:05.000000Z07:00\": it has {decimals} \
             decimals and not 6"
        ));
    }
    Ok(time)
}

/// The last time that can be written.
pub fn last_time() -> DateTime<Utc> {
    const SECONDS: i64 = 253_402_300_799;
    DateTime::from_timestamp(SECONDS, 0).unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// A time as Kubernetes writes it: in UTC, to the second.
pub fn write_time(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// What Go writes for a value nobody has set.
fn zero(node: &Node) -> Value {
    if node.pointer {
        return Value::Null;
    }
    match node.kind {
        Type::String => "".into(),
        Type::Bool => false.into(),
        Type::Int32 | Type::Int64 | Type::IntStr | Type::Float => 0.into(),
        Type::Quantity => "0".into(),
        Type::Object => {
            let mut value = Value::Object(Map::new());
            normalise(&mut value, node);
            value
        }
        Type::Bytes | Type::Time | Type::MicroTime | Type::Any | Type::List | Type::Map => {
            Value::Null
        }
    }
}

/// Whether Go leaves this value out of a field that is left out when empty.
fn is_empty(value: &Value, node: &Node) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => node.kind == Type::Map && fields.is_empty(),
        _ if node.pointer => false,
        Value::Bool(value) => !value,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
    }
}

/// Writes a decoded object the way Go does, all the way down.
pub fn normalise(value: &mut Value, node: &Node) {
    match value {
        Value::Object(fields) if node.kind == Type::Object => {
            for (name, node) in node.fields() {
                match fields.get_mut(name) {
                    Some(value) if node.omit_empty && is_empty(value, node) => {
                        fields.remove(name);
                    }
                    Some(value) if value.is_null() => *value = zero(node),
                    Some(value) => normalise(value, node),
                    None if !node.omit_empty => {
                        fields.insert(name.clone(), zero(node));
                    }
                    None => {}
                }
            }
        }
        Value::Object(entries) => {
            if let Some(elem) = &node.elem {
                entries
                    .values_mut()
                    .for_each(|value| normalise(value, elem));
            }
        }
        Value::Array(items) => {
            if let Some(elem) = &node.elem {
                items.iter_mut().for_each(|value| normalise(value, elem));
            }
        }
        _ => {}
    }
}

/// Writes what is left of the empty lists after [`normalise`], those that have
/// to be there, as null. That is what comes out of the store of Kubernetes,
/// which does not tell the two apart.
pub fn as_stored(value: &mut Value, node: &Node) {
    match value {
        Value::Array(items) if items.is_empty() => *value = Value::Null,
        Value::Array(items) => {
            if let Some(elem) = &node.elem {
                items.iter_mut().for_each(|value| as_stored(value, elem));
            }
        }
        Value::Object(fields) if node.kind != Type::Any => {
            for (name, value) in fields {
                if let Some(node) = node.child(name) {
                    as_stored(value, node);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::schema::root;
    use super::*;
    use serde_json::json;

    fn read(kind: &str, value: Value) -> (Result<Value, String>, Vec<String>) {
        let node = root(kind);
        let mut unknown = Vec::new();
        let decoded = decode(value, &node, &mut unknown).map(|mut value| {
            normalise(&mut value, &node);
            value
        });
        (decoded, unknown)
    }

    const POD: &str = "io.k8s.api.core.v1.Pod";

    #[test]
    fn what_has_a_meaning_when_it_is_empty_stays_and_the_rest_goes() {
        let sent = json!({
            "metadata": { "name": "a", "labels": {}, "annotations": null },
            "spec": {
                "automountServiceAccountToken": false, "hostNetwork": false,
                "terminationGracePeriodSeconds": 0, "securityContext": {},
                "containers": [{ "name": "a", "args": [], "stdin": false,
                    "env": [{ "name": "E", "value": "" }],
                    "securityContext": { "privileged": false, "runAsUser": 0 } }],
                "volumes": [{ "name": "v", "emptyDir": {} }],
            },
        });
        let (read, unknown) = read(POD, sent);
        assert_eq!(
            read.unwrap(),
            json!({
                "metadata": { "name": "a" },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 0, "securityContext": {},
                    "containers": [{ "name": "a", "resources": {}, "env": [{ "name": "E" }],
                        "securityContext": { "privileged": false, "runAsUser": 0 } }],
                    "volumes": [{ "name": "v", "emptyDir": {} }],
                },
                "status": {},
            })
        );
        assert_eq!(unknown, Vec::<String>::new());
    }

    #[test]
    fn values_get_one_form() {
        let (event, _) = read(
            "io.k8s.api.core.v1.Event",
            json!({
                "firstTimestamp": "2026-01-01T01:00:00.5+01:00",
                "eventTime": "2026-01-01T00:00:00.123456789Z",
            }),
        );
        let event = event.unwrap();
        assert_eq!(event["firstTimestamp"], "2026-01-01T00:00:00Z");
        assert_eq!(event["eventTime"], "2026-01-01T00:00:00.123456Z");
        assert_eq!(event["lastTimestamp"], Value::Null);
        assert_eq!(event["reportingComponent"], "");
    }

    #[test]
    fn a_number_without_a_fraction_is_an_integer() {
        let deployment = |replicas| {
            read(
                "io.k8s.api.apps.v1.Deployment",
                json!({ "spec": { "replicas": replicas } }),
            )
            .0
        };
        assert_eq!(
            deployment(json!(3.0)).unwrap()["spec"]["replicas"],
            json!(3)
        );
        for (sent, found) in [
            (json!(1.5), "number 1.5"),
            (json!(3_000_000_000_u64), "number 3000000000"),
            (json!("3"), "string"),
        ] {
            assert_eq!(
                deployment(sent).unwrap_err(),
                format!(
                    "json: cannot unmarshal {found} into Go struct field DeploymentSpec.spec.replicas \
                     of type int32"
                )
            );
        }
    }

    #[test]
    fn unknown_fields_are_named_and_dropped() {
        let sent = json!({ "spec": { "containers": [{ "name": "a", "img": 1 }] }, "x": {} });
        let (read, mut unknown) = read(POD, sent);
        assert_eq!(read.unwrap().get("x"), None);
        unknown.sort();
        assert_eq!(unknown, ["spec.containers[0].img", "x"]);
    }
}
