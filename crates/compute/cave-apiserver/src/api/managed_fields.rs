// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who has set which field: `metadata.managedFields` and server-side apply.
//!
//! Follows kubernetes/kubernetes v1.34.0, `staging/src/k8s.io/apimachinery/
//! pkg/util/managedfields/internal`, and `merge/update.go` of
//! sigs.k8s.io/structured-merge-diff v6.3.0 (both Apache-2.0).

use super::decode::write_time;
use super::field_set::{self, Set};
use super::json::{at, entries, fields, items, set, text};
use super::kinds::Kind;
use super::names::MOST;
use super::schema::{root, Node};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// The annotation in which `kubectl apply` keeps what it has sent.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// More updaters than this are not told apart: the oldest become one entry.
const MOST_UPDATERS: usize = 10;

/// Who writes, and how.
#[derive(Debug, Clone, Copy)]
pub struct Writer<'a> {
    pub manager: &'a str,
    /// `status`, `scale` or "" for the object itself.
    pub subresource: &'a str,
    pub at: DateTime<Utc>,
}

impl Writer<'_> {
    /// The time of an entry. Kubernetes gives none to a write through `/scale`.
    fn time(&self) -> String {
        match self.subresource {
            "scale" => String::new(),
            _ => write_time(self.at),
        }
    }
}

/// One entry of `managedFields`.
#[derive(Debug, Clone)]
struct Entry {
    manager: String,
    applied: bool,
    api_version: String,
    subresource: String,
    time: String,
    fields: Set,
}

impl Entry {
    fn read(json: &Value) -> Option<Self> {
        let applied = match text(json, &["operation"]) {
            "Apply" => true,
            "Update" => false,
            _ => return None,
        };
        let api_version = text(json, &["apiVersion"]);
        if api_version.is_empty() || text(json, &["fieldsType"]) != "FieldsV1" {
            return None;
        }
        Some(Self {
            manager: text(json, &["manager"]).into(),
            applied,
            api_version: api_version.into(),
            subresource: text(json, &["subresource"]).into(),
            time: text(json, &["time"]).into(),
            fields: Set::from_json(json.get("fieldsV1").unwrap_or(&json!({})))?,
        })
    }

    fn write(&self) -> Value {
        let mut json = json!({
            "manager": self.manager,
            "operation": if self.applied { "Apply" } else { "Update" },
            "apiVersion": self.api_version,
            "fieldsType": "FieldsV1",
            "fieldsV1": self.fields.to_json(),
        });
        if !self.time.is_empty() {
            json["time"] = self.time.as_str().into();
        }
        if !self.subresource.is_empty() {
            json["subresource"] = self.subresource.as_str().into();
        }
        json
    }

    /// Whether both are the entry of one manager. An applier has one for all
    /// versions of the API.
    fn is_of(&self, other: &Self) -> bool {
        self.manager == other.manager
            && self.applied == other.applied
            && self.subresource == other.subresource
            && (self.applied || self.api_version == other.api_version)
    }

    /// The manager in the message about a conflict.
    fn shown(&self) -> String {
        let mut shown = format!("{:?}", self.manager);
        if !self.subresource.is_empty() {
            shown = format!("{shown} with subresource {:?}", self.subresource);
        }
        if !self.applied {
            shown = format!("{shown} using {}", self.api_version);
        }
        shown
    }
}

/// Another manager has a field that an apply wants to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub manager: String,
    pub field: String,
}

/// Why nothing was applied.
#[derive(Debug)]
pub enum Refused {
    /// The conflicts for a message: there can be more.
    Conflicts(Vec<Conflict>),
    /// The configuration does not fit the type.
    Wrong(Vec<String>),
}

fn read(object: &Value) -> Option<Vec<Entry>> {
    items(object, &["metadata", "managedFields"])
        .iter()
        .map(Entry::read)
        .collect()
}

