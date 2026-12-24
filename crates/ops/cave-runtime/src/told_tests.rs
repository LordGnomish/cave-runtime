// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server tells about its parts is what they are.

use crate::parts::Parts;
use crate::{
    DEFAULT_LOG, Local, api_controller_manager_controllers, api_controller_manager_status,
    api_health, health, ready,
};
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

/// The two that the apiserver does itself are in the list, and do not count as
/// running here.
#[tokio::test]
async fn the_controllers_that_are_told_are_those_that_run() {
    let list = api_controller_manager_controllers().await.0;
    let names = |key: &str| -> Vec<String> {
        let all = list[key].as_array().unwrap().iter();
        all.map(|name| name.as_str().unwrap().into()).collect()
    };
    assert_eq!(
        names("controllers"),
        cave_controller_manager::run::CONTROLLERS
    );
    let by_server = names("done_by_the_apiserver");
    assert_eq!(
        by_server,
        ["generic-garbage-collector", "namespace-controller"]
    );

    let board = Local::default().board;
    let told = api_health(State(board.clone())).await.0;
    let status = |told: &serde_json::Value, name: &str| told["modules"][name]["status"].clone();
    assert_eq!(status(&told, "controller-manager"), "not running");
    assert_eq!(status(&told, "cloud-controller-manager"), "not running");

    let mut parts = Parts::new(board.clone());
    parts.begin("controllers", |run| async move {
        run.ready();
        run.stop.cancelled().await;
        Ok(())
    });
    until("the controllers are ready", || board.is_ready()).await;
    let told = api_health(State(board.clone())).await.0;
    assert_eq!(status(&told, "controller-manager"), "healthy");
    assert_eq!(status(&told, "cloud-controller-manager"), "not running");
    let told = api_controller_manager_status(State(board)).await.0;
    assert_eq!(told["controllers_active"], 14);
    parts.stop().await;
}

/// What goes wrong in a part is in the log with nothing set.
#[test]
fn the_log_has_the_warnings_of_every_part() {
    #[derive(Clone, Default)]
    struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let lines = Lines::default();
    let to = lines.clone();
    let log = tracing_subscriber::fmt()
        .with_env_filter(DEFAULT_LOG)
        .with_writer(move || to.clone())
        .finish();
    tracing::subscriber::with_default(log, || {
        tracing::warn!(target: "cave_net::policy", "not applied");
        tracing::error!(target: "cave_kube_proxy", "no rules");
        tracing::info!(target: "cave_runtime::node", "begins");
        tracing::info!(target: "cave_net::policy", "looked");
    });
    let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    let has = ["not applied", "no rules", "begins", "looked"].map(|text| log.contains(text));
    assert_eq!(has, [true, true, true, false], "{log}");
}

/// In developer mode everybody who asks gets a token of an administrator, and
/// one of those can run a pod.
#[test]
fn developer_mode_and_pods_do_not_go_together() {
    let options = |run_pods| crate::NodeOptions {
        run_pods,
        node_name: Some("one".into()),
        pod_cidr: "10.42.0.0/24".parse().unwrap(),
        cluster_cidr: "10.42.0.0/16".parse().unwrap(),
    };
    let dir = tempfile::tempdir().unwrap();
    let why = crate::node_to_be(&options(true), Some(dir.path()), true).unwrap_err();
    let why = why.to_string();
    assert!(
        why.contains("CAVE_DEV_MODE") && why.contains("--run-pods"),
        "{why}"
    );
    assert!(!dir.path().join("cluster.json").exists());
    assert_eq!(
        crate::node_to_be(&options(false), Some(dir.path()), true).unwrap(),
        None
    );
}

/// What is written in that mode ends with it. In the cluster it would be there
/// at the next start, and run.
#[tokio::test]
async fn what_is_written_in_developer_mode_is_not_in_the_cluster() {
    let dir = tempfile::tempdir().unwrap();
    crate::cluster::make(dir.path()).unwrap();
    let cluster = crate::ClusterRuntime::load(Some(dir.path())).await;
    let cluster = cluster.unwrap().unwrap();
    let is_shared = |dev_mode| {
        let objects = Local::of(Some(&cluster), dev_mode).objects;
        std::sync::Arc::ptr_eq(&objects, &cluster.apiserver_store)
    };
    assert_eq!([false, true].map(is_shared), [true, false]);
}

#[test]
fn a_computer_that_has_joined_a_cluster_gets_no_second_one() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("pki/kubelet.key");
    std::fs::create_dir(dir.path().join("pki")).unwrap();
    std::fs::write(&key, "the one of the other cluster").unwrap();
    std::fs::write(dir.path().join("join.yaml"), "node_name: two\n").unwrap();
    let why = crate::cluster::make(dir.path()).unwrap_err().to_string();
    assert!(why.contains("join.yaml"), "{why}");
    assert!(!dir.path().join("cluster.json").exists());
    let kept = std::fs::read_to_string(&key).unwrap();
    assert_eq!(kept, "the one of the other cluster");
}
