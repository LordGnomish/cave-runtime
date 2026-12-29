// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Ported in part from goharbor/harbor, Apache-2.0: Copyright Project Harbor Authors
// Source: goharbor/harbor@c80058d52f555c9bd4552ea14c9d3e73ba0e4b12 src/server/v2.0/handler/project.go + registry.go + replication.go
//! Harbor Admin API routes (/api/v2.0/…).
//!
//! Implements: projects, repositories, robot accounts, vulnerability scanning,
//! replication, tag retention, immutable tag rules, webhooks, quotas,
//! audit logs, labels, P2P preheat, LDAP/OIDC config, system info, GC.

use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post, put},
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

use crate::harbor::{RegistryState, gc::run_gc, harbor::*};

// ── Router ────────────────────────────────────────────────────────────────────

pub fn router(state: Arc<RegistryState>) -> Router {
    Router::new()
        // System
        .route("/api/v2.0/systeminfo", get(system_info))
        .route("/api/v2.0/system/gc", post(trigger_gc))
        // Projects
        .route("/api/v2.0/projects", get(list_projects).post(create_project))
        .route(
            "/api/v2.0/projects/{project_name}",
            get(get_project).put(update_project).delete(delete_project),
        )
        // Repositories
        .route(
            "/api/v2.0/projects/{project_name}/repositories",
            get(list_repositories),
        )
        .route(
            "/api/v2.0/projects/{project_name}/repositories/{repo_name}",
            get(get_repository).delete(delete_repository),
        )
        // Robot accounts
        .route(
            "/api/v2.0/projects/{project_name}/robots",
            get(list_robots).post(create_robot),
        )
        .route(
            "/api/v2.0/projects/{project_name}/robots/{robot_id}",
            get(get_robot).put(update_robot).delete(delete_robot),
        )
        // Global robot accounts (system level)
        .route("/api/v2.0/robots", get(list_system_robots).post(create_system_robot))
        // Vulnerability scanning
        .route(
            "/api/v2.0/projects/{project_name}/repositories/{repo_name}/artifacts/{reference}/scan",
            post(trigger_scan),
        )
        .route(
            "/api/v2.0/projects/{project_name}/repositories/{repo_name}/artifacts/{reference}/additions/vulnerabilities",
            get(get_scan_report),
        )
        // Replication
        .route(
            "/api/v2.0/replication/policies",
            get(list_replication_policies).post(create_replication_policy),
        )
        .route(
            "/api/v2.0/replication/policies/{policy_id}",
            get(get_replication_policy).put(update_replication_policy).delete(delete_replication_policy),
        )
        .route("/api/v2.0/replication/executions", get(list_replication_executions).post(start_replication))
        // Tag retention
        .route(
            "/api/v2.0/projects/{project_name}/metadatas/retention_id",
            get(get_retention_policy),
        )
        .route("/api/v2.0/retentions", post(create_retention_policy))
        .route(
            "/api/v2.0/retentions/{retention_id}",
            get(get_retention_by_id).put(update_retention_policy),
        )
        .route("/api/v2.0/retentions/{retention_id}/executions", post(execute_retention))
        // Immutable tag rules
        .route(
            "/api/v2.0/projects/{project_name}/immutabletagrules",
            get(list_immutable_rules).post(create_immutable_rule),
        )
        .route(
            "/api/v2.0/projects/{project_name}/immutabletagrules/{rule_id}",
            put(update_immutable_rule).delete(delete_immutable_rule),
        )
        // Webhooks
        .route(
            "/api/v2.0/projects/{project_name}/webhook/policies",
            get(list_webhooks).post(create_webhook),
        )
        .route(
            "/api/v2.0/projects/{project_name}/webhook/policies/{webhook_id}",
            get(get_webhook).put(update_webhook).delete(delete_webhook),
        )
        .route(
            "/api/v2.0/projects/{project_name}/webhook/lasttrigger",
            get(list_webhook_logs),
        )
        // Quotas
        .route("/api/v2.0/quotas", get(list_quotas))
        .route("/api/v2.0/quotas/{quota_id}", get(get_quota).put(update_quota))
        // Audit logs
        .route("/api/v2.0/audit-logs", get(list_audit_logs))
        // Labels
        .route("/api/v2.0/labels", get(list_labels).post(create_label))
        .route(
            "/api/v2.0/labels/{label_id}",
            get(get_label).put(update_label).delete(delete_label),
        )
        // P2P preheat
        .route("/api/v2.0/p2p/preheat/providers", get(list_preheat_providers).post(create_preheat_provider))
        .route(
            "/api/v2.0/projects/{project_name}/preheat/policies",
            get(list_preheat_policies).post(create_preheat_policy),
        )
        .with_state(state)
}

