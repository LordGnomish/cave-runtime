// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! REST API for the rollouts module.
//!
//! Implements Argo Rollouts + Flagger-compatible endpoints for creating,
//! querying, and controlling progressive delivery rollouts.

use axum::response::Response;
use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
};
use cave_core::not_there::not_there;
use std::sync::Arc;
use uuid::Uuid;

use crate::{RolloutsState, models::*};

// ── Router ────────────────────────────────────────────────────────────────────

pub fn create_router(state: Arc<RolloutsState>) -> Router {
    Router::new()
        // Health
        .route("/api/rollouts/health", get(health))
        // Rollouts CRUD
        .route("/api/rollouts", get(list_rollouts).post(create_rollout))
        .route(
            "/api/rollouts/{rollout_id}",
            get(get_rollout).put(update_rollout).delete(delete_rollout),
        )
        .route("/api/rollouts/{rollout_id}/status", get(rollout_status))
        .route("/api/rollouts/{rollout_id}/action", post(rollout_action))
        // Analysis templates
        .route(
            "/api/rollouts/analysis/templates",
            get(list_analysis_templates).post(create_analysis_template),
        )
        .route(
            "/api/rollouts/analysis/templates/{template_id}",
            get(get_analysis_template).delete(delete_analysis_template),
        )
        // Analysis runs
        .route(
            "/api/rollouts/{rollout_id}/analysis/runs",
            get(list_analysis_runs),
        )
        .route(
            "/api/rollouts/{rollout_id}/analysis/runs/{run_id}",
            get(get_analysis_run),
        )
        .with_state(state)
}

// ── Health ────────────────────────────────────────────────────────────────────

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "module": "cave-rollouts",
        "status": "ok",
        "upstream": ["flagger", "argo-rollouts"],
        "upstream_tracked_versions": {
            "flagger": "1.x",
            "argo-rollouts": "1.x"
        }
    }))
}

// ── Rollouts ──────────────────────────────────────────────────────────────────

async fn list_rollouts(
    State(_state): State<Arc<RolloutsState>>,
    Query(q): Query<PaginationQuery>,
) -> Json<Vec<Rollout>> {
    let _ = q;
    // TODO: query DB
    Json(vec![])
}

async fn create_rollout() -> Response {
    not_there("Rollouts are not kept yet, and nothing moves traffic.")
}

async fn get_rollout(
    State(_state): State<Arc<RolloutsState>>,
    Path(rollout_id): Path<Uuid>,
) -> impl IntoResponse {
    let _ = rollout_id;
    StatusCode::NOT_FOUND
}

async fn update_rollout() -> Response {
    not_there("Rollouts are not kept yet, and nothing moves traffic.")
}

async fn delete_rollout() -> Response {
    not_there("Rollouts are not kept yet, and nothing moves traffic.")
}

async fn rollout_status(
    State(_state): State<Arc<RolloutsState>>,
    Path(rollout_id): Path<Uuid>,
) -> impl IntoResponse {
    let _ = rollout_id;
    StatusCode::NOT_FOUND
}

/// POST /api/rollouts/{id}/action — promote, abort, pause, resume, retry
async fn rollout_action() -> Response {
    not_there("Rollouts are not kept yet, and nothing moves traffic.")
}

// ── Analysis Templates ────────────────────────────────────────────────────────

async fn list_analysis_templates(
    State(_state): State<Arc<RolloutsState>>,
    Query(_q): Query<PaginationQuery>,
) -> Json<Vec<AnalysisTemplate>> {
    Json(vec![])
}

async fn create_analysis_template() -> Response {
    not_there("Templates for the analysis of a rollout are not kept yet.")
}

async fn get_analysis_template(
    State(_state): State<Arc<RolloutsState>>,
    Path(template_id): Path<Uuid>,
) -> impl IntoResponse {
    let _ = template_id;
    StatusCode::NOT_FOUND
}

async fn delete_analysis_template() -> Response {
    not_there("Templates for the analysis of a rollout are not kept yet.")
}

// ── Analysis Runs ─────────────────────────────────────────────────────────────

async fn list_analysis_runs(
    State(_state): State<Arc<RolloutsState>>,
    Path(rollout_id): Path<Uuid>,
) -> Json<Vec<AnalysisRun>> {
    let _ = rollout_id;
    Json(vec![])
}

async fn get_analysis_run(
    State(_state): State<Arc<RolloutsState>>,
    Path((_rollout_id, _run_id)): Path<(Uuid, Uuid)>,
) -> impl IntoResponse {
    StatusCode::NOT_FOUND
}
