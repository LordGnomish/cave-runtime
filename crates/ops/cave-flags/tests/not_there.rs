// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-flags does not carry out yet say so.

use axum::http::StatusCode;
use cave_core::not_there::testing::{all_say_not_there, ask};
use std::sync::Arc;

#[tokio::test]
async fn what_the_flags_api_does_not_keep() {
    all_say_not_there(
        cave_flags::router(Arc::new(cave_flags::FlagsState::default())),
        "
        POST /api/client/metrics
        POST /api/client/register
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
