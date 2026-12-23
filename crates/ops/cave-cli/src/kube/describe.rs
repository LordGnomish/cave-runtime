// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An object as text to read, in the form `kubectl describe` has for kinds it
//! has no form of their own for.

use base64::Engine as _;
use serde_json::{Map, Value};
use std::fmt::Write as _;

/// What `kubectl apply` keeps here is the whole object once more, with what is
/// in a secret.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

pub fn describe(object: &Value, events: &[Value]) -> String {
    let metadata = &object["metadata"];
    let text = |value: &Value| value.as_str().unwrap_or("<none>").to_string();
    let mut head = vec![("Name", vec![text(&metadata["name"])])];
    if metadata["namespace"].is_string() {
        head.push(("Namespace", vec![text(&metadata["namespace"])]));
    }
    head.push(("Labels", pairs(&metadata["labels"], "=")));
    head.push(("Annotations", pairs(&metadata["annotations"], ": ")));
    head.push(("API Version", vec![text(&object["apiVersion"])]));
    head.push(("Kind", vec![text(&object["kind"])]));
    let mut out = String::new();
    for (name, lines) in head {
        let mut name = format!("{name}:");
        for line in lines {
            let _ = writeln!(out, "{name:<14}{line}");
            name.clear();
        }
    }

    let mut rest = object.as_object().cloned().unwrap_or_default();
    for shown in ["apiVersion", "kind"] {
        rest.remove(shown);
    }
    if let Some(Value::Object(metadata)) = rest.get_mut("metadata") {
        for shown in [
            "name",
            "namespace",
            "labels",
            "annotations",
            "managedFields",
        ] {
            metadata.remove(shown);
        }
    }
    if object["kind"] == "Secret" {
        hide(&mut rest);
    }
    fields(&rest, 0, false, &mut out);

    if events.is_empty() {
        out.push_str("Events:       <none>\n");
        return out;
    }
    let mut rows = vec![["Type", "Reason", "From", "Message"].map(String::from)];
    rows.extend(events.iter().map(|event| {
        let from = match event["reportingComponent"].as_str() {
            Some(from) if !from.is_empty() => from,
            _ => event["source"]["component"].as_str().unwrap_or_default(),
        };
        let message = event["message"].as_str().unwrap_or_default().trim();
        [
            text(&event["type"]),
            text(&event["reason"]),
            from.into(),
            message.replace('\n', " "),
        ]
    }));
    out.push_str("Events:\n");
    for line in super::columns(&rows).lines() {
        let _ = writeln!(out, "  {line}");
    }
    out
}

fn pairs(map: &Value, between: &str) -> Vec<String> {
    let lines: Vec<String> = map
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| *name != LAST_APPLIED)
        .map(|(name, value)| format!("{name}{between}{}", value.as_str().unwrap_or_default()))
        .collect();
    if lines.is_empty() {
        return vec!["<none>".into()];
    }
    lines
}

/// Puts the size of what is in a secret in its place.
fn hide(secret: &mut Map<String, Value>) {
    let engine = base64::engine::general_purpose::STANDARD;
    if let Some(Value::Object(data)) = secret.get_mut("data") {
        for value in data.values_mut() {
            let size = engine
                .decode(value.as_str().unwrap_or_default())
                .map_or(0, |bytes| bytes.len());
            *value = format!("{size} bytes").into();
        }
    }
}

/// `imagePullPolicy` as `Image Pull Policy`.
fn title(name: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    for c in name.chars() {
        if c.is_uppercase() && before.is_lowercase() {
            out.push(' ');
        }
        match before {
            ' ' => out.extend(c.to_uppercase()),
            _ => out.push(c),
        }
        before = c;
    }
    out
}

/// The fields whose own fields have the names a user gave them.
const MAPS: &[&str] = &[
    "allocatable",
    "annotations",
    "binaryData",
    "capacity",
    "data",
    "hard",
    "labels",
    "limits",
    "matchLabels",
    "nodeSelector",
    "parameters",
    "requests",
    "selector",
    "used",
];

fn fields(map: &Map<String, Value>, depth: usize, own_names: bool, out: &mut String) {
    let shift = "  ".repeat(depth);
    for (key, value) in map {
        let name = if own_names { key.clone() } else { title(key) };
        match value {
            Value::Object(map) if !map.is_empty() => {
                let _ = writeln!(out, "{shift}{name}:");
                // The selector of a deployment has fields of its own.
                let own_names = MAPS.contains(&key.as_str())
                    && !["matchLabels", "matchExpressions"]
                        .iter()
                        .any(|field| map.contains_key(*field));
                fields(map, depth + 1, own_names, out);
            }
            Value::Array(items) if !items.is_empty() => {
                let _ = writeln!(out, "{shift}{name}:");
                list(items, depth + 1, out);
            }
            Value::String(text) if text.contains('\n') => {
                let _ = writeln!(out, "{shift}{name}:");
                for line in text.lines() {
                    let _ = writeln!(out, "{shift}  {line}");
                }
            }
            value => {
                let _ = writeln!(out, "{shift}{name}:  {}", scalar(value));
            }
        }
    }
}

fn list(items: &[Value], depth: usize, out: &mut String) {
    let shift = "  ".repeat(depth);
    for item in items {
        match item {
            Value::Object(map) => {
                // The first field stands behind the dash.
                let mut text = String::new();
                fields(map, 0, false, &mut text);
                for (index, line) in text.lines().enumerate() {
                    let start = if index == 0 { "- " } else { "  " };
                    let _ = writeln!(out, "{shift}{start}{line}");
                }
            }
            Value::Array(items) => list(items, depth + 1, out),
            value => {
                let _ = writeln!(out, "{shift}{}", scalar(value));
            }
        }
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "<nil>".into(),
        Value::Object(_) | Value::Array(_) => "<none>".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_object_is_described_with_its_events() {
        let pod = json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {
                "name": "web", "namespace": "shop", "labels": { "app": "web", "tier": "front" },
                "managedFields": [{ "manager": "a" }],
            },
            "spec": { "containers": [{ "image": "nginx", "imagePullPolicy": "Always" }], "hostIPC": false },
        });
        let events = [json!({
            "type": "Normal", "reason": "Scheduled", "message": "on node-a",
            "source": { "component": "scheduler" },
        })];
        let expected = "\
Name:         web
Namespace:    shop
Labels:       app=web
              tier=front
Annotations:  <none>
API Version:  v1
Kind:         Pod
Metadata:  <none>
Spec:
  Containers:
    - Image:  nginx
      Image Pull Policy:  Always
  Host IPC:  false
Events:
  Type     Reason      From        Message
  Normal   Scheduled   scheduler   on node-a
";
        assert_eq!(describe(&pod, &events), expected);
    }

    #[test]
    fn what_is_in_a_secret_is_not_shown() {
        let secret = json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": { "name": "a", "annotations": { LAST_APPLIED: "aGVsbG8=" } },
            "data": { "word": "aGVsbG8=" },
        });
        let text = describe(&secret, &[]);
        assert!(text.contains("word:  5 bytes"), "{text}");
        assert!(!text.contains("aGVsbG8="), "{text}");
    }
}
