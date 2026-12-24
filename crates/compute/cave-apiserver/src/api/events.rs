// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Events have two forms: that of the core group, which is the one that is
//! stored, and that of `events.k8s.io`, which calls some fields otherwise.
//!
//! Follows kubernetes/kubernetes v1.34.0, `pkg/apis/events/v1/conversion.go`
//! (Apache-2.0).

use super::decode::normalise;
use super::json::fields;
use super::kinds::{by_kind, Kind};
use super::schema::root;
use serde_json::Value;
use std::sync::Arc;

pub const GROUP: &str = "events.k8s.io";

/// The fields with two names: in the core group, and in the other one.
const NAMES: [(&str, &str); 7] = [
    ("involvedObject", "regarding"),
    ("message", "note"),
    ("source", "deprecatedSource"),
    ("firstTimestamp", "deprecatedFirstTimestamp"),
    ("lastTimestamp", "deprecatedLastTimestamp"),
    ("count", "deprecatedCount"),
    ("reportingComponent", "reportingController"),
];

fn renamed(event: &Value, kind: &Kind, to_core: bool) -> Value {
    let mut event = event.clone();
    let object = fields(&mut event);
    for (core, other) in NAMES {
        let (from, to) = if to_core {
            (other, core)
        } else {
            (core, other)
        };
        if let Some(value) = object.remove(from) {
            object.insert(to.into(), value);
        }
    }
    object.insert("apiVersion".into(), kind.api_version().into());
    normalise(&mut event, &root(kind.object));
    event
}

/// The form that is stored, of an object in the form of `kind`.
pub fn to_stored(object: Value, kind: &Kind) -> Value {
    match by_kind(kind.stored).filter(|_| kind.group == GROUP) {
        Some(core) => renamed(&object, core, true),
        None => object,
    }
}

/// The form of `kind`, of an object as it is stored.
pub fn to_shown(object: Arc<Value>, kind: &Kind) -> Arc<Value> {
    if kind.group == GROUP {
        Arc::new(renamed(&object, kind, false))
    } else {
        object
    }
}
