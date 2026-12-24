// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-cluster does not carry out yet say so.

use axum::http::StatusCode;
use cave_cluster::{ClusterState, router};
use cave_core::not_there::testing::{all_say_not_there, ask};
use std::sync::Arc;

#[tokio::test]
async fn what_the_cluster_api_does_not_carry_out() {
    all_say_not_there(
        router(Arc::new(ClusterState::default())),
        "
        POST /api/cluster/clusters
        DELETE /api/cluster/clusters/shop
        POST /api/cluster/clusters/shop/upgrade
        GET /api/cluster/clusters/shop/health
        POST /api/cluster/clusters/shop/nodepools
        DELETE /api/cluster/clusters/shop/nodepools/one
        POST /api/cluster/clusters/shop/nodepools/one/scale
        POST /api/cluster/clusters/shop/addons
        DELETE /api/cluster/clusters/shop/addons/dns
        POST /api/cluster/clusters/shop/backups
        POST /api/cluster/clusters/shop/backups/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/restore
        POST /api/cluster/tenants/team/clusters/shop
        DELETE /api/cluster/tenants/team/clusters/shop
        ",
    )
    .await;
}

#[tokio::test]
async fn a_cluster_that_is_not_there_has_no_pools_add_ons_or_backups() {
    let router = router(Arc::new(ClusterState::default()));
    for what in ["nodepools", "addons", "backups"] {
        let path = format!("/api/cluster/clusters/shop/{what}");
        assert_eq!(
            ask(&router, "GET", &path).await.0,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}
