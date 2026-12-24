// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-dashboard does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
use std::sync::Arc;

#[tokio::test]
async fn permissions_of_a_folder_are_not_kept() {
    all_say_not_there(
        cave_dashboard::router(Arc::new(cave_dashboard::DashboardState::default())),
        "POST /api/folders/one/permissions",
    )
    .await;
}
