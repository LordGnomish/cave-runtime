// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-backup does not carry out yet say so.

use axum::http::StatusCode;
use cave_backup::{BackupState, router};
use cave_core::not_there::testing::{all_say_not_there, ask};
use std::sync::Arc;

#[tokio::test]
async fn what_the_backup_api_does_not_carry_out() {
    all_say_not_there(
        router(Arc::new(BackupState::default())),
        "
        POST /api/backup/backups
        POST /api/backup/backups/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/gc
        POST /api/backup/restores
        POST /api/backup/schedules
        POST /api/backup/fs-backup
        ",
    )
    .await;
}

#[tokio::test]
async fn no_place_for_backups_is_there_that_nobody_gave() {
    let router = router(Arc::new(BackupState::default()));
    let (status, places) = ask(&router, "GET", "/api/backup/storage-locations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(places, serde_json::json!([]));
}

#[tokio::test]
async fn the_server_does_not_say_that_it_can_make_backups() {
    let router = router(Arc::new(BackupState::default()));
    let (_, status) = ask(&router, "GET", "/api/backup/server/status").await;
    assert_eq!(status["phase"], "unavailable");
    assert_eq!(status["plugins"], serde_json::json!([]));
}
