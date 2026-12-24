// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a request of a provider says about a user (RFC 7643, RFC 7644).
//!
//! Names are the same in small and capital letters, and null is the same as
//! not there. An attribute that [`ScimUser`] does not have is no error, since a
//! provider sends all it knows in one request. Whatever else cannot be read is
//! one, so that nobody takes it for done.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::okta::ScimUser;

/// The schema of a user, which can stand before the name of an attribute.
const SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:User";

/// How many operations a request can have, how many values for lists, how many
/// a list, and how many octets a text. No provider comes near it, and a request
/// takes no longer than reading it.
const LONGEST: usize = 1000;

/// A request that cannot be read: the kind of RFC 7644 section 3.12, and what
/// is wrong with it.
#[derive(Debug)]
pub(crate) struct NotRead(pub(crate) &'static str, pub(crate) &'static str);

const TOO_MANY: NotRead = NotRead("tooMany", "a request or a list has 1000 values at most");

type Object = Map<String, Value>;

/// What an attribute has.
#[derive(Clone, Copy)]
enum Kind {
    /// A text that has to be there
    Name,
    Flag,
    /// Some parts, each a text
    Parts(&'static [&'static str]),
    /// A list of values with these parts. Each has a `value`.
    List(&'static [&'static str]),
    /// It is not changed over the user.
    ReadOnly,
}

/// The attributes of [`ScimUser`]. Its ID is the one of the server, and its
/// groups are the business of the groups (RFC 7643 section 4.1.2).
const ATTRIBUTES: [(&str, Kind); 5] = [
    ("userName", Kind::Name),
    ("active", Kind::Flag),
    (
        "name",
        Kind::Parts(&["formatted", "givenName", "familyName"]),
    ),
    ("emails", Kind::List(&["value", "type", "primary"])),
    ("groups", Kind::ReadOnly),
];

/// The user in the body of a POST or PUT request (RFC 7644 sections 3.3 and
/// 3.5.1). `active` is what counts if the request does not say it.
pub(crate) fn user_in(body: &Value, active: bool) -> Result<ScimUser, NotRead> {
    let body = body.as_object();
    let body = body.ok_or(NotRead("invalidSyntax", "a user is an object"))?;
    let mut user = Object::new();
    user.insert("active".into(), active.into());
    let mut room = LONGEST;
    let said = said_in(body)?.into_iter();
    for (path, value) in said.filter(|(_, value)| !value.is_null()) {
        // An attribute of another schema can have a name that is no path here.
        if let Some(path) = Path::read(path)?.filter(Path::can_change) {
            path.set(&mut user, true, value, &mut room)?;
        }
    }
    typed(user)
}

/// `user` after a PATCH request (RFC 7644 section 3.5.2).
pub(crate) fn patched(user: &ScimUser, patch: &Value) -> Result<ScimUser, NotRead> {
    let syntax = |detail| NotRead("invalidSyntax", detail);
    let patch = patch.as_object().ok_or(syntax("a patch is an object"))?;
    let operations = named(patch, "Operations")?.and_then(Value::as_array);
    let operations = operations.filter(|operations| !operations.is_empty());
    let Ok(Value::Object(mut user)) = serde_json::to_value(user) else {
        return Err(NotRead("invalidValue", "the user is not an object"));
    };
    let operations = operations.ok_or(syntax("Operations has one or more"))?;
    if operations.len() > LONGEST {
        return Err(TOO_MANY);
    }
    let mut room = LONGEST;
    for operation in operations {
        let operation = operation.as_object();
        let operation = operation.ok_or(syntax("an operation is an object"))?;
        let op = named(operation, "op")?.and_then(Value::as_str);
        let op = op.unwrap_or_default().to_ascii_lowercase();
        if !["add", "remove", "replace"].contains(&op.as_str()) {
            return Err(syntax("op is add, remove or replace"));
        }
        let value = given(operation, "value")?;
        let path = match named(operation, "path")? {
            None => None,
            Some(path) => {
                let path = path.as_str().map(str::trim).filter(|path| !path.is_empty());
                Some(path.ok_or(NotRead("invalidPath", "path is the name of an attribute"))?)
            }
        };
        let path = path.filter(|path| !path.eq_ignore_ascii_case(SCHEMA));
        match path {
            None if op == "remove" => {
                return Err(NotRead(
                    "noTarget",
                    "what is removed has the path of an attribute",
                ));
            }
            None => {
                let said = value.and_then(Value::as_object);
                let said = said.ok_or(syntax("without a path, value has attributes"))?;
                for (path, value) in said_in(said)? {
                    // Whoever sends all they know does not mean to change what
                    // is read only, as with a PUT.
                    if let Some(path) = Path::read(path)?.filter(Path::can_change) {
                        path.set(&mut user, op == "replace", value, &mut room)?;
                    }
                }
            }
            Some(path) => {
                let Some(path) = Path::read(path)? else {
                    continue;
                };
                if !path.can_change() {
                    return Err(NotRead("mutability", "the attribute is read only"));
                }
                if op == "remove" {
                    path.remove(&mut user, value.unwrap_or(&Value::Null), &mut room)?;
                } else {
                    let value = value.ok_or(NotRead("invalidValue", "a value is missing"))?;
                    path.set(&mut user, op == "replace", value, &mut room)?;
                }
            }
        }
    }
    typed(user)
}

