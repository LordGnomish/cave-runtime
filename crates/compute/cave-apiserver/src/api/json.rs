// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Reading a request body, and getting around in the JSON of an object.

use super::names::{self, joined, Step};
use serde::de::{Deserialize, DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::fmt;

/// The JSON of an object without the braces around it.
pub type Fields = Map<String, Value>;

/// Reads JSON, and says which fields are in it twice. As in Go, the last one
/// counts.
pub fn parse(json: &[u8]) -> serde_json::Result<(Value, Vec<String>)> {
    let doubles = Doubles::default();
    let mut from = serde_json::Deserializer::from_slice(json);
    let value = serde::de::DeserializeSeed::deserialize(Seed(&doubles, None), &mut from)?;
    from.end()?;
    Ok((value, doubles.0.into_inner()))
}

#[derive(Default)]
struct Doubles(RefCell<Vec<String>>);

struct Seed<'a>(&'a Doubles, Option<&'a Place<'a>>);

/// Where a value is: the last step, and the ones before it.
struct Place<'a> {
    before: Option<&'a Place<'a>>,
    step: Step,
}

impl Place<'_> {
    fn name(&self) -> String {
        let mut steps = Vec::new();
        let mut place = Some(self);
        while let Some(at) = place {
            steps.push(at.step.clone());
            place = at.before;
        }
        steps.reverse();
        joined(&steps)
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for Seed<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Value, D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Seed<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_string<E: Error>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut list = Vec::new();
        loop {
            let place = Place {
                before: self.1,
                step: Step::Index(list.len()),
            };
            match seq.next_element_seed(Seed(self.0, Some(&place)))? {
                Some(value) => list.push(value),
                None => return Ok(Value::Array(list)),
            }
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            let place = Place {
                before: self.1,
                step: Step::Field(name.clone()),
            };
            let value = map.next_value_seed(Seed(self.0, Some(&place)))?;
            if fields.insert(name, value).is_some() {
                names::add(&mut self.0 .0.borrow_mut(), || place.name());
            }
        }
        Ok(Value::Object(fields))
    }
}

/// Counts what a YAML document has when its aliases are written out, and stops
/// at a limit. Nothing is kept meanwhile.
struct Count<'a>(&'a Cell<usize>);

impl Count<'_> {
    fn take<E: Error>(&self, size: usize) -> Result<(), E> {
        let left = self.0.get().checked_sub(size);
        self.0.set(left.ok_or_else(|| {
            E::custom("the document is too large when its aliases are written out")
        })?);
        Ok(())
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for Count<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<(), D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Count<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a YAML value")
    }

    fn visit_bool<E: Error>(self, _: bool) -> Result<(), E> {
        self.take(VALUE)
    }

    fn visit_i64<E: Error>(self, _: i64) -> Result<(), E> {
        self.take(VALUE)
    }

    fn visit_u64<E: Error>(self, _: u64) -> Result<(), E> {
        self.take(VALUE)
    }

    fn visit_f64<E: Error>(self, _: f64) -> Result<(), E> {
        self.take(VALUE)
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<(), E> {
        self.take(VALUE + value.len())
    }

    fn visit_unit<E: Error>(self) -> Result<(), E> {
        self.take(VALUE)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.take(VALUE)?;
        while seq.next_element_seed(Count(self.0))?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.take(VALUE)?;
        while map.next_key_seed(Count(self.0))?.is_some() {
            map.next_value_seed(Count(self.0))?;
        }
        Ok(())
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<(), A::Error> {
        // A value with a tag of its own.
        let (_, value) = tagged.variant_seed(Count(self.0))?;
        serde::de::VariantAccess::newtype_variant_seed(value, Count(self.0))
    }
}

/// What a value counts for, besides its text. In a body it has two characters
/// at least.
const VALUE: usize = 2;

/// What a document can have goes with its length. The most that a text without
/// aliases has is five for two characters: `a,` in `{a,b}` is a key with its
/// text, and a value.
fn most_in_yaml(length: usize) -> usize {
    length / 2 * 5 + 256 * 1024
}

/// Reads YAML as the JSON it stands for. What `0644` and `yes` are depends on
/// the field, see [`super::decode::plain_scalars`].
///
/// A body that is JSON is read as such, so that it is the same object under
/// both names: `<<` merges in YAML only.
pub fn parse_yaml(yaml: &[u8]) -> Result<Value, String> {
    if let Some((value, _)) = parse(yaml).ok().filter(|(_, twice)| twice.is_empty()) {
        return Ok(value);
    }
    let document = || {
        let first = serde_yaml::Deserializer::from_slice(yaml).next();
        first.ok_or_else(|| "the document is empty".to_string())
    };
    Count(&Cell::new(most_in_yaml(yaml.len())))
        .deserialize(document()?)
        .map_err(|e| e.to_string())?;
    let mut value = serde_yaml::Value::deserialize(document()?).map_err(|e| e.to_string())?;
    value.apply_merge().map_err(|e| e.to_string())?;
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// `field` below `path`.
pub fn join(path: &str, field: &str) -> String {
    if path.is_empty() {
        field.to_string()
    } else {
        format!("{path}.{field}")
    }
}

/// The value at a path of field names, if there is one.
pub fn at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, field| value.get(field))
}

