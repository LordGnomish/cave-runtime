// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-portal does not carry out yet say so.

use cave_core::not_there::testing::{all_say_not_there, ask};
use std::sync::Arc;

#[tokio::test]
async fn a_project_is_not_made() {
    all_say_not_there(
        cave_portal::routes::create_router(Arc::new(cave_portal::State::default())),
        "
        POST /api/portal/scaffold
        ",
    )
    .await;
}

#[tokio::test]
async fn what_only_said_ok_says_what_it_is() {
    all_say_not_there(
        cave_portal::router(Arc::new(cave_portal::State::default())),
        "
        GET /api/portal/dashboard
        GET /api/portal/nav
        GET /api/portal/modules
        GET /api/portal/search
        GET /api/portal/notifications
        ",
    )
    .await;
}

#[tokio::test]
async fn the_health_of_all_is_what_the_server_tells_the_portal() {
    let state = Arc::new(cave_portal::State::default());
    let router = cave_portal::router(Arc::clone(&state));
    let (_, told) = ask(&router, "GET", "/api/portal/health/all").await;
    assert_eq!(told, serde_json::json!({ "modules": {} }));

    let served = serde_json::json!({ "etcd": { "status": "served" } });
    *state.served.write().await = served.as_object().unwrap().clone();
    let (_, told) = ask(&router, "GET", "/api/portal/health/all").await;
    assert_eq!(told["modules"], served);
}
