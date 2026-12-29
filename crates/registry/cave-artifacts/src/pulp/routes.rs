// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Ported in part from pulp/pulpcore, GPL-2.0-or-later: Copyright © 2014 Pulp Project developers
// Source: pulp/pulpcore@0f991c2fa2bf6c8635e8a2de064ef04dacbbcf4f pulpcore/app/viewsets/repository.py
//! HTTP API routes for cave-artifacts — Pulp v3 REST API.

use crate::pulp::{
    ArtifactsState, models::*, rbac::builtin_roles, signing::SigningService, upload::Upload,
};
use axum::response::{IntoResponse, Response};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use std::sync::Arc;
use uuid::Uuid;

pub fn create_router(state: Arc<ArtifactsState>) -> Router {
    Router::new()
        // Repositories
        .route(
            "/pulp/api/v3/repositories/",
            get(list_repositories).post(create_repo),
        )
        .route(
            "/pulp/api/v3/repositories/{pulp_id}/",
            get(get_repo).patch(update_repo).delete(delete_repo),
        )
        .route("/pulp/api/v3/repositories/{pulp_id}/sync/", post(sync_repo))
        .route(
            "/pulp/api/v3/repositories/{pulp_id}/modify/",
            post(modify_repo),
        )
        // Repository versions
        .route(
            "/pulp/api/v3/repositories/{pulp_id}/versions/",
            get(list_versions),
        )
        .route(
            "/pulp/api/v3/repositories/{pulp_id}/versions/{number}/",
            get(get_version).delete(delete_version),
        )
        .route(
            "/pulp/api/v3/repositories/{pulp_id}/versions/{number}/repair/",
            post(repair_version),
        )
        // Remotes
        .route(
            "/pulp/api/v3/remotes/",
            get(list_remotes).post(create_remote),
        )
        .route(
            "/pulp/api/v3/remotes/{pulp_id}/",
            get(get_remote).patch(update_remote).delete(delete_remote),
        )
        // Publications
        .route(
            "/pulp/api/v3/publications/",
            get(list_publications).post(create_publication),
        )
        .route("/pulp/api/v3/publications/{pulp_id}/", get(get_publication))
        // Distributions
        .route(
            "/pulp/api/v3/distributions/",
            get(list_distributions).post(create_distribution),
        )
        .route(
            "/pulp/api/v3/distributions/{pulp_id}/",
            get(get_distribution)
                .patch(update_distribution)
                .delete(delete_distribution),
        )
        // Content guards
        .route(
            "/pulp/api/v3/contentguards/",
            get(list_content_guards).post(create_content_guard),
        )
        // Content
        .route("/pulp/api/v3/content/", get(list_content))
        .route(
            "/pulp/api/v3/artifacts/",
            get(list_artifacts).post(create_artifact),
        )
        .route("/pulp/api/v3/artifacts/{pulp_id}/", get(get_artifact))
        // Uploads
        .route(
            "/pulp/api/v3/uploads/",
            get(list_uploads).post(create_upload),
        )
        .route(
            "/pulp/api/v3/uploads/{pulp_id}/",
            get(get_upload).delete(abort_upload),
        )
        .route(
            "/pulp/api/v3/uploads/{pulp_id}/commit/",
            post(commit_upload),
        )
        // Tasks
        .route("/pulp/api/v3/tasks/", get(list_tasks))
        .route("/pulp/api/v3/tasks/{pulp_id}/", get(get_task))
        .route("/pulp/api/v3/tasks/{pulp_id}/cancel/", post(cancel_task))
        // Task groups
        .route("/pulp/api/v3/task-groups/", get(list_task_groups))
        // Signing services
        .route(
            "/pulp/api/v3/signing-services/",
            get(list_signing_services).post(create_signing_service),
        )
        // RBAC roles
        .route("/pulp/api/v3/roles/", get(list_roles).post(create_role))
        .route("/pulp/api/v3/roles/{pulp_id}/", get(get_role))
        // Import/Export
        .route(
            "/pulp/api/v3/exporters/core/pulp/",
            get(list_exporters).post(create_exporter),
        )
        .route(
            "/pulp/api/v3/exporters/core/pulp/{pulp_id}/exports/",
            post(create_export),
        )
        .route(
            "/pulp/api/v3/importers/core/pulp/",
            get(list_importers).post(create_importer),
        )
        .route(
            "/pulp/api/v3/importers/core/pulp/{pulp_id}/imports/",
            post(create_import),
        )
        // Repair (global)
        .route("/pulp/api/v3/repair/", post(global_repair))
        // Status
        .route("/pulp/api/v3/status/", get(status))
        .with_state(state)
}

