// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A small apiserver: create, read, replace, delete, list and watch for
//! objects of any kind, without looking into them. It can go away and come
//! back with what it knew.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::watch;

/// Resource, namespace (empty for none) and name.
type Key = (String, String, String);

struct Change {
    version: u64,
    kind: &'static str,
    key: Key,
    object: Value,
}

#[derive(Default)]
struct Store {
    objects: BTreeMap<Key, Value>,
    changes: Vec<Change>,
}

struct Shared {
    store: Mutex<Store>,
    version: watch::Sender<u64>,
}

pub struct SmallApi {
    shared: Arc<Shared>,
    address: SocketAddr,
    running: Option<Runtime>,
}

impl SmallApi {
    pub fn start() -> Self {
        let mut api = Self {
            shared: Arc::new(Shared {
                store: Mutex::default(),
                version: watch::Sender::new(1),
            }),
            address: ([127, 0, 0, 1], 0).into(),
            running: None,
        };
        api.come_back();
        api
    }

    pub fn client(&self) -> kube::Client {
        super::choose_cryptography();
        let url = format!("http://{}", self.address).parse().unwrap();
        kube::Client::try_from(kube::Config::new(url)).unwrap()
    }

    /// Closes the port and every connection.
    pub fn go_away(&mut self) {
        if let Some(runtime) = self.running.take() {
            runtime.shutdown_background();
        }
    }

    /// Answers again on the same port.
    pub fn come_back(&mut self) {
        let start = std::time::Instant::now();
        let listener = loop {
            match std::net::TcpListener::bind(self.address) {
                Ok(listener) => break listener,
                Err(e) if start.elapsed() > Duration::from_secs(5) => panic!("bind: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        listener.set_nonblocking(true).unwrap();
        self.address = listener.local_addr().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let app = Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&self.shared));
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
        self.running = Some(runtime);
    }
}

impl Drop for SmallApi {
    fn drop(&mut self) {
        self.go_away();
    }
}

fn refusal(code: StatusCode, reason: &str) -> Response {
    let body = json!({
        "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
        "message": reason, "reason": reason, "code": code.as_u16(),
    });
    (code, axum::Json(body)).into_response()
}

async fn answer(
    State(shared): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let path: Vec<&str> = uri.path().split('/').filter(|s| !s.is_empty()).collect();
    let rest = match path.as_slice() {
        ["api", _, rest @ ..] | ["apis", _, _, rest @ ..] => rest,
        _ => return refusal(StatusCode::NOT_FOUND, "NotFound"),
    };
    let (namespace, resource, name) = match rest {
        ["namespaces", namespace, resource, name @ ..] => (*namespace, *resource, name.first()),
        [resource, name @ ..] => ("", *resource, name.first()),
        [] => return refusal(StatusCode::NOT_FOUND, "NotFound"),
    };
    let query = |name: &str| {
        let pairs = uri.query().unwrap_or_default().split('&');
        pairs
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| {
                let signs = [("%21", "!"), ("%2F", "/"), ("%2C", ","), ("%3D", "=")];
                let decode = |text: String, (code, sign): (&str, &str)| text.replace(code, sign);
                signs.into_iter().fold(value.to_string(), decode)
            })
    };
    // Of the selectors only `!label` and `metadata.name=name`.
    let labels = query("labelSelector").unwrap_or_default();
    let labels = labels.split(',').filter_map(|s| s.strip_prefix('!'));
    let without_labels: Vec<String> = labels.map(String::from).collect();
    let fields = query("fieldSelector").unwrap_or_default();
    let only = fields.strip_prefix("metadata.name=").map(String::from);
    if method == Method::GET && name.is_none() {
        let scope = Scope {
            resource: resource.into(),
            namespace: namespace.into(),
            without_labels,
            only,
        };
        return match query("watch").as_deref() {
            Some("true" | "1") => {
                let from = query("resourceVersion").and_then(|v| v.parse().ok());
                watch_from(shared, scope, from.unwrap_or(0))
            }
            _ => list(&shared, &scope),
        };
    }
    let object: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let name = match name {
        Some(name) => name.to_string(),
        None => object["metadata"]["name"]
            .as_str()
            .unwrap_or_default()
            .into(),
    };
    let key = (resource.to_string(), namespace.to_string(), name);
    write(
        &shared,
        &method,
        key,
        object,
        rest.last() == Some(&"status"),
    )
}