fn typed(user: Object) -> Result<ScimUser, NotRead> {
    serde_json::from_value(user.into())
        .map_err(|_| NotRead("invalidValue", "a value of the user is missing"))
}

/// The value with this name, if it is there. A name that is there twice is an
/// error.
fn given<'a>(object: &'a Object, name: &str) -> Result<Option<&'a Value>, NotRead> {
    let mut found = object
        .iter()
        .filter(|(other, _)| other.eq_ignore_ascii_case(name));
    match (found.next(), found.next()) {
        (_, Some(_)) => Err(NotRead("invalidSyntax", "a name is there twice")),
        (one, None) => Ok(one.map(|(_, value)| value)),
    }
}

/// [`given`], where null is the same as not there.
fn named<'a>(object: &'a Object, name: &str) -> Result<Option<&'a Value>, NotRead> {
    Ok(given(object, name)?.filter(|value| !value.is_null()))
}

/// `name` without the schema of a user before it.
fn short(name: &str) -> &str {
    let (schema, rest) = name.split_at_checked(SCHEMA.len()).unwrap_or(("", name));
    match rest.strip_prefix(':') {
        Some(rest) if schema.eq_ignore_ascii_case(SCHEMA) => rest,
        _ => name,
    }
}

/// The attributes in `object`, which can be under the name of the schema too.
fn said_in(object: &Object) -> Result<Vec<(&str, &Value)>, NotRead> {
    let mut said: Vec<(&str, &Value)> = vec![];
    let mut names = HashSet::new();
    let of_schema = named(object, SCHEMA)?.and_then(Value::as_object);
    for (name, value) in object.iter().chain(of_schema.into_iter().flatten()) {
        let name = short(name);
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(NotRead("invalidSyntax", "a name is there twice"));
        }
        said.push((name, value));
    }
    Ok(said)
}

/// Which values of a list are meant: those whose part has this value.
struct Filter {
    part: &'static str,
    value: Value,
}

impl Filter {
    /// `<part> eq <value>`, the one form that providers use here.
    fn read(text: &str, parts: &'static [&'static str]) -> Result<Self, NotRead> {
        let wrong = || NotRead("invalidFilter", "a filter is one part, eq and a value");
        let (part, rest) = text.trim().split_once(' ').ok_or_else(wrong)?;
        let (operator, value) = rest.trim_start().split_once(' ').ok_or_else(wrong)?;
        let part = one_of(parts, part).ok_or_else(wrong)?;
        let value = serde_json::from_str(value.trim()).map_err(|_| wrong())?;
        if !operator.eq_ignore_ascii_case("eq") {
            return Err(wrong());
        }
        let value = part_value(part, &value).map_err(|_| wrong())?;
        Ok(Self { part, value })
    }

    fn is_for(&self, one: &Object) -> bool {
        match (one.get(self.part), &self.value) {
            (Some(Value::String(one)), Value::String(other)) => one.eq_ignore_ascii_case(other),
            (one, other) => one == Some(other),
        }
    }
}

/// `path` in section 3.5.2: an attribute, some of its values, and a part.
struct Path {
    name: &'static str,
    kind: Kind,
    filter: Option<Filter>,
    part: Option<&'static str>,
}

