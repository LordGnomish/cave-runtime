// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-rollouts does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
use std::sync::Arc;

#[tokio::test]
async fn what_the_rollouts_api_does_not_carry_out() {
    all_say_not_there(
        cave_rollouts::router(Arc::new(cave_rollouts::RolloutsState::default())),
        "
        POST /api/rollouts
        PUT /api/rollouts/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11
        DELETE /api/rollouts/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11
        POST /api/rollouts/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/action
        POST /api/rollouts/analysis/templates
        DELETE /api/rollouts/analysis/templates/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11
        ",
    )
    .await;
}
