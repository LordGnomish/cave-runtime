// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-artifacts does not carry out yet say so.

use axum::http::StatusCode;
use cave_artifacts::{harbor, nexus, pulp};
use cave_core::not_there::testing::{all_say_not_there, ask, send};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn what_the_harbor_api_does_not_keep() {
    all_say_not_there(
        harbor::router(Arc::new(harbor::RegistryState::default())),
        "
        DELETE /api/v2.0/projects/p/repositories/r
        GET /api/v2.0/projects/p/repositories/r
        POST /api/v2.0/projects/p/robots
        PUT /api/v2.0/projects/p/robots/1
        DELETE /api/v2.0/projects/p/robots/1
        POST /api/v2.0/robots
        POST /api/v2.0/projects/p/repositories/r/artifacts/latest/scan
        GET /api/v2.0/projects/p/repositories/r/artifacts/latest/additions/vulnerabilities
        POST /api/v2.0/replication/policies
        PUT /api/v2.0/replication/policies/1
        DELETE /api/v2.0/replication/policies/1
        POST /api/v2.0/replication/executions
        POST /api/v2.0/retentions
        PUT /api/v2.0/retentions/1
        POST /api/v2.0/retentions/1/executions
        POST /api/v2.0/projects/p/immutabletagrules
        PUT /api/v2.0/projects/p/immutabletagrules/1
        DELETE /api/v2.0/projects/p/immutabletagrules/1
        POST /api/v2.0/projects/p/webhook/policies
        PUT /api/v2.0/projects/p/webhook/policies/1
        DELETE /api/v2.0/projects/p/webhook/policies/1
        PUT /api/v2.0/quotas/1
        POST /api/v2.0/labels
        PUT /api/v2.0/labels/1
        DELETE /api/v2.0/labels/1
        POST /api/v2.0/p2p/preheat/providers
        POST /api/v2.0/projects/p/preheat/policies
        ",
    )
    .await;
}

#[tokio::test]
async fn what_the_pulp_api_does_not_keep() {
    all_say_not_there(
        pulp::router(Arc::new(pulp::ArtifactsState::default())),
        "
        POST /pulp/api/v3/repositories/
        PATCH /pulp/api/v3/repositories/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        DELETE /pulp/api/v3/repositories/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        POST /pulp/api/v3/repositories/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/sync/
        POST /pulp/api/v3/repositories/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/modify/
        DELETE /pulp/api/v3/repositories/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/versions/1/
        POST /pulp/api/v3/repositories/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/versions/1/repair/
        POST /pulp/api/v3/remotes/
        PATCH /pulp/api/v3/remotes/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        DELETE /pulp/api/v3/remotes/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        POST /pulp/api/v3/publications/
        POST /pulp/api/v3/distributions/
        PATCH /pulp/api/v3/distributions/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        DELETE /pulp/api/v3/distributions/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        POST /pulp/api/v3/contentguards/
        POST /pulp/api/v3/artifacts/
        POST /pulp/api/v3/uploads/
        DELETE /pulp/api/v3/uploads/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/
        POST /pulp/api/v3/uploads/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/commit/
        POST /pulp/api/v3/signing-services/
        POST /pulp/api/v3/roles/
        POST /pulp/api/v3/exporters/core/pulp/
        POST /pulp/api/v3/exporters/core/pulp/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/exports/
        POST /pulp/api/v3/importers/core/pulp/
        POST /pulp/api/v3/importers/core/pulp/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/imports/
        POST /pulp/api/v3/repair/
        ",
    )
    .await;
}

#[tokio::test]
async fn a_request_that_is_not_carried_out_leaves_no_task() {
    let state = Arc::new(pulp::ArtifactsState::default());
    let router = pulp::router(Arc::clone(&state));
    ask(&router, "POST", "/pulp/api/v3/repair/").await;
    assert!(state.task_queue.list().is_empty());
}

