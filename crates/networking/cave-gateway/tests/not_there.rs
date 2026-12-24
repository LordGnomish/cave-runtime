// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-gateway does not carry out yet say so.

use cave_core::not_there::testing::{all_say_not_there, ask, send};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn nobody_calls_a_target_healthy_by_hand() {
    all_say_not_there(
        cave_gateway::admin_router(Arc::new(cave_gateway::GatewayState::default())),
        "
        PUT /admin/v1/upstreams/shop/targets/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/healthy
        PUT /admin/v1/upstreams/shop/targets/7b6d0d3e-0f6e-4c0e-9a51-0d2a1c1f0e11/unhealthy
        GET /admin/v1/status
        ",
    )
    .await;
}

#[tokio::test]
async fn a_target_is_as_the_proxy_has_found_it() {
    let state = Arc::new(cave_gateway::GatewayState::default());
    let router = cave_gateway::admin_router(Arc::clone(&state));
    send(
        &router,
        "POST",
        "/admin/v1/upstreams",
        json!({ "name": "shop" }),
    )
    .await;
    let targets = "/admin/v1/upstreams/shop/targets";
    let mut ids = Vec::new();
    for target in ["192.0.2.1:80", "192.0.2.2:80"] {
        let (_, made) = send(&router, "POST", targets, json!({ "target": target })).await;
        ids.push(made["id"].as_str().expect("an id").parse().unwrap());
    }
    // Nothing looks at the targets; the proxy leaves out one that fails again
    // and again.
    for _ in 0..5 {
        state.proxy.circuit_breakers.on_failure(ids[1]);
    }
    let (_, told) = ask(&router, "GET", "/admin/v1/upstreams/shop/health").await;
    let health: std::collections::BTreeMap<_, _> = told["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["target"].as_str().unwrap(), t["health"].as_str().unwrap()))
        .collect();
    assert_eq!(health["192.0.2.1:80"], "HEALTHCHECKS_OFF");
    assert_eq!(health["192.0.2.2:80"], "UNHEALTHY");
    assert!(told.get("node_id").is_none(), "a new one each time: {told}");
}
