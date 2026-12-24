// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-rdbms does not carry out yet say so.

use cave_core::not_there::testing::{all_say_not_there, ask};
use std::sync::Arc;

#[tokio::test]
async fn no_result_and_no_plan_is_made_up() {
    all_say_not_there(
        cave_rdbms::router(Arc::new(cave_rdbms::routes::RdbmsState::default())),
        "
        POST /api/rdbms/exec
        POST /api/rdbms/explain
        GET /api/rdbms/server/port
        ",
    )
    .await;
}

#[tokio::test]
async fn the_server_names_no_version_and_no_time_that_nobody_knows() {
    let router = cave_rdbms::router(Arc::new(cave_rdbms::routes::RdbmsState::default()));
    let (_, info) = ask(&router, "GET", "/api/rdbms/server/info").await;
    assert!(info.get("server_version").is_none(), "{info}");
    assert!(info.get("uptime").is_none(), "{info}");
    assert_eq!(info["databases"], 1);
}
