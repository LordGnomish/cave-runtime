// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A secret of an application or a subscription is in the answer that makes it,
//! and in no other.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use cave_gateway::{GatewayState, gravitee_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const HERE: &str = "/api/gateway/gravitee";

async fn ask(app: &Router, method: &str, path: &str, body: Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(format!("{HERE}/{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    assert!(answer.status().is_success(), "{method} {path}");
    let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
    serde_json::from_slice(&body.unwrap()).unwrap()
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name]
        .as_str()
        .unwrap_or_else(|| panic!("{name}: {value}"))
}

/// The plan of a published API whose subscribers have a key.
async fn plan(app: &Router, is_automatic: bool) -> String {
    let api = json!({
        "name": "api", "version": "1", "context_path": "/api",
        "upstream_url": "http://service.example.com",
    });
    let api = ask(app, "POST", "apis", api).await;
    let plans = format!("apis/{}/plans", text(&api, "id"));
    let plan = json!({"name": "plan", "security": "api_key", "validation_auto": is_automatic});
    let plan = ask(app, "POST", &plans, plan).await;
    let id = text(&plan, "id").to_owned();
    ask(app, "POST", &format!("plans/{id}/_publish"), json!({})).await;
    id
}

#[tokio::test]
async fn a_secret_is_shown_when_it_is_made() {
    let app = gravitee_router(GatewayState::new());
    let new = json!({"name": "app", "owner_email": "app@example.com", "kind": "web_app"});
    let made = ask(&app, "POST", "applications", new).await;
    let id = text(&made, "id");
    let secret = text(&made, "client_secret");
    let subscriptions = format!("applications/{id}/subscriptions");

    // One gets its key at once, the other when it is accepted.
    let at_once = json!({"plan_id": plan(&app, true).await});
    let at_once = ask(&app, "POST", &subscriptions, at_once).await;
    let later = json!({"plan_id": plan(&app, false).await});
    let later = ask(&app, "POST", &subscriptions, later).await;
    assert_eq!(later["api_key"], Value::Null);
    let accept = format!("subscriptions/{}/_accept", text(&later, "id"));
    let accepted = ask(&app, "POST", &accept, json!({})).await;
    let secrets = [
        secret,
        text(&at_once, "api_key"),
        text(&accepted, "api_key"),
    ];

    let one = format!("subscriptions/{}", text(&later, "id"));
    for (method, path) in [
        ("GET", "applications".to_owned()),
        ("GET", format!("applications/{id}")),
        ("GET", subscriptions.clone()),
        ("GET", "subscriptions".to_owned()),
        ("GET", one.clone()),
        ("POST", format!("{one}/_pause")),
        ("POST", format!("{one}/_resume")),
        (
            "PUT",
            format!("subscriptions/{}/_close", text(&at_once, "id")),
        ),
    ] {
        let answer = ask(&app, method, &path, json!({})).await.to_string();
        assert!(answer.contains(id), "{method} {path}: {answer}");
        for secret in secrets {
            assert!(!answer.contains(secret), "{method} {path}: {answer}");
        }
    }
}
