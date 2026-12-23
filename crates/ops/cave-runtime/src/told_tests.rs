// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server tells about its parts is what they are.

use crate::parts::Parts;
use crate::{Local, api_controller_manager_status, health, ready};
use axum::extract::State;
use axum::response::IntoResponse;
use std::time::Duration;

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

#[tokio::test]
async fn without_parts_the_server_is_ready_and_runs_no_controllers() {
    let board = Local::default().board;
    let told = health(State(board.clone())).await.0;
    assert_eq!(
        (&told["status"], &told["parts"]),
        (&"ok".into(), &serde_json::json!({}))
    );
    let answer = ready(State(board.clone())).await.into_response();
    assert_eq!(answer.status(), 200);
    let told = api_controller_manager_status(State(board)).await.0;
    assert_eq!(
        (&told["status"], &told["controllers_active"]),
        (&"not running".into(), &0.into())
    );
}

#[tokio::test]
async fn a_part_that_fails_is_told_and_why_only_to_those_who_may_know() {
    let board = Local::default().board;
    let mut parts = Parts::new(board.clone());
    parts.begin("network", |run| async move {
        run.ready();
        run.stop.cancelled().await;
        Ok(())
    });
    until("the network is ready", || board.is_ready()).await;
    parts.begin("controllers", |_| async {
        Err("nobody answers at 192.0.2.7".into())
    });
    let failed = || board.all()[1].state.word() == "failed";
    until("the controllers have failed", failed).await;

    let told = health(State(board.clone())).await.0;
    assert_eq!(told["status"], "degraded");
    let both = serde_json::json!({"network": "ready", "controllers": "failed"});
    assert_eq!(told["parts"], both);
    assert!(!told.to_string().contains("192.0.2.7"));
    let answer = ready(State(board.clone())).await.into_response();
    assert_eq!(answer.status(), 503);
    let told = api_controller_manager_status(State(board)).await.0;
    assert_eq!(told["status"], "failed");
    assert_eq!(told["why"], "nobody answers at 192.0.2.7");
    parts.stop().await;
}
