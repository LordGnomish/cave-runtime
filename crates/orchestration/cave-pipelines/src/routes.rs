// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! HTTP API routes for cave-pipelines.

use crate::{PipelinesState, models::*};
use axum::response::Response;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use cave_core::not_there::not_there;
use std::sync::Arc;
use uuid::Uuid;

pub fn create_router(state: Arc<PipelinesState>) -> Router {
    Router::new()
        // Pipeline CRUD
        .route("/api/pipelines", get(list_pipelines).post(create_pipeline))
        .route(
            "/api/pipelines/{id}",
            get(get_pipeline)
                .put(update_pipeline)
                .delete(delete_pipeline),
        )
        // PipelineRun
        .route("/api/pipelines/{id}/runs", post(start_pipeline_run))
        .route("/api/pipeline-runs", get(list_pipeline_runs))
        .route("/api/pipeline-runs/{run_id}", get(get_pipeline_run))
        .route(
            "/api/pipeline-runs/{run_id}/cancel",
            post(cancel_pipeline_run),
        )
        // TaskRun
        .route("/api/task-runs/{run_id}", get(get_task_run))
        .route("/api/task-runs/{run_id}/logs", get(get_task_run_logs))
        // Task CRUD
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{id}", get(get_task))
        // Catalog
        .route("/api/catalog/tasks", get(list_catalog))
        .route("/api/catalog/tasks/{name}", get(get_catalog_task))
        // Triggers
        .route("/api/triggers/webhook", post(handle_webhook))
        .route(
            "/api/triggers/cron",
            get(list_cron_triggers).post(create_cron_trigger),
        )
        .route(
            "/api/event-listeners",
            get(list_event_listeners).post(create_event_listener),
        )
        // Jenkins compat
        .route("/api/jenkins/import", post(import_jenkinsfile))
        // Build status
        .route("/api/build-status", post(post_build_status))
        // Health
        .route("/api/pipelines/health", get(health))
        .with_state(state)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "module": "cave-pipelines",
        "status": "ok",
        "upstream": ["Tekton Pipelines", "Jenkins"]
    }))
}

// ─── Pipeline CRUD ────────────────────────────────────────────────────────────

async fn list_pipelines(State(_state): State<Arc<PipelinesState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "pipelines": [], "total": 0 }))
}

async fn create_pipeline() -> Response {
    not_there("Pipelines are not kept yet.")
}

async fn get_pipeline(
    State(_state): State<Arc<PipelinesState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Pipeline>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("Pipeline {} not found", id) })),
    ))
}

async fn update_pipeline() -> Response {
    not_there("Pipelines are not kept yet.")
}

async fn delete_pipeline() -> Response {
    not_there("Pipelines are not kept yet.")
}

// ─── PipelineRun ─────────────────────────────────────────────────────────────

async fn start_pipeline_run() -> Response {
    not_there("Pipelines are not run yet.")
}

async fn list_pipeline_runs(State(_state): State<Arc<PipelinesState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "runs": [], "total": 0 }))
}

async fn get_pipeline_run(
    State(_state): State<Arc<PipelinesState>>,
    Path(run_id): Path<Uuid>,
) -> Result<Json<PipelineRun>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("PipelineRun {} not found", run_id) })),
    ))
}

async fn cancel_pipeline_run(
    State(state): State<Arc<PipelinesState>>,
    Path(run_id): Path<Uuid>,
) -> (StatusCode, Json<serde_json::Value>) {
    let runs = state.active_runs.read().await;
    match runs.get(&run_id) {
        Some(handle) => {
            let _ = handle.cancel_tx.try_send(());
            let body = serde_json::json!({ "status": "cancellation requested" });
            (StatusCode::ACCEPTED, Json(body))
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("PipelineRun {} does not run", run_id) })),
        ),
    }
}

// ─── TaskRun ─────────────────────────────────────────────────────────────────

async fn get_task_run(
    State(_state): State<Arc<PipelinesState>>,
    Path(run_id): Path<Uuid>,
) -> Result<Json<TaskRun>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("TaskRun {} not found", run_id) })),
    ))
}

async fn get_task_run_logs(
    State(_state): State<Arc<PipelinesState>>,
    Path(run_id): Path<Uuid>,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("TaskRun {} not found", run_id) })),
    )
}

// ─── Task CRUD ────────────────────────────────────────────────────────────────

async fn list_tasks(State(_state): State<Arc<PipelinesState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "tasks": [], "total": 0 }))
}

async fn create_task() -> Response {
    not_there("Tasks are not kept yet.")
}

async fn get_task(
    State(_state): State<Arc<PipelinesState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<Task>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("Task {} not found", id) })),
    ))
}

// ─── Catalog ─────────────────────────────────────────────────────────────────

async fn list_catalog(State(state): State<Arc<PipelinesState>>) -> Json<serde_json::Value> {
    let tasks: Vec<serde_json::Value> = state
        .catalog
        .list()
        .iter()
        .map(|e| {
            serde_json::json!({
                "name": e.name,
                "version": e.version,
                "description": e.description,
                "tags": e.tags,
            })
        })
        .collect();
    Json(serde_json::json!({ "tasks": tasks, "total": tasks.len() }))
}

async fn get_catalog_task(
    State(state): State<Arc<PipelinesState>>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    match state.catalog.get(&name) {
        Some(entry) => Ok(Json(serde_json::json!({
            "name": entry.name,
            "version": entry.version,
            "description": entry.description,
            "tags": entry.tags,
            "spec": entry.spec,
        }))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("Catalog task '{}' not found", name) })),
        )),
    }
}

// ─── Triggers ────────────────────────────────────────────────────────────────

async fn handle_webhook() -> Response {
    not_there("Nothing starts a pipeline by itself yet.")
}

async fn list_cron_triggers(State(_state): State<Arc<PipelinesState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "triggers": [] }))
}

async fn create_cron_trigger() -> Response {
    not_there("Nothing starts a pipeline by itself yet.")
}

async fn list_event_listeners(
    State(_state): State<Arc<PipelinesState>>,
) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "listeners": [] }))
}

async fn create_event_listener() -> Response {
    not_there("Nothing starts a pipeline by itself yet.")
}

// ─── Jenkins import ──────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct JenkinsfileImport {
    content: String,
    pipeline_name: Option<String>,
}

/// Gives the pipeline that the file describes. It is not kept: pipelines are
/// not yet.
async fn import_jenkinsfile(
    Json(req): Json<JenkinsfileImport>,
) -> (StatusCode, Json<serde_json::Value>) {
    match crate::jenkins::parse_jenkinsfile(&req.content) {
        Ok(file) if file.stages.is_empty() => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "no stage was found in the file" })),
        ),
        Ok(file) => {
            let pipeline = serde_json::json!({
                "kept": false,
                "message": "This is the converted file. Pipelines are not kept yet.",
                "name": req.pipeline_name,
                "spec": crate::jenkins::to_pipeline_spec(&file),
            });
            (StatusCode::OK, Json(pipeline))
        }
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": e.to_string() })),
        ),
    }
}

// ─── Build status ────────────────────────────────────────────────────────────

async fn post_build_status() -> Response {
    not_there("The state of a build is not passed on yet.")
}
