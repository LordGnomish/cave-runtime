// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-flags does not carry out yet say so.

use axum::http::StatusCode;
use cave_core::not_there::testing::{all_say_not_there, ask, send};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn what_the_flags_api_does_not_keep() {
    all_say_not_there(
        cave_flags::router(Arc::new(cave_flags::FlagsState::default())),
        "
        POST /api/admin/projects
        PUT /api/admin/projects/team
        DELETE /api/admin/projects/team
        POST /api/admin/api-tokens
        DELETE /api/admin/api-tokens/one
        POST /api/admin/banners
        PUT /api/admin/banners/1
        DELETE /api/admin/banners/1
        POST /api/admin/projects/default/change-requests
        POST /api/admin/projects/default/change-requests/1/approve
        POST /api/admin/projects/default/change-requests/1/apply
        ",
    )
    .await;
}

#[tokio::test]
async fn projects_and_environments_that_are_not_there_are_not_found() {
    let router = cave_flags::router(Arc::new(cave_flags::FlagsState::default()));
    for (path, expected) in [
        ("/api/admin/projects/team", StatusCode::NOT_FOUND),
        ("/api/admin/projects/default", StatusCode::OK),
        ("/api/admin/environments/elsewhere", StatusCode::NOT_FOUND),
        ("/api/admin/environments/staging", StatusCode::OK),
    ] {
        assert_eq!(ask(&router, "GET", path).await.0, expected, "{path}");
    }
    // Nothing measures the health of a project, and nobody has members.
    let (_, project) = ask(&router, "GET", "/api/admin/projects/default").await;
    assert!(project.get("health").is_none(), "{project}");
    assert!(project.get("members").is_none(), "{project}");
}

/// Not 501: after that the SDK for Node.js sends nothing any more until its
/// program starts again, and does not say so. After 404 it waits longer.
#[tokio::test]
async fn an_sdk_is_told_that_nothing_takes_its_figures_so_that_it_asks_again() {
    let router = cave_flags::router(Arc::new(cave_flags::FlagsState::default()));
    for path in ["/api/client/metrics", "/api/client/register"] {
        let (status, body) = ask(&router, "POST", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(
            body["message"].as_str().unwrap().contains("not kept"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_strategy_that_is_changed_is_the_one_that_decides() {
    let router = cave_flags::router(Arc::new(cave_flags::FlagsState::default()));
    let flag = "/api/admin/features/new-shop";
    let for_user = |user: &str| json!({ "name": "userWithId", "parameters": { "userIds": user } });
    send(
        &router,
        "POST",
        "/api/admin/features",
        json!({ "name": "new-shop" }),
    )
    .await;
    ask(
        &router,
        "POST",
        &format!("{flag}/environments/production/on"),
    )
    .await;
    let strategies = format!("{flag}/environments/production/strategies");
    let (_, made) = send(&router, "POST", &strategies, for_user("ann")).await;
    let id = made["id"].as_str().expect("an id");

    let is_on = async |user: &str| {
        let path = format!("/api/frontend/features/new-shop?userId={user}&environment=production");
        ask(&router, "GET", &path).await.1["enabled"].clone()
    };
    assert_eq!(
        (is_on("ann").await, is_on("ben").await),
        (true.into(), false.into())
    );
    let one = format!("{strategies}/{id}");
    assert_eq!(
        send(&router, "PUT", &one, for_user("ben")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        (is_on("ann").await, is_on("ben").await),
        (false.into(), true.into())
    );
}
