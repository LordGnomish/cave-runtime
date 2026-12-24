// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-deploy does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
use std::sync::Arc;

#[tokio::test]
async fn what_the_deploy_api_does_not_carry_out() {
    all_say_not_there(
        cave_deploy::router(Arc::new(cave_deploy::DeployState::default())),
        "
        POST /api/deploy/apps
        PUT /api/deploy/apps/shop
        DELETE /api/deploy/apps/shop
        POST /api/deploy/apps/shop/sync
        POST /api/deploy/apps/shop/refresh
        POST /api/deploy/apps/shop/rollback
        GET /api/deploy/apps/shop/diff
        GET /api/deploy/apps/shop/history
        POST /api/deploy/appsets
        DELETE /api/deploy/appsets/shops
        POST /api/deploy/projects
        PUT /api/deploy/projects/team
        DELETE /api/deploy/projects/team
        POST /api/deploy/repos
        DELETE /api/deploy/repos/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11
        POST /api/deploy/notifications
        PUT /api/deploy/sso/config
        POST /api/deploy/webhook
        ",
    )
    .await;
}
