// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-gateway does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
use std::sync::Arc;

#[tokio::test]
async fn nobody_calls_a_target_healthy_by_hand() {
    all_say_not_there(
        cave_gateway::admin_router(Arc::new(cave_gateway::GatewayState::default())),
        "
        PUT /admin/v1/upstreams/shop/targets/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/healthy
        PUT /admin/v1/upstreams/shop/targets/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/unhealthy
        ",
    )
    .await;
}