impl Path {
    /// `None` for what [`ScimUser`] does not have.
    fn read(path: &str) -> Result<Option<Self>, NotRead> {
        let wrong = |detail| NotRead("invalidPath", detail);
        let path = short(path);
        let end = path.find(['.', '[']).unwrap_or(path.len());
        let (name, rest) = path.split_at(end);
        let name = name.trim();
        let mut attributes = ATTRIBUTES.into_iter();
        let Some((name, kind)) = attributes.find(|(other, _)| other.eq_ignore_ascii_case(name))
        else {
            return Ok(None);
        };
        let (filter, rest) = match rest.strip_prefix('[') {
            None => (None, rest),
            Some(rest) => {
                let end = rest.rfind(']').ok_or(wrong("a filter has an end"))?;
                (Some(&rest[..end]), &rest[end + 1..])
            }
        };
        let part = match rest.strip_prefix('.') {
            Some(part) => Some(part.trim()),
            None if rest.trim().is_empty() => None,
            None => return Err(wrong("after a filter there is a part")),
        };
        let parts = match kind {
            Kind::ReadOnly => {
                return Ok(Some(Self {
                    name,
                    kind,
                    filter: None,
                    part: None,
                }));
            }
            Kind::Name | Kind::Flag if filter.is_some() || part.is_some() => {
                return Err(wrong("the attribute is one value"));
            }
            Kind::Parts(_) if filter.is_some() => {
                return Err(wrong("the attribute is no list"));
            }
            Kind::Name | Kind::Flag => &[],
            Kind::Parts(parts) | Kind::List(parts) => parts,
        };
        let part = match part {
            None => None,
            Some(part) => match one_of(parts, part) {
                Some(part) => Some(part),
                None => return Ok(None),
            },
        };
        let filter = filter.map(|text| Filter::read(text, parts)).transpose()?;
        Ok(Some(Self {
            name,
            kind,
            filter,
            part,
        }))
    }

    fn can_change(&self) -> bool {
        !matches!(self.kind, Kind::ReadOnly)
    }

    /// Adds `value`, or puts it in the place of what is there. `room` is for
    /// how many values the request can have still.
    fn set(
        &self,
        user: &mut Object,
        replace: bool,
        value: &Value,
        room: &mut usize,
    ) -> Result<(), NotRead> {
        match self.kind {
            Kind::ReadOnly => {}
            Kind::Name => {
                let name = value.as_str().filter(|name| !name.trim().is_empty());
                let name = name.ok_or(NotRead("invalidValue", "userName is a text"))?;
                user.insert(self.name.into(), text(name)?);
            }
            Kind::Flag => {
                user.insert(self.name.into(), flag(value)?.into());
            }
            _ if value.is_null() => self.remove(user, value, room)?,
            Kind::Parts(parts) => {
                let new = match self.part {
                    Some(part) => Object::from_iter([(part.into(), part_value(part, value)?)]),
                    None => parts_of(parts, value)?,
                };
                // What is not said stays.
                match user.get_mut(self.name) {
                    Some(Value::Object(there)) => there.extend(new),
                    _ => {
                        user.insert(self.name.into(), new.into());
                    }
                }
            }
            Kind::List(parts) => {
                let list = list_of(user, self.name);
                if self.filter.is_some() || self.part.is_some() {
                    let new = match self.part {
                        Some(part) => Object::from_iter([(part.into(), part_value(part, value)?)]),
                        None => parts_of(parts, value)?,
                    };
                    self.set_some(list, replace, &new)?;
                } else {
                    let new = all_of(parts, value, room)?;
                    if replace {
                        list.clear();
                    }
                    for one in new {
                        add(list, one);
                    }
                }
                if list.len() > LONGEST {
                    return Err(TOO_MANY);
                }
            }
        }
        Ok(())
    }

    /// Changes the values of a list that are meant. A new one is made if there
    /// is none and the list is empty or `value` is to be added.
    fn set_some(&self, list: &mut Vec<Value>, replace: bool, new: &Object) -> Result<(), NotRead> {
        let mut last = None;
        for (at, one) in list.iter_mut().enumerate() {
            if let Some(one) = one.as_object_mut().filter(|one| self.is_for(one)) {
                one.extend(new.clone());
                last = Some(at);
            }
        }
        if last.is_none() {
            if replace && !list.is_empty() {
                return Err(NotRead("noTarget", "no value is like the filter"));
            }
            let mut one = Object::new();
            if let Some(filter) = &self.filter {
                one.insert(filter.part.into(), filter.value.clone());
            }
            one.extend(new.clone());
            last = Some(list.len());
            list.push(one.into());
        }
        if new.get("primary") == Some(&Value::Bool(true)) {
            only_primary(list, last);
        }
        Ok(())
    }

    fn is_for(&self, one: &Object) -> bool {
        self.filter.as_ref().is_none_or(|filter| filter.is_for(one))
    }