/// The text at a path, "" if there is none.
pub fn text<'a>(value: &'a Value, path: &[&str]) -> &'a str {
    at(value, path).and_then(Value::as_str).unwrap_or_default()
}

/// The elements of the list at a path, none if there is no list.
pub fn items<'a>(value: &'a Value, path: &[&str]) -> &'a [Value] {
    at(value, path)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The fields of an object or the entries of a map at a path.
pub fn entries<'a>(
    value: &'a Value,
    path: &[&str],
) -> impl Iterator<Item = (&'a String, &'a Value)> {
    at(value, path)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

/// The fields of `value`, which becomes an object if it is none.
pub fn fields(value: &mut Value) -> &mut Fields {
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    match value {
        Value::Object(fields) => fields,
        _ => unreachable!("it has just become an object"),
    }
}

/// The fields of the object at a path, which is there after this.
pub fn fields_at<'a>(value: &'a mut Value, path: &[&str]) -> &'a mut Fields {
    let mut value = value;
    for field in path {
        value = fields(value).entry(*field).or_insert(Value::Null);
    }
    fields(value)
}

/// Sets the value at a path, or takes it away for `None`.
pub fn set(value: &mut Value, path: &[&str], to: Option<Value>) {
    let Some((last, path)) = path.split_last() else {
        return;
    };
    if to.is_none() && at(value, path).is_none() {
        return;
    }
    let fields = fields_at(value, path);
    match to {
        Some(to) => fields.insert((*last).to_string(), to),
        None => fields.remove(*last),
    };
}

/// Sets a field of an object unless it is there. Text that is empty is not.
pub fn default(fields: &mut Fields, name: &str, value: impl Into<Value>) {
    let (field, value) = (fields.entry(name).or_insert(Value::Null), value.into());
    if field.is_null() || *field == "" && value.is_string() {
        *field = value;
    }
}

/// `metadata.resourceVersion` as a number, 0 if there is none.
pub fn version(object: &Value) -> u64 {
    text(object, &["metadata", "resourceVersion"])
        .parse()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_field_that_is_there_twice_is_named_and_the_last_one_counts() {
        let sent = br#"{"a":1,"b":[{"c":1,"d":2,"c":3}],"a":{"e":null}}"#;
        let (value, doubles) = parse(sent).unwrap();
        assert_eq!(
            value,
            json!({ "a": { "e": null }, "b": [{ "c": 3, "d": 2 }] })
        );
        assert_eq!(doubles, ["b[0].c", "a"]);
        assert!(parse(b"{} {}").is_err());
    }

    #[test]
    fn yaml_is_read_as_json() {
        let yaml = b"a: 1\nb:\n- c: \"2\"\n  d: 0644\n";
        let read = parse_yaml(yaml).unwrap();
        assert_eq!(read["a"], 1);
        assert_eq!(read["b"][0]["c"], "2");
    }

    #[test]
    fn json_says_the_same_when_it_is_called_yaml() {
        let body = br#"{ "a": 1, "<<": { "b": 2 } }"#;
        assert_eq!(parse_yaml(body).unwrap(), parse(body).unwrap().0);
        assert_eq!(
            parse_yaml(b"a: 1\n<<: { b: 2 }").unwrap(),
            json!({ "a": 1, "b": 2 })
        );
        assert!(parse_yaml(br#"{ "a": 1, "a": 2 }"#).is_err());
    }

    #[test]
    fn a_value_is_set_and_taken_away_by_its_path() {
        let mut value = json!({});
        set(&mut value, &["a", "b"], None);
        assert_eq!(value, json!({}));
        set(&mut value, &["a", "b"], Some(json!(1)));
        assert_eq!(value, json!({ "a": { "b": 1 } }));
        set(&mut value, &["a", "b"], None);
        assert_eq!(value, json!({ "a": {} }));
    }
}