/// 501, with the sentence where the clients of Pulp look for one.
fn refuse(sentence: &str) -> Response {
    let body = serde_json::json!({ "detail": sentence });
    (StatusCode::NOT_IMPLEMENTED, Json(body)).into_response()
}

// ─── Status ──────────────────────────────────────────────────────────────────

async fn status() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "module": "cave-artifacts",
        "status": "ok",
        "upstream": "Pulp v3",
        "versions": {
            "platform": "3.x",
            "pulpcore": "3.49"
        },
        "online_workers": [],
        "online_content_apps": [],
        "database_connection": { "connected": false },
        "redis_connection": { "connected": false }
    }))
}

// ─── Repositories ─────────────────────────────────────────────────────────────

#[derive(serde::Deserialize, Default)]
struct ListQuery {
    name: Option<String>,
    name__in: Option<String>,
    offset: Option<u64>,
    limit: Option<u64>,
}

async fn list_repositories(
    State(_state): State<Arc<ArtifactsState>>,
    Query(_q): Query<ListQuery>,
) -> Json<PaginatedResponse<Repository>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_repo() -> Response {
    refuse("Repositories are not kept yet.")
}

async fn get_repo(
    State(_state): State<Arc<ArtifactsState>>,
    Path(pulp_id): Path<Uuid>,
) -> Result<Json<Repository>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(
            serde_json::json!({ "detail": format!("No Repository matches the given query. pulp_id={}", pulp_id) }),
        ),
    ))
}

async fn update_repo() -> Response {
    refuse("Repositories are not kept yet.")
}

async fn delete_repo() -> Response {
    refuse("Repositories are not kept yet.")
}

async fn sync_repo() -> Response {
    refuse("Nothing is fetched from a remote yet.")
}

async fn modify_repo() -> Response {
    refuse("Repositories are not kept yet.")
}

// ─── Repository versions ──────────────────────────────────────────────────────