    /// Removes what is there; of a list the ones in `value`, if there are some.
    fn remove(&self, user: &mut Object, value: &Value, room: &mut usize) -> Result<(), NotRead> {
        let needed = Err(NotRead("mutability", "the attribute has a value always"));
        match (self.kind, self.part) {
            (Kind::ReadOnly, _) => {}
            (Kind::Name | Kind::Flag, _) => return needed,
            (Kind::Parts(_), None) => {
                user.insert(self.name.into(), Value::Null);
            }
            (Kind::Parts(_), Some(part)) => {
                if let Some(Value::Object(there)) = user.get_mut(self.name) {
                    there.remove(part);
                }
            }
            // Without its value there is nothing left of it.
            (Kind::List(_), Some("value")) => {
                list_of(user, self.name)
                    .retain(|one| !one.as_object().is_none_or(|one| self.is_for(one)));
            }
            (Kind::List(_), Some(part)) => {
                for one in list_of(user, self.name) {
                    if let Some(one) = one.as_object_mut().filter(|one| self.is_for(one)) {
                        one.remove(part);
                    }
                }
            }
            (Kind::List(parts), None) => {
                let named = match value {
                    Value::Null => None,
                    _ => Some(all_of(parts, value, room)?),
                };
                list_of(user, self.name).retain(|one| {
                    let is_named = |one: &Value| {
                        let named = named.as_ref();
                        named.is_none_or(|named| named.iter().any(|other| is_same(one, other)))
                    };
                    let meant = one.as_object().is_none_or(|one| self.is_for(one));
                    !(meant && is_named(one))
                });
            }
        }
        Ok(())
    }
}

fn one_of(parts: &'static [&'static str], name: &str) -> Option<&'static str> {
    let mut parts = parts.iter().copied();
    parts.find(|part| part.eq_ignore_ascii_case(name))
}

/// `true` and `false`, or the text of it, as some providers write it.
fn flag(value: &Value) -> Result<bool, NotRead> {
    let text = value.as_str().unwrap_or_default();
    match value {
        Value::Bool(flag) => Ok(*flag),
        _ if text.eq_ignore_ascii_case("false") => Ok(false),
        _ if text.eq_ignore_ascii_case("true") => Ok(true),
        _ => Err(NotRead("invalidValue", "a value is true or false")),
    }
}

fn text(value: &str) -> Result<Value, NotRead> {
    if value.len() > LONGEST {
        return Err(NotRead("invalidValue", "a text has 1000 octets at most"));
    }
    Ok(value.into())
}

fn part_value(part: &str, value: &Value) -> Result<Value, NotRead> {
    match value {
        Value::Null => Ok(Value::Null),
        _ if part == "primary" => Ok(flag(value)?.into()),
        Value::String(value) => text(value),
        _ => Err(NotRead("invalidValue", "a value is a text")),
    }
}

/// The parts that are said in `value`.
fn parts_of(parts: &[&str], value: &Value) -> Result<Object, NotRead> {
    let value = value.as_object();
    let value = value.ok_or(NotRead("invalidValue", "a value has parts"))?;
    let mut said = Object::new();
    for part in parts {
        if let Some(value) = given(value, part)? {
            said.insert((*part).into(), part_value(part, value)?);
        }
    }
    Ok(said)
}

/// The values of a list, or the one value. Each has a `value`.
fn all_of(parts: &[&str], value: &Value, room: &mut usize) -> Result<Vec<Object>, NotRead> {
    let all = value
        .as_array()
        .map_or(std::slice::from_ref(value), |all| all);
    *room = room.checked_sub(all.len()).ok_or(TOO_MANY)?;
    let mut said = vec![];
    for one in all {
        let one = parts_of(parts, one)?;
        if !one.get("value").is_some_and(Value::is_string) {
            return Err(NotRead("invalidValue", "a value of a list has a value"));
        }
        said.push(one);
    }
    Ok(said)
}

fn list_of<'a>(user: &'a mut Object, name: &str) -> &'a mut Vec<Value> {
    let list = user.entry(name).or_insert_with(|| Value::Array(vec![]));
    if !list.is_array() {
        *list = Value::Array(vec![]);
    }
    list.as_array_mut().expect("it is one now")
}

fn is_same(one: &Value, other: &Object) -> bool {
    one.get("value") == other.get("value")
}