#[tokio::test]
async fn a_task_that_nobody_knows_is_not_cancelled() {
    let router = pulp::router(Arc::new(pulp::ArtifactsState::default()));
    let path = "/pulp/api/v3/tasks/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/cancel/";
    assert_eq!(ask(&router, "POST", path).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn harbor_does_not_promise_scans_and_notifications() {
    let router = harbor::router(Arc::new(harbor::RegistryState::default()));
    let (status, info) = ask(&router, "GET", "/api/v2.0/systeminfo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["with_trivy"], false);
    assert_eq!(info["notification_enable"], false);
}

/// It has no database, no Redis and no workers.
#[tokio::test]
async fn pulp_is_connected_to_nothing() {
    let router = pulp::router(Arc::new(pulp::ArtifactsState::default()));
    let (status, told) = ask(&router, "GET", "/pulp/api/v3/status/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(told["database_connection"]["connected"], false);
    assert_eq!(told["redis_connection"]["connected"], false);
    for list in ["online_workers", "online_content_apps"] {
        assert_eq!(told[list], serde_json::json!([]), "{list}");
    }
}

#[tokio::test]
async fn a_project_with_repositories_stays_and_its_repositories_are_what_they_are() {
    let state = Arc::new(harbor::RegistryState::default());
    let router = harbor::router(Arc::clone(&state));
    let project = json!({ "project_name": "shop" });
    send(&router, "POST", "/api/v2.0/projects", project).await;
    for (tag, text) in [("1", "one"), ("2", "two"), ("latest", "two")] {
        let kind = "application/vnd.oci.image.manifest.v1+json".to_string();
        let storage = &state.storage;
        storage
            .store_manifest("shop/web", tag, kind, text.into(), None, None)
            .await;
    }
    let repositories = "/api/v2.0/projects/shop/repositories";
    let (_, first) = ask(&router, "GET", repositories).await;
    assert_eq!(first[0]["artifact_count"], 2, "{first}");
    let (_, project) = ask(&router, "GET", "/api/v2.0/projects/shop").await;
    assert_eq!(first[0]["project_id"], project["id"]);
    assert_eq!(project["repo_count"], 1);
    assert_eq!(
        ask(&router, "GET", repositories).await.1,
        first,
        "asked again"
    );

    let (status, _) = ask(&router, "DELETE", "/api/v2.0/projects/shop").await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    for tag in ["1", "2"] {
        state.storage.delete_manifest("shop/web", tag).await;
    }
    let (status, _) = ask(&router, "DELETE", "/api/v2.0/projects/shop").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn repositories_that_fetch_and_rules_for_paths_are_not_there() {
    let router = nexus::router(Arc::new(nexus::NexusState::default()));
    let proxy = json!({ "name": "far", "format": "raw", "type": "proxy",
        "remote_url": "https://example.com", "cache_ttl_minutes": 5 });
    let group = json!({ "name": "all", "format": "raw", "type": "group", "member_names": [] });
    for body in [proxy, group] {
        let (status, told) = send(&router, "POST", "/api/nexus/v1/repositories", body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{told}");
    }
    let rule = json!({ "name": "one", "mode": "block", "matchers": ["^a"] });
    let (status, told) = send(&router, "POST", "/api/nexus/v1/routing-rules", rule).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{told}");
}

#[tokio::test]
async fn a_repository_that_is_offline_takes_and_gives_nothing() {
    let router = nexus::router(Arc::new(nexus::NexusState::default()));
    let hosted =
        json!({ "name": "raw", "format": "raw", "type": "hosted", "write_policy": "allow" });
    let (status, made) = send(&router, "POST", "/api/nexus/v1/repositories", hosted).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let file = "/api/nexus/repository/raw/a/b.txt";
    assert_eq!(ask(&router, "PUT", file).await.0, StatusCode::CREATED);
    let one = "/api/nexus/v1/repositories/raw";
    send(&router, "PUT", one, json!({ "online": false })).await;
    for method in ["GET", "PUT", "DELETE"] {
        let (status, _) = ask(&router, method, file).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method}");
    }
    send(&router, "PUT", one, json!({ "online": true })).await;
    assert_eq!(ask(&router, "GET", file).await.0, StatusCode::OK);
}
