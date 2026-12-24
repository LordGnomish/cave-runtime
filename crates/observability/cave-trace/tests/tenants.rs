// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a tenant sees is what it has sent.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use cave_trace::{TraceConfig, TraceState, router};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

/// The same in both tenants.
const TRACE: &str = "0af7651916cd43dd8448eb211c80319c";

struct Traces(Router);

impl Traces {
    fn new() -> Self {
        Self(router(Arc::new(TraceState::new(&TraceConfig::default()))))
    }

    async fn ask(&self, tenant: &str, method: &str, path: &str, body: Value) -> (u16, String) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("x-scope-orgid", tenant)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = self.0.clone().oneshot(request).await.unwrap();
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
        (status, String::from_utf8(body.unwrap().to_vec()).unwrap())
    }

    /// One span of [`TRACE`] with a service, an operation and a tag that have
    /// the name of the tenant in them.
    async fn send(&self, tenant: &str, span: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        let mut tags = json!({"customer": format!("customer-of-{tenant}")});
        tags[format!("only-{tenant}")] = json!("1");
        let spans = json!([{
            "traceId": TRACE,
            "id": span,
            "name": format!("operation-of-{tenant}"),
            "timestamp": now,
            "duration": 1000,
            "localEndpoint": {"serviceName": format!("service-of-{tenant}")},
            "tags": tags,
        }]);
        let (status, answer) = self.ask(tenant, "POST", "/api/v2/spans", spans).await;
        assert!((200..300).contains(&status), "{status} {answer}");
    }
}

#[tokio::test]
async fn a_tenant_sees_what_it_has_sent() {
    let traces = Traces::new();
    // Both have a span with the same id as well.
    traces.send("acme", "00f067aa0ba902b7").await;
    traces.send("globex", "00f067aa0ba902b7").await;
    traces.send("globex", "00f067aa0ba902b8").await;
    let of_acme = "service-of-acme";
    for (own, other) in [("acme", "globex"), ("globex", "acme")] {
        for path in [
            format!("/api/traces/{TRACE}"),
            format!("/tempo/api/traces/{TRACE}"),
            format!("/api/traces?service=service-of-{own}"),
            "/tempo/api/search".into(),
            "/tempo/api/search/tags".into(),
            "/tempo/api/search/tag/customer/values".into(),
            "/api/services".into(),
        ] {
            let (status, answer) = traces.ask(own, "GET", &path, Value::Null).await;
            assert_eq!(status, 200, "{own} {path}: {answer}");
            assert!(answer.contains(own), "{own} {path}: {answer}");
            assert!(!answer.contains(other), "{own} {path}: {answer}");
        }
    }
    for path in [
        format!("/api/traces/{TRACE}"),
        format!("/tempo/api/traces/{TRACE}"),
    ] {
        // The answer says where it has looked.
        for (tenant, named) in [("initech", "`initech`"), ("", "`default`")] {
            let (status, answer) = traces.ask(tenant, "GET", &path, Value::Null).await;
            assert_eq!(status, 404, "{path}");
            assert!(answer.contains(named), "{path}: {answer}");
            assert!(answer.contains("X-Scope-OrgID"), "{path}: {answer}");
        }
    }
    let path = format!("/api/traces?service={of_acme}");
    let (_, answer) = traces.ask("initech", "GET", &path, Value::Null).await;
    assert!(!answer.contains("acme"), "{answer}");
}