/// Adds a value to a list, or changes the one that is there already.
fn add(list: &mut Vec<Value>, new: Object) {
    let is_primary = new.get("primary") == Some(&Value::Bool(true));
    let there = list.iter().position(|one| is_same(one, &new));
    let at = there.unwrap_or(list.len());
    match there.and_then(|at| list[at].as_object_mut()) {
        Some(one) => one.extend(new),
        None => list.push(new.into()),
    }
    if is_primary {
        only_primary(list, Some(at));
    }
}

/// One value of a list is the primary one at most (RFC 7643 section 2.4).
fn only_primary(list: &mut [Value], only: Option<usize>) {
    for (at, one) in list.iter_mut().enumerate() {
        if let Some(primary) = one.get_mut("primary").filter(|_| Some(at) != only) {
            if primary.as_bool() == Some(true) {
                *primary = false.into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse as _;
    use serde_json::json;

    use super::*;

    fn patch(operations: Vec<Value>) -> Result<ScimUser, NotRead> {
        let user = user_in(&json!({"userName": "alice"}), true).expect("a user");
        patched(&user, &json!({"Operations": operations}))
    }

    fn emails(from: usize, to: usize) -> Vec<Value> {
        let email = |n| json!({"value": format!("{n}@example.com")});
        (from..to).map(email).collect()
    }

    /// Whoever runs the server sees that a provider is told no, and why.
    #[test]
    fn a_request_that_is_refused_is_in_the_log() {
        let (lines, _guard) = crate::log_lines::Lines::here();
        let refused = patch(vec![json!({
            "op": "replace", "value": {"active": false, "emails": [{"type": "a secret"}]},
        })]);
        let _ = refused.expect_err("no value").into_response();
        assert_eq!(lines.with("invalidValue"), 1);
        assert_eq!(lines.with("a value of a list has a value"), 1);
        assert_eq!(lines.with("a secret"), 0);
    }

    #[test]
    fn a_request_has_a_limit() {
        let body = |emails: Vec<Value>| json!({"userName": "alice", "emails": emails});
        let user = user_in(&body(emails(0, LONGEST)), true).expect("as many as can be");
        assert_eq!(user.emails.len(), LONGEST);
        let refused = |user: Result<ScimUser, NotRead>| user.expect_err("too much").0;
        assert_eq!(
            refused(user_in(&body(emails(0, LONGEST + 1)), true)),
            "tooMany"
        );

        let add = |emails| json!({"op": "add", "path": "emails", "value": emails});
        let one = |n| add(emails(n, n + 1));
        assert!(patch((0..LONGEST).map(one).collect()).is_ok());
        assert_eq!(refused(patch((0..=LONGEST).map(one).collect())), "tooMany");
        let named = |_| json!({"op": "replace", "path": "userName", "value": "bob"});
        assert!(patch((0..LONGEST).map(named).collect()).is_ok());
        assert_eq!(
            refused(patch((0..=LONGEST).map(named).collect())),
            "tooMany"
        );
        // All values of a request together, also the same ones again.
        let half = || add(emails(0, LONGEST / 2 + 1));
        assert_eq!(refused(patch(vec![half(), half()])), "tooMany");
        // The ones that are there count for the list.
        let more = json!({"Operations": [one(LONGEST)]});
        assert_eq!(refused(patched(&user, &more)), "tooMany");
        let more = json!({"op": "add", "path": "emails[value eq \"x\"].type", "value": "work"});
        let more = json!({"Operations": [more]});
        assert_eq!(refused(patched(&user, &more)), "tooMany");

        let name = |length| json!({"userName": "a".repeat(length)});
        assert!(user_in(&name(LONGEST), true).is_ok());
        assert_eq!(refused(user_in(&name(LONGEST + 1), true)), "invalidValue");
        let long = json!({"op": "add", "path": "name.givenName", "value": "a".repeat(LONGEST + 1)});
        assert_eq!(refused(patch(vec![long])), "invalidValue");
    }

    /// The time for many names is the one for reading them.
    #[test]
    fn many_names_are_read_in_one_go() {
        let mut body: Object = (0..100_000).map(|n| (format!("n{n}"), 1.into())).collect();
        body.insert("userName".into(), "alice".into());
        let begun = std::time::Instant::now();
        assert!(user_in(&body.clone().into(), true).is_ok());
        // One after the other with all before it is minutes.
        assert!(begun.elapsed().as_secs() < 10);
        body.insert("N99999".into(), 1.into());
        let twice = user_in(&body.into(), true).expect_err("a name is there twice");
        assert_eq!(twice.0, "invalidSyntax");
    }
}
