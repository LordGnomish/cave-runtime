// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-portal does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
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