async fn list_versions(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Json<PaginatedResponse<RepositoryVersion>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn get_version(
    State(_state): State<Arc<ArtifactsState>>,
    Path((_pulp_id, _number)): Path<(Uuid, u64)>,
) -> Result<Json<RepositoryVersion>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

async fn delete_version() -> Response {
    refuse("Repositories are not kept yet.")
}

async fn repair_version() -> Response {
    refuse("Nothing is repaired yet.")
}

// ─── Remotes ─────────────────────────────────────────────────────────────────

async fn list_remotes(
    State(_state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<Remote>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_remote() -> Response {
    refuse("Remotes are not kept yet.")
}

async fn get_remote(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Result<Json<Remote>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

async fn update_remote() -> Response {
    refuse("Remotes are not kept yet.")
}

async fn delete_remote() -> Response {
    refuse("Remotes are not kept yet.")
}

// ─── Publications ────────────────────────────────────────────────────────────

async fn list_publications(
    State(_state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<Publication>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_publication() -> Response {
    refuse("Nothing is published yet.")
}

async fn get_publication(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Result<Json<Publication>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

// ─── Distributions ────────────────────────────────────────────────────────────

async fn list_distributions(
    State(_state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<Distribution>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_distribution() -> Response {
    refuse("Distributions are not kept yet.")
}

async fn get_distribution(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Result<Json<Distribution>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

async fn update_distribution() -> Response {
    refuse("Distributions are not kept yet.")
}

async fn delete_distribution() -> Response {
    refuse("Distributions are not kept yet.")
}

// ─── Content guards ───────────────────────────────────────────────────────────

async fn list_content_guards(
    State(_state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<ContentGuard>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_content_guard() -> Response {
    refuse("Content guards are not there yet.")
}

// ─── Content ─────────────────────────────────────────────────────────────────

async fn list_content(State(_state): State<Arc<ArtifactsState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "count": 0, "results": [] }))
}

// ─── Artifacts ───────────────────────────────────────────────────────────────

async fn list_artifacts(
    State(_state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<Artifact>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_artifact() -> Response {
    refuse("Artifacts are not kept yet.")
}

async fn get_artifact(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Result<Json<Artifact>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

// ─── Uploads ─────────────────────────────────────────────────────────────────

async fn list_uploads(State(_state): State<Arc<ArtifactsState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "count": 0, "results": [] }))
}

async fn create_upload() -> Response {
    refuse("Uploads are not kept yet.")
}

async fn get_upload(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Result<Json<Upload>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

async fn abort_upload() -> Response {
    refuse("Uploads are not kept yet.")
}

async fn commit_upload() -> Response {
    refuse("Uploads are not kept yet.")
}

// ─── Tasks ───────────────────────────────────────────────────────────────────

async fn list_tasks(
    State(state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<crate::pulp::tasks::Task>> {
    let tasks = state.task_queue.list();
    Json(PaginatedResponse::of(tasks))
}

async fn get_task(
    State(state): State<Arc<ArtifactsState>>,
    Path(pulp_id): Path<Uuid>,
) -> Result<Json<crate::pulp::tasks::Task>, (StatusCode, Json<serde_json::Value>)> {
    match state.task_queue.get(&pulp_id) {
        Some(t) => Ok(Json(t)),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "detail": "Not found" })),
        )),
    }
}

async fn cancel_task(
    State(state): State<Arc<ArtifactsState>>,
    Path(pulp_id): Path<Uuid>,
) -> Response {
    if state.task_queue.cancel(&pulp_id) {
        return Json(serde_json::json!({ "status": "canceled" })).into_response();
    }
    let (status, detail) = match state.task_queue.get(&pulp_id) {
        Some(_) => (StatusCode::CONFLICT, "The task has already ended."),
        None => (StatusCode::NOT_FOUND, "Not found"),
    };
    (status, Json(serde_json::json!({ "detail": detail }))).into_response()
}

async fn list_task_groups(State(_state): State<Arc<ArtifactsState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "count": 0, "results": [] }))
}

// ─── Signing services ─────────────────────────────────────────────────────────

async fn list_signing_services(
    State(_state): State<Arc<ArtifactsState>>,
) -> Json<PaginatedResponse<SigningService>> {
    Json(PaginatedResponse::of(vec![]))
}

async fn create_signing_service() -> Response {
    refuse("Signing services are not there yet.")
}

// ─── RBAC roles ──────────────────────────────────────────────────────────────

async fn list_roles(State(_state): State<Arc<ArtifactsState>>) -> Json<serde_json::Value> {
    let roles: Vec<serde_json::Value> = builtin_roles()
        .iter()
        .map(|r| {
            serde_json::json!({
                "name": r.name,
                "description": r.description,
                "permissions": r.permissions,
                "locked": r.locked,
            })
        })
        .collect();
    Json(serde_json::json!({ "count": roles.len(), "results": roles }))
}

async fn create_role() -> Response {
    refuse("Roles of your own are not there yet.")
}

async fn get_role(
    State(_state): State<Arc<ArtifactsState>>,
    Path(_pulp_id): Path<Uuid>,
) -> Result<Json<crate::pulp::models::Role>, (StatusCode, Json<serde_json::Value>)> {
    Err((
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "detail": "Not found" })),
    ))
}

// ─── Import/Export ────────────────────────────────────────────────────────────

async fn list_exporters(State(_state): State<Arc<ArtifactsState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "count": 0, "results": [] }))
}

async fn create_exporter() -> Response {
    refuse("Nothing is exported yet.")
}

async fn create_export() -> Response {
    refuse("Nothing is exported yet.")
}

async fn list_importers(State(_state): State<Arc<ArtifactsState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "count": 0, "results": [] }))
}

async fn create_importer() -> Response {
    refuse("Nothing is imported yet.")
}

async fn create_import() -> Response {
    refuse("Nothing is imported yet.")
}

// ─── Global repair ────────────────────────────────────────────────────────────

async fn global_repair() -> Response {
    refuse("Nothing is repaired yet.")
}
