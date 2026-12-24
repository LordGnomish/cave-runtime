// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-dashboard does not carry out yet say so.

use cave_core::not_there::testing::{all_say_not_there, ask, send};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn permissions_are_not_there() {
    all_say_not_there(
        cave_dashboard::router(Arc::new(cave_dashboard::DashboardState::default())),
        "
        POST /api/folders/one/permissions
        POST /api/dashboards/id/1/permissions
        ",
    )
    .await;
}

#[tokio::test]
async fn alert_rules_keys_and_the_own_user_are_not_there() {
    all_say_not_there(
        cave_dashboard::router(Arc::new(cave_dashboard::DashboardState::default())),
        "
        POST /api/ruler/grafana/api/v1/rules/one/group
        POST /api/auth/keys
        GET /api/user
        ",
    )
    .await;
}

#[tokio::test]
async fn a_snapshot_that_is_kept_is_in_the_list() {
    let router = cave_dashboard::router(Arc::new(cave_dashboard::DashboardState::default()));
    let snapshot = json!({ "name": "monday", "dashboard": { "title": "shop" } });
    let (status, made) = send(&router, "POST", "/api/snapshots", snapshot).await;
    assert_eq!(status, 200, "{made}");
    let (_, list) = ask(&router, "GET", "/api/dashboard/snapshots").await;
    assert_eq!(list.as_array().map(Vec::len), Some(1), "{list}");
    assert_eq!(list[0]["key"], made["key"]);
    // Who has this key may delete it.
    assert!(list[0].get("deleteKey").is_none(), "{list}");
}
