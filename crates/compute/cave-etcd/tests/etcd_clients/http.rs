// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The HTTP routes, where they have to answer as the gRPC services do.

use super::several_nodes::Bridge;
use super::*;
use axum::body::{to_bytes, Body};
use axum::http::StatusCode;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_stream::StreamExt;
use tower::ServiceExt;

fn b64(bytes: impl AsRef<[u8]>) -> String {
    STANDARD.encode(bytes)
}

impl Server {
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let request = axum::http::Request::post(format!("/api/etcd/v3/{path}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = self.routes.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
        let text = || Value::String(String::from_utf8_lossy(&body).into());
        (
            status,
            serde_json::from_slice(&body).unwrap_or_else(|_| text()),
        )
    }
}

#[tokio::test]
async fn a_key_has_a_name() {
    for server in [Server::new(), Bridge::server(None)] {
        for (path, body) in [
            ("kv/put", json!({"key": "", "value": b64("x")})),
            ("kv/range", json!({"key": ""})),
            ("kv/deleterange", json!({"key": "", "range_end": b64("z")})),
        ] {
            let (status, answer) = server.post(path, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {answer}");
            assert_eq!(answer["message"], "etcdserver: key is not provided");
        }
        assert_eq!(revision(&server.range(all()).await.header), 1);
    }
}

#[tokio::test]
async fn several_nodes_say_what_they_have_deleted() {
    let server = Bridge::server(None);
    for key in ["a", "b", "c"] {
        server.put(key, "1").await;
    }
    for (path, body) in [
        (
            "kv/put",
            json!({"key": b64("a"), "value": b64("2"), "prev_kv": true}),
        ),
        ("kv/deleterange", json!({"key": b64("a"), "prev_kv": true})),
    ] {
        let (status, answer) = server.post(path, body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}: {answer}");
    }
    assert_eq!(server.range(all()).await.count, 3);
    let delete = json!({"key": b64("a"), "range_end": b64("c")});
    let (status, answer) = server.post("kv/deleterange", delete).await;
    assert_eq!((status, &answer["deleted"]), (StatusCode::OK, &json!(2)));
    assert_eq!(answer["header"]["revision"], 5);
    let delete = json!({"key": b64("c"), "range_end": b64(b"\xd0\xc0")});
    let (_, answer) = server.post("kv/deleterange", delete).await;
    assert_eq!(answer["deleted"], 1);
}

/// A client whose computer is off is only noticed by sending it something.
#[tokio::test(start_paused = true)]
async fn a_quiet_watch_sends_something_now_and_then() {
    let server = Server::new();
    let request = axum::http::Request::get("/api/etcd/v3/watch/stream");
    let request = request.body(Body::empty()).unwrap();
    let answer = server.routes.clone().oneshot(request).await.unwrap();
    let mut stream = answer.into_body().into_data_stream();
    for _ in 0..3 {
        let part = tokio::time::timeout(Duration::from_secs(60), stream.next()).await;
        let part = part.expect("nothing is sent").unwrap().unwrap();
        // A line that a reader of the stream leaves out.
        assert!(part.starts_with(b":"), "{part:?}");
    }
}