fn write(shared: &Shared, method: &Method, key: Key, object: Value, status: bool) -> Response {
    let mut store = shared.store.lock().unwrap();
    let old = store.objects.get(&key).cloned();
    let (kind, mut object) = match (method.as_str(), old) {
        ("GET", Some(object)) => return axum::Json(object).into_response(),
        ("POST", None) => ("ADDED", object),
        ("POST", Some(_)) => return refusal(StatusCode::CONFLICT, "AlreadyExists"),
        ("PUT", Some(mut old)) => {
            let (field, other) = if status {
                ("status", "spec")
            } else {
                ("spec", "status")
            };
            let mut new = object;
            if new.get(field).is_some() && old.get(other).is_some() {
                new[other] = old[other].take();
            }
            ("MODIFIED", new)
        }
        ("DELETE", Some(object)) => ("DELETED", object),
        _ => return refusal(StatusCode::NOT_FOUND, "NotFound"),
    };
    let version = *shared.version.borrow() + 1;
    object["metadata"]["resourceVersion"] = json!(version.to_string());
    if !key.1.is_empty() {
        object["metadata"]["namespace"] = json!(key.1);
    }
    if kind == "DELETED" {
        store.objects.remove(&key);
    } else {
        store.objects.insert(key.clone(), object.clone());
    }
    store.changes.push(Change {
        version,
        kind,
        key,
        object: object.clone(),
    });
    drop(store);
    shared.version.send_replace(version);
    axum::Json(object).into_response()
}

struct Scope {
    resource: String,
    namespace: String,
    without_labels: Vec<String>,
    only: Option<String>,
}

impl Scope {
    fn covers(&self, (resource, namespace, name): &Key, object: &Value) -> bool {
        *resource == self.resource
            && (self.namespace.is_empty() || *namespace == self.namespace)
            && self.only.as_ref().is_none_or(|only| name == only)
            && self
                .without_labels
                .iter()
                .all(|label| object["metadata"]["labels"].get(label).is_none())
    }
}

fn list(shared: &Shared, scope: &Scope) -> Response {
    let store = shared.store.lock().unwrap();
    let covered = store.objects.iter().filter(|(k, o)| scope.covers(k, o));
    let items: Vec<&Value> = covered.map(|(_, object)| object).collect();
    let version = shared.version.borrow().to_string();
    axum::Json(json!({
        "kind": "List", "apiVersion": "v1",
        "metadata": { "resourceVersion": version }, "items": items,
    }))
    .into_response()
}

/// The changes after `from` that are in the scope, a line for each.
fn changes(shared: &Shared, scope: &Scope, from: u64) -> (String, u64) {
    let store = shared.store.lock().unwrap();
    let mut text = String::new();
    for change in store.changes.iter().filter(|c| c.version > from) {
        if scope.covers(&change.key, &change.object) {
            let line = json!({ "type": change.kind, "object": change.object });
            text.push_str(&format!("{line}\n"));
        }
    }
    let last = store.changes.last().map_or(from, |c| c.version.max(from));
    (text, last)
}

fn watch_from(shared: Arc<Shared>, scope: Scope, from: u64) -> Response {
    let start = (shared.version.subscribe(), shared, scope, from);
    let stream =
        futures::stream::unfold(start, |(mut version, shared, scope, mut from)| async move {
            loop {
                // A change is in the list before its number is told, so none is
                // missed between the look into the list and the wait.
                version.mark_unchanged();
                let (text, last) = changes(&shared, &scope, from);
                from = last;
                if !text.is_empty() {
                    let next = (version, shared, scope, from);
                    return Some((Ok::<_, std::io::Error>(text), next));
                }
                version.changed().await.ok()?;
            }
        });
    Response::new(Body::from_stream(stream))
}
