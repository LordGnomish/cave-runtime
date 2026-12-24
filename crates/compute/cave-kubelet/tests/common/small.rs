// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A small apiserver in this process, for where the real one is not: it
//! keeps objects in memory and knows the few calls a kubelet makes, with the
//! answers of the real one.

#![allow(dead_code)]

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

struct Inner {
    /// By `<collection>/<name>`, such as `/api/v1/namespaces/shop/pods/web`.
    objects: BTreeMap<String, Value>,
    version: u64,
    /// The calls that changed something: method and path.
    calls: Vec<(String, String)>,
    /// Paths that begin so are not there at all.
    unknown: Vec<String>,
}

#[derive(Clone)]
pub struct Small {
    inner: Arc<Mutex<Inner>>,
    changes: broadcast::Sender<(String, Value)>,
    pub url: String,
}

fn problem(code: StatusCode, reason: &str, message: String) -> Response {
    let status = json!({
        "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
        "message": message, "reason": reason, "code": code.as_u16()
    });
    (code, Json(status)).into_response()
}

/// RFC 7386
fn merge(target: &mut Value, patch: &Value) {
    let Some(members) = patch.as_object() else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    for (name, value) in members {
        if value.is_null() {
            target.as_object_mut().unwrap().remove(name);
        } else {
            merge(&mut target[name], value);
        }
    }
}

impl Small {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let inner = Inner {
            objects: BTreeMap::new(),
            version: 1,
            calls: vec![],
            unknown: vec![],
        };
        let small = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            inner: Arc::new(Mutex::new(inner)),
            changes: broadcast::channel(1000).0,
        };
        let app = Router::new().fallback(answer).with_state(small.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        small
    }

    pub fn client(&self) -> kube::Client {
        rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .ok();
        let mut config = kube::Config::new(self.url.parse().unwrap());
        config.proxy_url = None;
        kube::Client::try_from(config).unwrap()
    }

    pub fn get(&self, path: &str) -> Option<Value> {
        self.inner.lock().unwrap().objects.get(path).cloned()
    }

    /// The objects of a collection.
    pub fn all(&self, collection: &str) -> Vec<Value> {
        let inner = self.inner.lock().unwrap();
        let start = format!("{collection}/");
        let objects = inner
            .objects
            .iter()
            .filter(|(key, _)| key.starts_with(&start));
        objects.map(|(_, object)| object.clone()).collect()
    }

    pub fn calls(&self) -> Vec<(String, String)> {
        self.inner.lock().unwrap().calls.clone()
    }

    /// This apiserver has nothing at `path`.
    pub fn has_no(&self, path: &str) {
        self.inner.lock().unwrap().unknown.push(path.into());
    }

    pub fn put(&self, path: &str, mut object: Value) -> Value {
        let mut inner = self.inner.lock().unwrap();
        inner.version += 1;
        object["metadata"]["resourceVersion"] = json!(inner.version.to_string());
        if object["metadata"]["uid"].is_null() {
            object["metadata"]["uid"] = json!(uuid::Uuid::new_v4().to_string());
        }
        let known = inner.objects.insert(path.into(), object.clone());
        let kind = if known.is_some() { "MODIFIED" } else { "ADDED" };
        let change = json!({"type": kind, "object": object});
        self.changes.send((path.into(), change)).ok();
        object
    }

    pub fn delete(&self, path: &str) -> Option<Value> {
        let mut inner = self.inner.lock().unwrap();
        let gone = inner.objects.remove(path)?;
        let change = json!({"type": "DELETED", "object": gone});
        self.changes.send((path.into(), change)).ok();
        Some(gone)
    }

    /// The pods, of all namespaces, that `query` asks for.
    fn wanted(path: &str, query: &str, key: &str, object: &Value) -> bool {
        let end = path.trim_start_matches("/api/v1/");
        let is_in = key.starts_with(&format!("{path}/")) || key.contains(&format!("/{end}/"));
        let node = query.split('&').find_map(|part| {
            part.strip_prefix("fieldSelector=spec.nodeName%3D")
                .or(part.strip_prefix("fieldSelector=spec.nodeName="))
        });
        is_in && node.is_none_or(|node| object["spec"]["nodeName"] == node)
    }

    fn list(&self, path: &str, query: &str) -> Response {
        let inner = self.inner.lock().unwrap();
        let items = inner.objects.iter();
        let items = items.filter(|(key, object)| Self::wanted(path, query, key, object));
        let items: Vec<&Value> = items.map(|(_, object)| object).collect();
        Json(json!({
            "kind": "List", "apiVersion": "v1", "items": items,
            "metadata": {"resourceVersion": inner.version.to_string()}
        }))
        .into_response()
    }

    fn watch(&self, path: &str, query: &str) -> Response {
        let since = query
            .split('&')
            .find_map(|part| part.strip_prefix("resourceVersion="));
        let since: u64 = since.and_then(|since| since.parse().ok()).unwrap_or(0);
        let (path, query) = (path.to_string(), query.to_string());
        let inner = self.inner.lock().unwrap();
        let mut changes = self.changes.subscribe();
        let version = |object: &Value| -> u64 {
            let version = object["metadata"]["resourceVersion"].as_str();
            version
                .and_then(|version| version.parse().ok())
                .unwrap_or(0)
        };
        let missed = inner.objects.iter().filter(|(key, object)| {
            version(object) > since && Self::wanted(&path, &query, key, object)
        });
        let missed: Vec<Value> = missed
            .map(|(_, object)| json!({"type": "ADDED", "object": object}))
            .collect();
        drop(inner);
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<Bytes>(100);
        tokio::spawn(async move {
            for change in missed {
                sender.send(format!("{change}\n").into()).await.ok();
            }
            while let Ok((key, change)) = changes.recv().await {
                if Self::wanted(&path, &query, &key, &change["object"])
                    && sender.send(format!("{change}\n").into()).await.is_err()
                {
                    return;
                }
            }
        });
        let stream = futures::stream::poll_fn(move |context| {
            receiver
                .poll_recv(context)
                .map(|piece| piece.map(Ok::<_, std::io::Error>))
        });
        Body::from_stream(stream).into_response()
    }
}