// ── Pagination helper ─────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
#[allow(dead_code)]
struct PageQuery {
    page: Option<i64>,
    page_size: Option<i64>,
    #[serde(rename = "q")]
    query: Option<String>,
}

/// 501 in the form of Harbor's errors, which its clients read.
fn refuse(sentence: &str) -> Response {
    let body = serde_json::json!({
        "errors": [{ "code": "NOT_IMPLEMENTED", "message": sentence }]
    });
    (StatusCode::NOT_IMPLEMENTED, Json(body)).into_response()
}

// ── System ────────────────────────────────────────────────────────────────────

async fn system_info() -> Json<SystemInfo> {
    Json(SystemInfo {
        registry_url: "https://registry.cave.internal".to_string(),
        harbor_version: "cave-registry/0.1.0 (Harbor-compatible)".to_string(),
        oci_version: "1.1".to_string(),
        auth_mode: "db_auth".to_string(),
        primary_auth_mode: true,
        project_creation_restriction: "everyone".to_string(),
        read_only: false,
        with_notary: false,
        with_trivy: false,
        with_chartmuseum: false,
        notification_enable: false,
    })
}

async fn trigger_gc(State(state): State<Arc<RegistryState>>) -> impl IntoResponse {
    let stats = run_gc(Arc::clone(&state.storage)).await;
    (StatusCode::OK, Json(stats))
}

// ── Projects ──────────────────────────────────────────────────────────────────

async fn list_projects(
    State(state): State<Arc<RegistryState>>,
    Query(q): Query<PageQuery>,
) -> Json<Vec<Project>> {
    count_repositories(&state).await;
    let name_like = q.query.as_deref();
    Json(state.projects.list(name_like, None))
}

async fn create_project(
    State(state): State<Arc<RegistryState>>,
    Json(req): Json<CreateProjectRequest>,
) -> Response {
    match state.projects.create(
        req.project_name.clone(),
        req.public.unwrap_or(false),
        "admin".to_string(),
        req.metadata.unwrap_or_default(),
    ) {
        Ok(p) => (StatusCode::CREATED, Json(p)).into_response(),
        Err(crate::harbor::project_store::ProjectError::Conflict(_)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "errors": [{"code": "CONFLICT", "message": format!("project '{}' already exists", req.project_name)}]
            })),
        )
            .into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