fn write(object: &mut Value, mut entries: Vec<Entry>) {
    entries.retain(|entry| !entry.fields.is_empty() || entry.applied);
    // By operation, second, manager, version and subresource.
    entries.sort_by(|a, b| {
        let key = |e: &Entry| {
            let names = (
                e.manager.clone(),
                e.api_version.clone(),
                e.subresource.clone(),
            );
            (!e.applied, e.time.clone(), names)
        };
        key(a).cmp(&key(b))
    });
    let entries: Vec<Value> = entries.iter().map(Entry::write).collect();
    let entries = (!entries.is_empty()).then_some(Value::Array(entries));
    set(object, &["metadata", "managedFields"], entries);
}

fn without_entries(object: &Value) -> Value {
    let mut object = object.clone();
    set(&mut object, &["metadata", "managedFields"], None);
    object
}

/// What nobody manages: the names of the object and what the server sets.
fn never_managed() -> Set {
    Set::of(&[
        &["apiVersion"],
        &["kind"],
        &["metadata"],
        &["metadata", "name"],
        &["metadata", "namespace"],
        &["metadata", "creationTimestamp"],
        &["metadata", "selfLink"],
        &["metadata", "uid"],
        &["metadata", "clusterName"],
        &["metadata", "generation"],
        &["metadata", "managedFields"],
        &["metadata", "resourceVersion"],
    ])
}

/// The part of `fields` that a write through this route can change.
fn of_route(fields: Set, kind: &Kind, subresource: &str) -> Set {
    match subresource {
        "status" => super::prepare::not_with_status(kind).iter().fold(
            fields.only("status").union(&fields.only("metadata")),
            |fields, field| fields.without(&["metadata", field]),
        ),
        _ if kind.status => fields.without(&["status"]),
        _ => fields,
    }
}

/// Takes from every entry but `own` what has changed between two states.
/// Returns the conflicts instead if there are any and `force` is not set.
fn take_from_others(
    entries: &mut Vec<Entry>,
    own: Option<&Entry>,
    changed: &Set,
    removed: &Set,
    force: bool,
) -> Result<(), Conflicts> {
    let others = |entry: &Entry| own.is_none_or(|own| !own.is_of(entry));
    if !force {
        let mut conflicts = Vec::new();
        for entry in entries.iter().filter(|entry| others(entry)) {
            let both = entry.fields.intersection(changed);
            if !both.is_empty() {
                conflicts.push((entry.shown(), both));
            }
        }
        if !conflicts.is_empty() {
            conflicts.sort_by(|a, b| a.0.cmp(&b.0));
            return Err(conflicts);
        }
    }
    for entry in entries.iter_mut().filter(|entry| others(entry)) {
        entry.fields = entry.fields.difference(changed).difference(removed);
    }
    entries.retain(|entry| !entry.fields.is_empty());
    Ok(())
}

/// Notes in `new` who has changed what since `live`, for a create, an update
/// or a patch. `live` is `Null` for a create.
///
/// An object without any entry stays without: one that was stored by the
/// program itself, or whose entries somebody has taken away.
pub fn track(live: &Value, new: &mut Value, kind: &Kind, writer: Writer<'_>) {
    let sent = at(new, &["metadata", "managedFields"]).cloned();
    let own_route = writer.subresource.is_empty();
    // A list with one empty entry in it asks to forget all of them.
    let forget = sent
        .as_ref()
        .is_some_and(|sent| *sent == json!([]) || *sent == json!([{}]));
    let entries = match read(new) {
        _ if own_route && forget => Vec::new(),
        Some(entries) if own_route && !entries.is_empty() => entries,
        _ => read(live).unwrap_or_default(),
    };
    set(new, &["metadata", "managedFields"], None);
    if entries.is_empty() && !live.is_null() {
        return;
    }
    let entries = updated(live, new, kind, writer, entries);
    write(new, entries);
}

/// An object that says nothing, as Go writes it. A new object is compared with
/// it, so that nobody becomes the manager of a field that is always there.
fn empty(kind: &Kind) -> Value {
    let mut empty = json!({});
    super::decode::normalise(&mut empty, &root(kind.object));
    empty
}

