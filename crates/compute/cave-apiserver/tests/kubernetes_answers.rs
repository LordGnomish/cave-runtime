// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The server gives the answers of Kubernetes.
//!
//! `kubernetes/recorded.json` holds what a kube-apiserver v1.34.13 answered to
//! a few hundred requests, one after the other; `kubernetes/record.py` wrote it
//! and says how. The same requests go to this server here, and the answers have
//! to be the same but for what is different every time: uids, times, versions,
//! and addresses that the server has chosen.

use serde_json::{Map, Value};

const RECORDED: &str = include_str!("kubernetes/recorded.json");
/// The same for the kinds of the controllers, by `record_controllers.py`.
const CONTROLLERS: &str = include_str!("kubernetes/recorded_controllers.json");

/// Kubernetes warns that this kind has a successor, which is missing here.
const DEPRECATED: &str = "v1 Endpoints is deprecated";

fn is_uid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// A time that the server has set. Those that were sent are of the first of
/// January.
fn is_time(text: &str) -> bool {
    text.len() == 20
        && text.ends_with('Z')
        && text.as_bytes()[10] == b'T'
        && !text.starts_with("2026-01-01")
}

fn is_age(text: &str) -> bool {
    text.strip_suffix('s')
        .is_some_and(|n| n.parse::<u32>().is_ok())
}

/// `text` with every uid and every number in brackets replaced.
fn steady_text(text: &str) -> String {
    if is_time(text) {
        return "<time>".into();
    }
    if is_age(text) {
        return "<age>".into();
    }
    if text.starts_with("10.96.") && !text.starts_with("10.96.0.7") {
        return "<address>".into();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if rest.get(..36).is_some_and(is_uid) {
            out.push_str("<uid>");
            rest = &rest[36..];
            continue;
        }
        let number = rest.strip_prefix('(').and_then(|r| r.split_once(')'));
        if let Some((number, after)) = number.filter(|(n, _)| n.parse::<u64>().is_ok()) {
            out.push_str(if number == "1" { "(1)" } else { "(<number>)" });
            rest = after;
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Whether it is an age in days or years, as a table shows it: what is recorded
/// gets older.
fn is_long_age(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit())
        && text.ends_with(['d', 'y'])
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'y' || c == 'd')
}

/// `value` without what is different every time.
fn steady(value: &Value) -> Value {
    match value {
        Value::String(text) if is_long_age(text) => "<days>".into(),
        Value::String(text) => steady_text(text).into(),
        Value::Array(items) => items.iter().map(steady).collect(),
        Value::Object(fields) => {
            let is_table = fields.get("kind").is_some_and(|kind| kind == "Table");
            let mut out = Map::new();
            for (name, value) in fields {
                let value = match name.as_str() {
                    "resourceVersion" | "continue" => "<given>".into(),
                    "managedFields" => {
                        // Entries of one second are in the order of their
                        // managers, and the requests may take longer or not.
                        let mut entries: Vec<Value> =
                            value.as_array().unwrap().iter().map(steady).collect();
                        entries.sort_by_key(|entry| {
                            format!(
                                "{}{}{}",
                                entry["operation"], entry["manager"], entry["subresource"]
                            )
                        });
                        entries.into()
                    }
                    "columnDefinitions" if is_table => {
                        let columns = value.as_array().unwrap().iter();
                        columns
                            .map(|c| serde_json::json!([c["name"], c["type"], c["priority"]]))
                            .collect()
                    }
                    _ => steady(value),
                };
                out.insert(name.clone(), value);
            }
            Value::Object(out)
        }
        value => value.clone(),
    }
}

/// The paths at which two values differ.
fn differences(path: &str, theirs: &Value, ours: &Value, out: &mut Vec<String>) {
    match (theirs, ours) {
        (Value::Object(a), Value::Object(b)) => {
            let mut names: Vec<&String> = a.keys().chain(b.keys()).collect();
            names.sort();
            names.dedup();
            for name in names {
                let path = format!("{path}.{name}");
                match (a.get(name), b.get(name)) {
                    (Some(a), Some(b)) => differences(&path, a, b, out),
                    (a, b) => out.push(format!("{path}: theirs {a:?}, ours {b:?}")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                differences(&format!("{path}[{i}]"), a, b, out);
            }
        }
        (a, b) if a != b => out.push(format!("{path}: theirs {a}, ours {b}")),
        _ => {}
    }
}

#[tokio::test]
async fn the_answers_are_the_ones_of_kubernetes() {
    compare(RECORDED).await;
}

#[tokio::test]
async fn the_answers_about_the_kinds_of_the_controllers_are_the_ones_of_kubernetes() {
    compare(CONTROLLERS).await;
}

async fn compare(recorded: &str) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = cave_apiserver::router(cave_apiserver::new_state())
        .fallback(cave_apiserver::api::serve::no_such_path);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let steps: Vec<Value> = serde_json::from_str(recorded).unwrap();
    let mut wrong = Vec::new();
    for step in &steps {
        let text = |field: &str| step[field].as_str();
        let method = text("method").unwrap().parse().unwrap();
        let mut request = client
            .request(method, format!("{url}{}", text("path").unwrap()))
            .header("user-agent", text("agent").unwrap());
        if let Some(kind) = text("type") {
            request = request.header("content-type", kind);
        }
        if let Some(accept) = text("accept") {
            request = request.header("accept", accept);
        }
        request = match &step["body"] {
            Value::Null => request,
            Value::String(body) => request.body(body.clone()),
            body => request.body(body.to_string()),
        };
        let answer = request.send().await.unwrap();
        let code = answer.status().as_u16();
        let warnings: Vec<Value> = answer
            .headers()
            .get_all("warning")
            .iter()
            .map(|warning| warning.to_str().unwrap().into())
            .collect();
        let body = answer.text().await.unwrap();
        let ours = serde_json::from_str(&body).unwrap_or(Value::String(body));
        let theirs = &step["answer"];

        let mut found = Vec::new();
        if step["code"] != code {
            found.push(format!(
                "code: theirs {}, ours {code}: {ours}",
                step["code"]
            ));
        } else if step.get("differs").is_some() {
            if theirs["reason"].is_string() && theirs["reason"] != ours["reason"] {
                found.push(format!(
                    "reason: theirs {}, ours {}",
                    theirs["reason"], ours["reason"]
                ));
            }
        } else {
            differences("", &steady(theirs), &steady(&ours), &mut found);
            let expected: Vec<&Value> = step["warnings"].as_array().unwrap().iter().collect();
            let expected: Vec<_> = expected
                .into_iter()
                .filter(|w| !w.as_str().unwrap().contains(DEPRECATED))
                .collect();
            if expected != warnings.iter().collect::<Vec<_>>() {
                found.push(format!("warnings: theirs {expected:?}, ours {warnings:?}"));
            }
        }
        if !found.is_empty() {
            wrong.push(format!(
                "## {}\n{}",
                text("name").unwrap(),
                found.join("\n")
            ));
        }
    }
    let count = wrong.len();
    assert!(
        wrong.is_empty(),
        "{count} of {} answers differ:\n{}",
        steps.len(),
        wrong.join("\n")
    );
}
