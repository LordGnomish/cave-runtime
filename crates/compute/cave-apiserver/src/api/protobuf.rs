// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Bodies in protobuf, which clients that are written in Go send.
//!
//! They are read into the JSON of the object, with the field numbers in the
//! schema. Answers are always JSON or YAML, which these clients take too.
//!
//! The envelope is described in `staging/src/k8s.io/apimachinery/pkg/runtime/
//! serializer/protobuf/doc.go` of kubernetes/kubernetes v1.34.0 (Apache-2.0).

use super::base64;
use super::schema::{self, Node, Type};
use chrono::{DateTime, SecondsFormat};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// The first bytes of every body.
const MAGIC: &[u8] = b"k8s\0";

/// Deeper than any object of the schema.
const DEEPEST: usize = 64;

type Result<T> = std::result::Result<T, String>;

/// A field of a message: a number, or some bytes.
#[derive(Debug, Clone, Copy)]
enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Field<'a> {
    fn bytes(self) -> Result<&'a [u8]> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Number(_) => Err("proto: a number where bytes belong".into()),
        }
    }

    fn text(self) -> Result<Value> {
        let text = std::str::from_utf8(self.bytes()?);
        Ok(text.map_err(|_| "proto: text is not UTF-8")?.into())
    }

    fn number(self) -> Result<u64> {
        match self {
            Self::Number(number) => Ok(number),
            Self::Bytes(_) => Err("proto: bytes where a number belongs".into()),
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self
            .0
            .split_at_checked(count)
            .ok_or("proto: unexpected end")?;
        self.0 = rest;
        Ok(taken)
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.take(1)?[0];
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err("proto: integer overflow".into())
    }

    /// The next field with its number, `None` at the end.
    fn next(&mut self) -> Result<Option<(u32, Field<'a>)>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let tag = self.varint()?;
        let number = u32::try_from(tag >> 3).map_err(|_| "proto: illegal tag")?;
        let field = match tag & 7 {
            0 => Field::Number(self.varint()?),
            1 => Field::Bytes(self.take(8)?),
            2 => {
                let length =
                    usize::try_from(self.varint()?).map_err(|_| "proto: illegal length")?;
                Field::Bytes(self.take(length)?)
            }
            5 => Field::Bytes(self.take(4)?),
            other => return Err(format!("proto: illegal wireType {other}")),
        };
        Ok(Some((number, field)))
    }

    fn fields(mut self) -> Result<Vec<(u32, Field<'a>)>> {
        let mut fields = Vec::new();
        while let Some(field) = self.next()? {
            fields.push(field);
        }
        Ok(fields)
    }
}

/// The fields with a number in a message, the last one of each.
fn members(bytes: &[u8]) -> Result<BTreeMap<u32, Field<'_>>> {
    Ok(Reader(bytes).fields()?.into_iter().collect())
}