fn updated(
    live: &Value,
    new: &Value,
    kind: &Kind,
    writer: Writer<'_>,
    mut entries: Vec<Entry>,
) -> Vec<Entry> {
    if kind.kind == "Event" {
        // What an entry of the other form of an event is about has other names
        // here. Kubernetes forgets it, too.
        let version = kind.api_version();
        entries.retain(|entry| entry.api_version == version);
    }
    let node = root(kind.object);
    let live = if live.is_null() {
        empty(kind)
    } else {
        without_entries(live)
    };
    let found = field_set::compare(&live, new, &node);
    let route = |set: Set| of_route(set, kind, writer.subresource);
    let (changed, removed) = (
        route(found.modified.union(&found.added)),
        route(found.removed),
    );
    // With force there are no conflicts.
    let _ = take_from_others(&mut entries, None, &changed, &removed, true);

    let changed = changed.difference(&never_managed());
    if !changed.is_empty() {
        let own = Entry {
            manager: writer.manager.into(),
            applied: false,
            api_version: kind.api_version(),
            subresource: writer.subresource.into(),
            time: writer.time(),
            fields: changed,
        };
        match entries.iter_mut().find(|entry| entry.is_of(&own)) {
            Some(entry) => {
                entry.fields = entry.fields.union(&own.fields);
                entry.time = own.time;
            }
            None => entries.push(own),
        }
    }
    cap(&mut entries);
    entries
}

/// Merges the oldest updaters of a version until there are not too many
/// (`capmanagers.go`).
fn cap(entries: &mut Vec<Entry>) {
    const BUCKET: &str = "ancient-changes";
    let mut updaters: Vec<usize> = (0..entries.len())
        .filter(|&i| !entries[i].applied)
        .collect();
    let mut too_many = updaters.len().saturating_sub(MOST_UPDATERS);
    updaters.sort_by_cached_key(|&i| (entries[i].time.clone(), entries[i].manager.clone()));
    let mut oldest: HashMap<String, usize> = HashMap::new();
    let mut merged = HashSet::new();
    for later in updaters {
        let version = entries[later].api_version.clone();
        let Some(earlier) = oldest.insert(version, later).filter(|_| too_many > 0) else {
            continue;
        };
        // The larger part stays where it is, the oldest one.
        let mut fields = std::mem::take(&mut entries[earlier].fields);
        fields.extend(&entries[later].fields);
        let bucket = &mut entries[later];
        bucket.fields = fields;
        bucket.manager = BUCKET.into();
        bucket.subresource = String::new();
        merged.insert(earlier);
        too_many -= 1;
    }
    let mut index = 0..;
    entries.retain(|_| index.next().is_some_and(|index| !merged.contains(&index)));
}

/// Applies a configuration: `live` with what `config` sets, without what this
/// manager set before and leaves out now, and with the entries of that.
///
/// `live` is `{}`, with the names of the object, for one that is not there.
/// `config` has no managed fields.
pub fn apply(
    live: &Value,
    config: &Value,
    kind: &Kind,
    writer: Writer<'_>,
    force: bool,
) -> Result<Value, Refused> {
    let done = |applied| keep_last_applied(applied, config, writer);
    let mut refused = match apply_once(live, config, kind, writer, force)? {
        Ok(applied) => return Ok(done(applied)),
        Err(conflicts) => conflicts,
    };
    // Who has used `kubectl apply` and goes on with `--server-side` is not in
    // conflict with oneself: fields that are as they were applied are taken.
    let own = (writer.manager == "kubectl")
        .then(|| as_last_applied(live, kind))
        .flatten();
    if let Some(own) = own {
        for (_, fields) in &mut refused {
            *fields = fields.difference(&own);
        }
    }
    let mut conflicts = Vec::new();
    for (manager, fields) in &refused {
        for field in fields.paths() {
            if conflicts.len() < MOST {
                let manager = manager.clone();
                conflicts.push(Conflict { manager, field });
            }
        }
    }
    if !conflicts.is_empty() {
        return Err(Refused::Conflicts(conflicts));
    }
    match apply_once(live, config, kind, writer, true)? {
        Ok(applied) => Ok(done(applied)),
        // With force there are no conflicts.
        Err(_) => Err(Refused::Conflicts(conflicts)),
    }
}

/// Another manager by its name in a message, and the fields it has.
type Conflicts = Vec<(String, Set)>;

