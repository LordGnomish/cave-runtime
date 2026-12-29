// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a project of the registry has, and how much that can be.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use cave_artifacts::harbor::storage::{RegistryStorage, compute_digest};
use cave_artifacts::harbor::{RegistryState, router};
use std::sync::Arc;
use tower::ServiceExt;

/// A registry in which a project has at most ten bytes.
fn small() -> Router {
    let storage = RegistryStorage::new(std::env::temp_dir(), 1 << 20).with_project(10);
    router(Arc::new(RegistryState::with_storage(storage)))
}

async fn ask(app: &Router, method: &str, path: &str, body: &'static str) -> (u16, String, String) {
    let request = Request::builder().method(method).uri(path);
    let request = request.header(header::CONTENT_TYPE, "application/json");
    let answer = app.clone().oneshot(request.body(Body::from(body)).unwrap());
    let answer = answer.await.unwrap();
    let place = answer.headers().get(header::LOCATION);
    let place = place.map_or("", |p| p.to_str().unwrap()).to_owned();
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned(), place)
}

async fn push(app: &Router, repository: &str, layer: &'static str) -> (u16, String) {
    let begin = format!("/v2/{repository}/blobs/uploads/");
    let (_, _, place) = ask(app, "POST", &begin, "").await;
    let end = format!("{place}?digest={}", compute_digest(layer.as_bytes()));
    let (status, answer, _) = ask(app, "PUT", &end, layer).await;
    (status, answer)
}

#[tokio::test]
async fn all_layers_of_a_project_have_a_limit_together() {
    let app = small();
    assert_eq!(push(&app, "shop/one", "123456").await.0, 201);
    let (status, answer) = push(&app, "shop/two", "abcdef").await;
    assert_eq!(status, 403, "{answer}");
    assert!(answer.contains("DENIED"), "{answer}");
    // It is not there, and the project has room for what is shorter.
    let path = format!("/v2/shop/two/blobs/{}", compute_digest(b"abcdef"));
    assert_eq!(ask(&app, "HEAD", &path, "").await.0, 404);
    assert_eq!(push(&app, "shop/two", "abcd").await.0, 201);
    // Another project has its own.
    assert_eq!(push(&app, "blog/one", "abcdef").await.0, 201);
}

#[tokio::test]
async fn a_layer_counts_once_in_its_project_and_not_after_it_is_gone() {
    let app = small();
    assert_eq!(push(&app, "shop/one", "123456").await.0, 201);
    assert_eq!(push(&app, "shop/two", "123456").await.0, 201);
    assert_eq!(push(&app, "shop/one", "123456").await.0, 201);
    let digest = compute_digest(b"123456");
    for repository in ["shop/one", "shop/two"] {
        assert_eq!(push(&app, "shop/three", "abcdef").await.0, 403);
        let path = format!("/v2/{repository}/blobs/{digest}");
        assert_eq!(ask(&app, "DELETE", &path, "").await.0, 202);
    }
    assert_eq!(push(&app, "shop/three", "abcdef").await.0, 201);
}

#[tokio::test]
async fn a_layer_from_another_project_counts_too() {
    let app = small();
    assert_eq!(push(&app, "blog/one", "abcdef").await.0, 201);
    let digest = compute_digest(b"abcdef");
    let mount = |to: &str| format!("/v2/{to}/blobs/uploads/?mount={digest}&from=blog/one");
    assert_eq!(ask(&app, "POST", &mount("shop/one"), "").await.0, 201);
    assert_eq!(push(&app, "news/one", "123456").await.0, 201);
    // No room: the client is told to send it, and then hears why not.
    assert_eq!(ask(&app, "POST", &mount("news/two"), "").await.0, 202);
    assert_eq!(push(&app, "news/two", "abcdef").await.0, 403);
}

#[tokio::test]
async fn a_project_that_is_not_there_has_no_lists() {
    let app = small();
    let project = r#"{"project_name":"shop"}"#;
    let made = ask(&app, "POST", "/api/v2.0/projects", project).await;
    assert_eq!(made.0, 201, "{}", made.1);
    // One that has only been pushed to is there as well.
    assert_eq!(push(&app, "blog/one", "abc").await.0, 201);
    let manifest = "/v2/blog/one/manifests/latest";
    assert_eq!(ask(&app, "PUT", manifest, "{}").await.0, 201);
    for list in [
        "repositories",
        "robots",
        "immutabletagrules",
        "webhook/policies",
        "webhook/lasttrigger",
        "preheat/policies",
    ] {
        for (name, expected) in [("shop", 200), ("blog", 200), ("nowhere", 404)] {
            let path = format!("/api/v2.0/projects/{name}/{list}");
            let (status, answer, _) = ask(&app, "GET", &path, "").await;
            assert_eq!(status, expected, "{path}: {answer}");
        }
    }
}
