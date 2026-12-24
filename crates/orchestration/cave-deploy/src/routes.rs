// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! HTTP API routes for cave-deploy.

use crate::{DeployState, appset::ApplicationSet, models::*, rbac::AppProject};
use axum::response::Response;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use cave_core::not_there::not_there;
use std::sync::Arc;

pub fn create_router(state: Arc<DeployState>) -> Router {
    Router::new()
        // Application CRUD
        .route(
            "/api/deploy/apps",
            get(list_applications).post(create_application),
        )
        .route(
            "/api/deploy/apps/{name}",
            get(get_application)
                .put(update_application)
                .delete(delete_application),
        )
        // Sync operations
        .route("/api/deploy/apps/{name}/sync", post(sync_application))
        .route("/api/deploy/apps/{name}/refresh", post(refresh_application))
        .route(
            "/api/deploy/apps/{name}/rollback",
            post(rollback_application),
        )
        .route("/api/deploy/apps/{name}/diff", get(diff_application))
        .route("/api/deploy/apps/{name}/history", get(get_revision_history))
        // ApplicationSet
        .route("/api/deploy/appsets", get(list_appsets).post(create_appset))
        .route(
            "/api/deploy/appsets/{name}",
            get(get_appset).delete(delete_appset),
        )
        // Projects
        .route(
            "/api/deploy/projects",
            get(list_projects).post(create_project),
        )
        .route(
            "/api/deploy/projects/{name}",
            get(get_project).put(update_project).delete(delete_project),
        )
        // Repository credentials
        .route("/api/deploy/repos", get(list_repos).post(add_repo))
        .route("/api/deploy/repos/{id}", delete(remove_repo))
        // Notifications
        .route(
            "/api/deploy/notifications",
            get(list_notifications).post(create_notification),
        )
        // SSO
        .route(
            "/api/deploy/sso/config",
            get(get_sso_config).put(update_sso_config),
        )
        // Webhook
        .route("/api/deploy/webhook", post(handle_webhook))
        // Health
        .route("/api/deploy/health", get(health))
        .with_state(state)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "module": "cave-deploy",
        "status": "ok",
        "upstream": ["ArgoCD", "Flux"]
    }))
}

// ─── Application CRUD ────────────────────────────────────────────────────────

async fn list_applications(State(_state): State<Arc<DeployState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "items": [], "total": 0 }))
}

async fn create_application() -> Response {
    not_there("Applications are not kept yet.")
}

async fn get_application(
    State(_state): State<Arc<DeployState>>,
    Path(name): Path<String>,
) -> Result<Json<Application>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("Application '{}' not found", name) })),
    ))
}

async fn update_application() -> Response {
    not_there("Applications are not kept yet.")
}

async fn delete_application() -> Response {
    not_there("Applications are not kept yet.")
}

// ─── Sync operations ─────────────────────────────────────────────────────────

async fn sync_application() -> Response {
    not_there("Nothing brings an application to a cluster yet.")
}

async fn refresh_application() -> Response {
    not_there("Nothing reads a repository of Git yet.")
}

async fn rollback_application() -> Response {
    not_there("Nothing brings an application to a cluster yet.")
}

async fn diff_application() -> Response {
    not_there("Applications are not compared with a cluster yet.")
}

async fn get_revision_history() -> Response {
    not_there("Nothing brings an application to a cluster yet, so there is no history.")
}

// ─── ApplicationSet ───────────────────────────────────────────────────────────

async fn list_appsets(State(_state): State<Arc<DeployState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "items": [], "total": 0 }))
}

async fn create_appset() -> Response {
    not_there("Sets of applications are not kept yet.")
}

async fn get_appset(
    State(_state): State<Arc<DeployState>>,
    Path(name): Path<String>,
) -> Result<Json<ApplicationSet>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("AppSet '{}' not found", name) })),
    ))
}

async fn delete_appset() -> Response {
    not_there("Sets of applications are not kept yet.")
}

// ─── Projects ────────────────────────────────────────────────────────────────

async fn list_projects(State(_state): State<Arc<DeployState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "items": [] }))
}

async fn create_project() -> Response {
    not_there("Projects are not there yet.")
}

async fn get_project(
    State(_state): State<Arc<DeployState>>,
    Path(name): Path<String>,
) -> Result<Json<AppProject>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("Project '{}' not found", name) })),
    ))
}

async fn update_project() -> Response {
    not_there("Projects are not there yet.")
}

async fn delete_project() -> Response {
    not_there("Projects are not there yet.")
}

// ─── Repository credentials ──────────────────────────────────────────────────

async fn list_repos(State(_state): State<Arc<DeployState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "repos": [] }))
}

async fn add_repo() -> Response {
    not_there("Repositories and their credentials are not kept yet.")
}

async fn remove_repo() -> Response {
    not_there("Repositories and their credentials are not kept yet.")
}

// ─── Notifications ────────────────────────────────────────────────────────────

async fn list_notifications(State(_state): State<Arc<DeployState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "notifications": [] }))
}

async fn create_notification() -> Response {
    not_there("Notifications are not kept yet, and nobody is told of anything.")
}

// ─── SSO ─────────────────────────────────────────────────────────────────────

async fn get_sso_config(State(_state): State<Arc<DeployState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "configured": false }))
}

async fn update_sso_config() -> Response {
    not_there("Sign-in for this module cannot be set yet.")
}

// ─── Webhook ─────────────────────────────────────────────────────────────────

async fn handle_webhook() -> Response {
    not_there("Nothing reads a repository of Git yet.")
}