async fn get_project(
    State(state): State<Arc<RegistryState>>,
    Path(project_name): Path<String>,
) -> Response {
    count_repositories(&state).await;
    match state.projects.get(&project_name) {
        Some(p) => (StatusCode::OK, Json(p)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn update_project(
    State(state): State<Arc<RegistryState>>,
    Path(project_name): Path<String>,
    Json(req): Json<UpdateProjectRequest>,
) -> Response {
    match state
        .projects
        .update(&project_name, req.public, req.description, req.metadata)
    {
        Ok(_) => StatusCode::OK.into_response(),
        Err(crate::harbor::project_store::ProjectError::NotFound(_)) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn delete_project(
    State(state): State<Arc<RegistryState>>,
    Path(project_name): Path<String>,
) -> Response {
    count_repositories(&state).await;
    match state.projects.delete(&project_name) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(crate::harbor::project_store::ProjectError::NotFound(_)) => StatusCode::NOT_FOUND.into_response(),
        Err(crate::harbor::project_store::ProjectError::HasRepos(name, count)) => (
            StatusCode::PRECONDITION_FAILED,
            Json(serde_json::json!({
                "errors": [{"code": "PRECONDITION_FAILED", "message": format!("project '{name}' still has {count} repositories")}]
            })),
        )
            .into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

// ── Repositories ─────────────────────────────────────────────────────────────

/// The names of the repositories of a project.
async fn repositories_of(state: &RegistryState, project: &str) -> Vec<String> {
    let prefix = format!("{project}/");
    let mut all = state.storage.list_repos().await;
    all.retain(|r| r.starts_with(&prefix) || r == project);
    all
}

/// 404 unless somebody has made the project, or pushed to it.
async fn is_there(state: &RegistryState, project: &str) -> Result<(), StatusCode> {
    let made = state.projects.get(project).is_some();
    match made || !repositories_of(state, project).await.is_empty() {
        true => Ok(()),
        false => Err(StatusCode::NOT_FOUND),
    }
}

/// Tells the projects how many repositories they have.
async fn count_repositories(state: &RegistryState) {
    let mut counts = HashMap::new();
    for repository in state.storage.list_repos().await {
        let project = repository.split('/').next().unwrap_or_default();
        *counts.entry(project.to_owned()).or_insert(0) += 1;
    }
    for project in state.projects.list(None, None) {
        let count = counts.get(&project.name).copied().unwrap_or(0);
        state.projects.set_repo_count(&project.name, count);
    }
}

async fn list_repositories(
    State(state): State<Arc<RegistryState>>,
    Path(project_name): Path<String>,
    Query(_q): Query<PageQuery>,
) -> Result<Json<Vec<Repository>>, StatusCode> {
    is_there(&state, &project_name).await?;
    let project = state.projects.get(&project_name);
    let project_id = project.map_or(Uuid::nil(), |p| p.id);
    let mut repositories = Vec::new();
    for name in repositories_of(&state, &project_name).await {
        let Some((count, first, last)) = state.storage.manifests_of(&name).await else {
            continue;
        };
        let digest: [u8; 32] = Sha256::digest(name.as_bytes()).into();
        let (id, _) = digest
            .split_first_chunk()
            .expect("32 bytes are more than 16");
        repositories.push(Repository {
            id: Uuid::from_bytes(*id),
            name,
            project_id,
            description: String::new(),
            artifact_count: count as i64,
            creation_time: first,
            update_time: last,
        });
    }
    Ok(Json(repositories))
}

async fn get_repository() -> Response {
    refuse("Repositories are not listed one by one yet.")
}

async fn delete_repository() -> Response {
    refuse("Repositories are not deleted here yet: delete its manifests and blobs over /v2/.")
}

// ── Robot Accounts ────────────────────────────────────────────────────────────

async fn list_robots(
    State(state): State<Arc<RegistryState>>,
    Path(project): Path<String>,
) -> Result<Json<Vec<RobotAccount>>, StatusCode> {
    is_there(&state, &project).await?;
    Ok(Json(vec![]))
}

async fn create_robot() -> Response {
    refuse("Robot accounts are not kept yet: none is made, changed or removed.")
}

async fn get_robot(
    State(_state): State<Arc<RegistryState>>,
    Path((_project, _robot_id)): Path<(String, String)>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn update_robot() -> Response {
    refuse("Robot accounts are not kept yet: none is made, changed or removed.")
}

async fn delete_robot() -> Response {
    refuse("Robot accounts are not kept yet: none is made, changed or removed.")
}

async fn list_system_robots(State(_state): State<Arc<RegistryState>>) -> Json<Vec<RobotAccount>> {
    Json(vec![])
}

async fn create_system_robot() -> Response {
    refuse("Robot accounts are not kept yet: none is made, changed or removed.")
}

// ── Vulnerability Scanning ────────────────────────────────────────────────────

async fn trigger_scan() -> Response {
    refuse("Nothing scans images here yet, so there is no report.")
}

async fn get_scan_report() -> Response {
    refuse("Nothing scans images here yet, so there is no report.")
}

// ── Replication ───────────────────────────────────────────────────────────────

async fn list_replication_policies(
    State(_state): State<Arc<RegistryState>>,
    Query(_q): Query<PageQuery>,
) -> Json<Vec<ReplicationPolicy>> {
    Json(vec![])
}

async fn create_replication_policy() -> Response {
    refuse("Rules for replication are not kept yet, and nothing is copied.")
}

async fn get_replication_policy(
    State(_state): State<Arc<RegistryState>>,
    Path(_policy_id): Path<String>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn update_replication_policy() -> Response {
    refuse("Rules for replication are not kept yet, and nothing is copied.")
}

async fn delete_replication_policy() -> Response {
    refuse("Rules for replication are not kept yet, and nothing is copied.")
}

async fn list_replication_executions(
    State(_state): State<Arc<RegistryState>>,
    Query(_q): Query<PageQuery>,
) -> Json<Vec<ReplicationExecution>> {
    Json(vec![])
}

async fn start_replication() -> Response {
    refuse("Rules for replication are not kept yet, and nothing is copied.")
}

// ── Tag Retention ─────────────────────────────────────────────────────────────

async fn get_retention_policy(
    State(_state): State<Arc<RegistryState>>,
    Path(_project_name): Path<String>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn create_retention_policy() -> Response {
    refuse("Rules for how long tags are kept are not there yet.")
}

async fn get_retention_by_id(
    State(_state): State<Arc<RegistryState>>,
    Path(_id): Path<String>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn update_retention_policy() -> Response {
    refuse("Rules for how long tags are kept are not there yet.")
}

async fn execute_retention() -> Response {
    refuse("Rules for how long tags are kept are not there yet.")
}

// ── Immutable Tag Rules ───────────────────────────────────────────────────────

async fn list_immutable_rules(
    State(state): State<Arc<RegistryState>>,
    Path(project): Path<String>,
) -> Result<Json<Vec<ImmutableTagRule>>, StatusCode> {
    is_there(&state, &project).await?;
    Ok(Json(vec![]))
}

async fn create_immutable_rule() -> Response {
    refuse("Rules for tags that must not change are not there yet.")
}

async fn update_immutable_rule() -> Response {
    refuse("Rules for tags that must not change are not there yet.")
}

async fn delete_immutable_rule() -> Response {
    refuse("Rules for tags that must not change are not there yet.")
}

// ── Webhooks ──────────────────────────────────────────────────────────────────

async fn list_webhooks(
    State(state): State<Arc<RegistryState>>,
    Path(project): Path<String>,
) -> Result<Json<Vec<WebhookPolicy>>, StatusCode> {
    is_there(&state, &project).await?;
    Ok(Json(vec![]))
}

async fn create_webhook() -> Response {
    refuse("Webhooks are not kept yet, and nobody is told of a change.")
}

async fn get_webhook(
    State(_state): State<Arc<RegistryState>>,
    Path((_project, _id)): Path<(String, String)>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn update_webhook() -> Response {
    refuse("Webhooks are not kept yet, and nobody is told of a change.")
}

async fn delete_webhook() -> Response {
    refuse("Webhooks are not kept yet, and nobody is told of a change.")
}

async fn list_webhook_logs(
    State(state): State<Arc<RegistryState>>,
    Path(project): Path<String>,
) -> Result<Json<Vec<WebhookLog>>, StatusCode> {
    is_there(&state, &project).await?;
    Ok(Json(vec![]))
}

// ── Quotas ────────────────────────────────────────────────────────────────────

async fn list_quotas(
    State(_state): State<Arc<RegistryState>>,
    Query(_q): Query<PageQuery>,
) -> Json<Vec<Quota>> {
    Json(vec![])
}

async fn get_quota(
    State(_state): State<Arc<RegistryState>>,
    Path(_quota_id): Path<String>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn update_quota() -> Response {
    refuse("Quotas are not there yet.")
}

// ── Audit Logs ────────────────────────────────────────────────────────────────

async fn list_audit_logs(
    State(_state): State<Arc<RegistryState>>,
    Query(_q): Query<PageQuery>,
) -> Json<Vec<AuditLog>> {
    Json(vec![])
}

// ── Labels ────────────────────────────────────────────────────────────────────

async fn list_labels(
    State(_state): State<Arc<RegistryState>>,
    Query(_q): Query<PageQuery>,
) -> Json<Vec<Label>> {
    Json(vec![])
}

async fn create_label() -> Response {
    refuse("Labels are not kept yet.")
}

async fn get_label(
    State(_state): State<Arc<RegistryState>>,
    Path(_label_id): Path<String>,
) -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn update_label() -> Response {
    refuse("Labels are not kept yet.")
}

async fn delete_label() -> Response {
    refuse("Labels are not kept yet.")
}

// ── P2P Preheat ───────────────────────────────────────────────────────────────

async fn list_preheat_providers(
    State(_state): State<Arc<RegistryState>>,
) -> Json<Vec<PreheatProvider>> {
    Json(vec![])
}

async fn create_preheat_provider() -> Response {
    refuse("Images are not handed out ahead of time yet.")
}

async fn list_preheat_policies(
    State(state): State<Arc<RegistryState>>,
    Path(project): Path<String>,
) -> Result<Json<Vec<PreheatPolicy>>, StatusCode> {
    is_there(&state, &project).await?;
    Ok(Json(vec![]))
}

async fn create_preheat_policy() -> Response {
    refuse("Images are not handed out ahead of time yet.")
}
