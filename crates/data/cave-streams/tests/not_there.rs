// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-streams does not carry out yet say so.

use axum::http::StatusCode;
use cave_core::not_there::testing::{all_say_not_there, ask};
use cave_streams::{StreamsState, router};
use std::sync::Arc;

#[tokio::test]
async fn schemas_and_connectors_are_not_there() {
    all_say_not_there(
        router(Arc::new(StreamsState::default())),
        "
        POST /subjects/orders/versions
        DELETE /subjects/orders
        POST /compatibility/subjects/orders/versions/1
        GET /config
        PUT /config
        GET /config/orders
        PUT /config/orders
        POST /connectors
        POST /api/streams/acls
        ",
    )
    .await;
}

#[tokio::test]
async fn a_subject_that_nobody_registered_has_no_versions() {
    let router = router(Arc::new(StreamsState::default()));
    let (status, _) = ask(&router, "GET", "/subjects/orders/versions").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Nothing in the server listens for the clients of Kafka and Pulsar.
#[tokio::test]
async fn no_port_is_named_that_nobody_opened() {
    let router = router(Arc::new(StreamsState::default()));
    let (_, told) = ask(&router, "GET", "/api/streams/health").await;
    assert_eq!(told["kafka"]["listening"], false);
    assert_eq!(told["pulsar"]["listening"], false);
    assert!(told["kafka"].get("port").is_none(), "{told}");
    assert!(told["pulsar"].get("port").is_none(), "{told}");
}

#[tokio::test]
async fn no_kind_of_connector_is_offered() {
    let router = router(Arc::new(StreamsState::default()));
    let (_, plugins) = ask(&router, "GET", "/connector-plugins").await;
    assert_eq!(plugins, serde_json::json!([]));
}