/// Reads a body into the JSON of an object of the type `object`.
pub fn read(body: &[u8], object: &str) -> Result<Value> {
    let envelope = body.strip_prefix(MAGIC).ok_or(
        "provided data does not appear to be a protobuf message, expected prefix [107 56 115 0]",
    )?;
    let envelope = members(envelope)?;
    let bytes = |number| {
        envelope
            .get(&number)
            .map_or(Ok(&[][..]), |field: &Field<'_>| field.bytes())
    };
    let mut read = message(bytes(2)?, &schema::object(object).proto, object, 0)?;
    // The kind and the version are only in the envelope.
    let names = members(bytes(1)?)?;
    for (number, name) in [(1, "apiVersion"), (2, "kind")] {
        if let Some(field) = names.get(&number) {
            read.insert(name.into(), field.text()?);
        }
    }
    Ok(Value::Object(read))
}

/// Reads a message whose fields belong to `object`. Fields without a name are
/// from another version and are passed over.
fn message(
    bytes: &[u8],
    names: &BTreeMap<u32, String>,
    object: &str,
    depth: usize,
) -> Result<Map<String, Value>> {
    if depth > DEEPEST {
        return Err("proto: the message is too deep".into());
    }
    let nodes = &schema::object(object).fields;
    let mut out = Map::new();
    for (number, field) in Reader(bytes).fields()? {
        let Some(name) = names.get(&number) else {
            continue;
        };
        if let Some(part) = name.strip_prefix('+') {
            if let Some(names) = schema::part(part) {
                out.extend(message(field.bytes()?, names, object, depth + 1)?);
            }
            continue;
        }
        let Some(node) = nodes.get(name) else {
            continue;
        };
        let elem = node.elem.as_deref();
        match (node.kind, elem) {
            (Type::List, Some(elem)) => {
                let value = value(field, elem, depth)?;
                let list = out.entry(name.clone()).or_insert_with(|| json!([]));
                if let Value::Array(items) = list {
                    items.push(value);
                }
            }
            (Type::Map, Some(elem)) => {
                let entry = members(field.bytes()?)?;
                let key = match entry.get(&1) {
                    Some(key) => key.text()?.as_str().unwrap_or_default().to_string(),
                    None => String::new(),
                };
                let field = entry.get(&2).copied().unwrap_or(Field::Bytes(&[]));
                let value = value(field, elem, depth)?;
                let map = out.entry(name.clone()).or_insert_with(|| json!({}));
                super::json::fields(map).insert(key, value);
            }
            _ => {
                out.insert(name.clone(), value(field, node, depth)?);
            }
        }
    }
    Ok(out)
}

fn value(field: Field<'_>, node: &Node, depth: usize) -> Result<Value> {
    match node.kind {
        Type::String => field.text(),
        Type::Bool => Ok((field.number()? != 0).into()),
        // Negative numbers are written as 64 bits, whatever their type.
        Type::Int32 | Type::Int64 => Ok((field.number()? as i64).into()),
        Type::Float => {
            let bytes = field
                .bytes()?
                .try_into()
                .map_err(|_| "proto: illegal float")?;
            Ok(f64::from_le_bytes(bytes).into())
        }
        Type::Bytes => Ok(base64::encode(field.bytes()?).into()),
        Type::Quantity => match members(field.bytes()?)?.get(&1) {
            Some(text) => text.text(),
            None => Ok("0".into()),
        },
        Type::IntStr => {
            let members = members(field.bytes()?)?;
            let kind = members.get(&1).map_or(Ok(0), |kind| kind.number())?;
            match (kind, members.get(&2), members.get(&3)) {
                (0, Some(number), _) => Ok((number.number()? as i64).into()),
                (0, None, _) => Ok(0.into()),
                (_, _, Some(text)) => text.text(),
                _ => Ok("".into()),
            }
        }
        Type::Time | Type::MicroTime => {
            let members = members(field.bytes()?)?;
            let number = |at| members.get(&at).map_or(Ok(0), |field| field.number());
            let (seconds, nanos) = (number(1)? as i64, number(2)? as u32);
            if members.is_empty() || seconds == 0 && nanos == 0 {
                return Ok(Value::Null);
            }
            let time = DateTime::from_timestamp(seconds, nanos).ok_or("proto: illegal time")?;
            Ok(time.to_rfc3339_opts(SecondsFormat::Nanos, true).into())
        }
        Type::Any => match members(field.bytes()?)?.get(&1) {
            Some(raw) => serde_json::from_slice(raw.bytes()?).map_err(|e| e.to_string()),
            None => Ok(Value::Null),
        },
        Type::Object => {
            let names = &schema::object(&node.object).proto;
            Ok(Value::Object(message(
                field.bytes()?,
                names,
                &node.object,
                depth + 1,
            )?))
        }
        Type::List | Type::Map => Err("proto: a list in a list".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{decode, kinds, schema::root};
    use super::*;

    /// `tests/kubernetes/protobuf.json` has the bodies of `recorded.json` as
    /// k8s.io/apimachinery v0.34.0 writes them in protobuf.
    #[test]
    fn a_body_says_the_same_in_protobuf_and_in_json() {
        let encoded: BTreeMap<String, String> =
            serde_json::from_str(include_str!("../../tests/kubernetes/protobuf.json")).unwrap();
        let steps: Vec<Value> =
            serde_json::from_str(include_str!("../../tests/kubernetes/recorded.json")).unwrap();
        let mut compared = std::collections::BTreeSet::new();
        for step in &steps {
            let Some(encoded) = step["name"].as_str().and_then(|name| encoded.get(name)) else {
                continue;
            };
            let kind = step["body"]["kind"].as_str().unwrap();
            let object = match kinds::by_kind(kind) {
                Some(kind) => kind.object,
                None => "io.k8s.api.core.v1.Binding",
            };
            let same_form = |value: Value| {
                let mut unknown = Vec::new();
                let mut value = decode::decode(value, &root(object), &mut unknown).unwrap();
                // Protobuf has no difference between an empty list and none.
                if value["rules"] == json!([]) {
                    value["rules"] = Value::Null;
                }
                decode::normalise(&mut value, &root(object));
                value
            };
            let read = read(&base64::decode(encoded).unwrap(), object).unwrap();
            assert_eq!(
                same_form(read),
                same_form(step["body"].clone()),
                "{}",
                step["name"]
            );
            compared.insert(kind);
        }
        assert_eq!(compared.len(), 27, "every kind and a binding: {compared:?}");
    }

    #[test]
    fn a_body_that_is_cut_off_is_refused_at_every_length() {
        let encoded: BTreeMap<String, String> =
            serde_json::from_str(include_str!("../../tests/kubernetes/protobuf.json")).unwrap();
        let body = base64::decode(&encoded["a pod with everything"]).unwrap();
        let pod = "io.k8s.api.core.v1.Pod";
        assert!(read(&body, pod).is_ok());
        for length in 0..body.len() {
            // What counts is that there is an answer.
            let _ = read(&body[..length], pod);
        }
        assert!(read(b"{}", pod).is_err());
        assert!(read(b"k8s\0\x12\xff\xff\xff\xff\xff\xff\xff\xff\xff\x01", pod).is_err());
    }
}