async fn answer(State(small): State<Small>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let (path, query) = (
        parts.uri.path(),
        parts.uri.query().unwrap_or("").to_string(),
    );
    if parts.method != Method::GET {
        let call = (parts.method.to_string(), path.to_string());
        small.inner.lock().unwrap().calls.push(call);
    }
    let (object, part) = ["/status", "/token"]
        .iter()
        .find_map(|part| Some((path.strip_suffix(part)?, *part)))
        .unwrap_or((path, ""));
    let missing = || {
        let message = format!("{object} not found");
        problem(StatusCode::NOT_FOUND, "NotFound", message)
    };
    let unknown = small.inner.lock().unwrap().unknown.clone();
    if unknown.iter().any(|start| path.starts_with(start)) {
        return missing();
    }
    let plural = [
        "pods",
        "services",
        "nodes",
        "leases",
        "events",
        "tokenreviews",
    ];
    let is_list = plural
        .iter()
        .any(|name| path.ends_with(&format!("/{name}")));
    match (parts.method, part) {
        (Method::GET, _) if is_list && query.contains("watch=true") => small.watch(path, &query),
        (Method::GET, _) if is_list => small.list(path, &query),
        (Method::GET, _) => match small.get(object) {
            Some(object) => Json(object).into_response(),
            None => missing(),
        },
        (Method::POST, "/token") => {
            let seconds = body["spec"]["expirationSeconds"].as_i64().unwrap();
            let until = chrono::Utc::now() + chrono::Duration::seconds(seconds);
            let until = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let pod = &body["spec"]["boundObjectRef"]["name"];
            let mut made = body.clone();
            let token = format!("made for {}", pod.as_str().unwrap());
            made["status"] = json!({"token": token, "expirationTimestamp": until});
            Json(made).into_response()
        }
        (Method::POST, _) if path.ends_with("/tokenreviews") => {
            let mut made = body.clone();
            let known = body["spec"]["token"]
                .as_str()
                .and_then(|t| t.strip_prefix("i am "));
            made["status"] = match known {
                Some(name) => json!({"authenticated": true, "user": {"username": name}}),
                None => json!({"authenticated": false}),
            };
            Json(made).into_response()
        }
        (Method::POST, _) if path.ends_with("/subjectaccessreviews") => {
            let mut made = body.clone();
            made["status"] = json!({"allowed": body["spec"]["user"] == "admin"});
            Json(made).into_response()
        }
        (Method::POST, _) => {
            let name = body["metadata"]["name"]
                .as_str()
                .unwrap_or("generated")
                .to_string();
            let key = format!("{path}/{name}");
            if small.get(&key).is_some() {
                let message = format!("{key} already exists");
                return problem(StatusCode::CONFLICT, "AlreadyExists", message);
            }
            (StatusCode::CREATED, Json(small.put(&key, body))).into_response()
        }
        (Method::PATCH, _) => {
            let Some(mut there) = small.get(object) else {
                return missing();
            };
            for name in ["uid", "resourceVersion"] {
                let wanted = &body["metadata"][name];
                if !wanted.is_null() && *wanted != there["metadata"][name] {
                    let message = "the object has been modified".to_string();
                    return problem(StatusCode::CONFLICT, "Conflict", message);
                }
            }
            match part {
                "/status" => merge(&mut there["status"], &body["status"]),
                _ => merge(&mut there, &body),
            }
            Json(small.put(object, there)).into_response()
        }
        (Method::DELETE, _) => {
            let uid = &body["preconditions"]["uid"];
            let there = small.get(object);
            let is_other = there.is_some_and(|there| there["metadata"]["uid"] != *uid);
            if is_other && !uid.is_null() {
                let message = "the UID in the precondition is another".to_string();
                return problem(StatusCode::CONFLICT, "Conflict", message);
            }
            match small.delete(object) {
                Some(gone) => Json(gone).into_response(),
                None => missing(),
            }
        }
        _ => problem(
            StatusCode::METHOD_NOT_ALLOWED,
            "MethodNotAllowed",
            String::new(),
        ),
    }
}
