// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-pipelines does not carry out yet say so.

use axum::http::StatusCode;
use cave_core::not_there::testing::{all_say_not_there, ask, send};
use std::sync::Arc;

#[tokio::test]
async fn what_the_pipelines_api_does_not_carry_out() {
    all_say_not_there(
        cave_pipelines::router(Arc::new(cave_pipelines::State::default())),
        "
        POST /api/pipelines
        PUT /api/pipelines/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11
        DELETE /api/pipelines/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11
        POST /api/pipelines/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/runs
        POST /api/tasks
        POST /api/triggers/webhook
        POST /api/triggers/cron
        POST /api/event-listeners
        POST /api/build-status
        ",
    )
    .await;
}

#[tokio::test]
async fn a_run_that_nobody_knows_has_no_logs_and_is_not_cancelled() {
    let router = cave_pipelines::router(Arc::new(cave_pipelines::State::default()));
    for (method, path) in [
        (
            "GET",
            "/api/task-runs/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/logs",
        ),
        (
            "POST",
            "/api/pipeline-runs/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/cancel",
        ),
    ] {
        assert_eq!(
            ask(&router, method, path).await.0,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_jenkinsfile_is_converted_and_not_kept() {
    let router = cave_pipelines::router(Arc::new(cave_pipelines::State::default()));
    let file = "pipeline {
        agent any
        stages {
            stage('Build') {
                steps {
                    sh 'make'
                }
            }
        }
    }";
    let body = serde_json::json!({ "content": file, "pipeline_name": "shop" });
    let (status, told) = send(&router, "POST", "/api/jenkins/import", body).await;
    assert_eq!(status, StatusCode::OK, "{told}");
    assert_eq!(told["kept"], false);
    assert_eq!(told["name"], "shop");
    assert_eq!(
        told["spec"]["tasks"].as_array().map(Vec::len),
        Some(1),
        "{told}"
    );

    // One in which no stage is found has nothing to give.
    let body = serde_json::json!({ "content": "pipeline { agent any }" });
    let (status, told) = send(&router, "POST", "/api/jenkins/import", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{told}");
}
