// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-pam does not carry out yet say so.

use cave_core::not_there::testing::all_say_not_there;
use std::sync::Arc;

#[tokio::test]
async fn what_the_pam_api_does_not_keep() {
    all_say_not_there(
        cave_pam::router(Arc::new(cave_pam::State::default())),
        "
        POST /api/pam/requests
        POST /api/pam/requests/1/decide
        ",
    )
    .await;
}