fn apply_once(
    live: &Value,
    config: &Value,
    kind: &Kind,
    writer: Writer<'_>,
    force: bool,
) -> Result<Result<Value, Conflicts>, Refused> {
    let node: Node = root(kind.object);
    let mut wrong = Vec::new();
    field_set::check(config, &node, &mut wrong);
    if !wrong.is_empty() {
        return Err(Refused::Wrong(wrong));
    }
    let mut entries = read(live).unwrap_or_default();
    let mut live = without_entries(live);
    super::decode::normalise(&mut live, &node);
    if entries.is_empty() {
        let before = Writer {
            manager: "before-first-apply",
            ..writer
        };
        entries = updated(&Value::Null, &live, kind, before, entries);
    }

    let mut own = Entry {
        manager: writer.manager.into(),
        applied: true,
        api_version: kind.api_version(),
        subresource: writer.subresource.into(),
        time: writer.time(),
        fields: of_route(
            field_set::fields_of(config, &node),
            kind,
            writer.subresource,
        ),
    };
    let last = entries.iter().find(|entry| entry.is_of(&own)).cloned();
    entries.retain(|entry| !entry.is_of(&own));

    let merged = field_set::merge(&live, config, &node);
    let mut owned = own.fields.clone();
    for entry in &entries {
        owned.extend(&entry.fields);
    }
    let last_fields = last
        .as_ref()
        .map(|entry| entry.fields.clone())
        .unwrap_or_default();
    let mut new = field_set::prune(&merged, &last_fields, &owned, &node);

    let found = field_set::compare(&live, &new, &node);
    let route = |set: Set| of_route(set, kind, writer.subresource);
    let changed = route(found.modified.union(&found.added));
    let removed = route(found.removed);
    if let Err(conflicts) = take_from_others(&mut entries, None, &changed, &removed, force) {
        return Ok(Err(conflicts));
    }

    own.fields = own.fields.difference(&never_managed());
    if new == live {
        // Nothing has changed, so the time of the last change stays.
        if let Some(last) = last {
            own.time = last.time;
        }
    }
    if !own.fields.is_empty() {
        entries.push(own);
    }
    write(&mut new, entries);
    Ok(Ok(new))
}

/// The fields that are as `kubectl apply` has left them.
fn as_last_applied(live: &Value, kind: &Kind) -> Option<Set> {
    let last = text(live, &["metadata", "annotations", LAST_APPLIED]);
    let last: Value = serde_json::from_str(last).ok()?;
    if text(&last, &["apiVersion"]) != kind.api_version() {
        return None;
    }
    let node = root(kind.object);
    let found = field_set::compare(&last, &without_entries(live), &node);
    let differs = found.modified.union(&found.added).union(&found.removed);
    Some(field_set::fields_of(&last, &node).difference(&differs))
}

/// Keeps the annotation of `kubectl apply` up to date, if there is one.
fn keep_last_applied(mut applied: Value, config: &Value, writer: Writer<'_>) -> Value {
    let there = entries(&applied, &["metadata", "annotations"])
        .any(|(name, value)| name == LAST_APPLIED && value.as_str() != Some(""));
    if writer.manager == "kubectl" && there {
        let mut config = config.clone();
        if let Some(annotations) = config.pointer_mut("/metadata/annotations") {
            fields(annotations).remove(LAST_APPLIED);
        }
        let config = Value::String(format!("{config}\n"));
        set(
            &mut applied,
            &["metadata", "annotations", LAST_APPLIED],
            Some(config),
        );
    }
    applied
}

/// The message of Kubernetes for these conflicts.
pub fn conflict_message(conflicts: &[Conflict]) -> String {
    if let [Conflict { manager, field }] = conflicts {
        return format!("Apply failed with 1 conflict: conflict with {manager}: {field}");
    }
    let mut lines = Vec::new();
    let mut before = None;
    for Conflict { manager, field } in conflicts {
        if before != Some(manager) {
            lines.push(format!("conflicts with {manager}:"));
            before = Some(manager);
        }
        lines.push(format!("- {field}"));
    }
    format!(
        "Apply failed with {} conflicts: {}",
        conflicts.len(),
        lines.join("\n")
    )
}
