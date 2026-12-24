// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Requests that cave-runbook does not carry out yet say so.

use axum::http::StatusCode;
use cave_core::not_there::testing::ask;
use cave_runbook::{
    RunbookState,
    engine::{cancel_execution, create_execution, run_execution},
    library::builtin_templates,
    models::*,
    router,
};
use std::{collections::HashMap, sync::Arc};

fn runbook(steps: Vec<StepType>) -> Runbook {
    let mut runbook = builtin_templates().remove(0);
    let pattern = runbook.steps[0].clone();
    runbook.steps = steps
        .into_iter()
        .enumerate()
        .map(|(i, step_type)| Step {
            id: format!("step-{i}"),
            step_type,
            on_failure: FailureAction::Stop,
            condition: None,
            depends_on: vec![],
            ..pattern.clone()
        })
        .collect();
    runbook
}

fn shell() -> StepType {
    StepType::Shell {
        command: "true".into(),
        working_dir: None,
        env: HashMap::new(),
    }
}

fn approval() -> StepType {
    StepType::ManualApproval {
        message: "Go on?".into(),
        approvers: vec!["alice".into()],
        timeout_seconds: 60,
    }
}

fn variable() -> StepType {
    StepType::SetVariable {
        name: "place".into(),
        value: "here".into(),
    }
}

fn run(runbook: &Runbook) -> Execution {
    let mut execution = create_execution(runbook, "test", TriggerType::Manual, HashMap::new());
    run_execution(&mut execution);
    execution
}

#[test]
fn a_command_that_did_not_run_has_no_exit_code() {
    let execution = run(&runbook(vec![shell(), variable()]));
    assert_eq!(execution.status, ExecutionStatus::Failed);
    let step = &execution.step_results[0];
    assert_eq!(step.status, StepStatus::Failed);
    assert!(step.output.is_none(), "{:?}", step.output);
    assert!(step.error.as_ref().unwrap().contains("not there"));
    assert_eq!(execution.step_results[1].status, StepStatus::Pending);
}

#[test]
fn none_of_the_other_kinds_of_steps_says_that_it_was_done() {
    for step in [
        StepType::Http {
            url: "https://example.com".into(),
            method: "GET".into(),
            headers: HashMap::new(),
            body: None,
            expected_status: None,
        },
        StepType::KubernetesAction {
            action: K8sAction::Apply,
            resource_kind: "Deployment".into(),
            resource_name: "shop".into(),
            namespace: "default".into(),
            manifest: None,
        },
        StepType::Notification {
            channel: NotificationChannel::Slack,
            message: "hello".into(),
            recipients: vec![],
        },
        StepType::Wait {
            duration_seconds: 1,
            message: None,
        },
        StepType::Conditional {
            condition: "true".into(),
            true_steps: vec![],
            false_steps: vec![],
        },
    ] {
        let execution = run(&runbook(vec![step.clone()]));
        assert_eq!(execution.status, ExecutionStatus::Failed, "{step:?}");
        assert!(execution.step_results[0].output.is_none(), "{step:?}");
    }
}

#[test]
fn a_variable_is_set() {
    let execution = run(&runbook(vec![variable()]));
    assert_eq!(execution.status, ExecutionStatus::Completed);
    assert_eq!(execution.variables["place"], "here");
}

async fn send(
    state: &Arc<RunbookState>,
    path: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    use tower::util::ServiceExt;
    let request = axum::http::Request::post(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let answer = router(Arc::clone(state)).oneshot(request).await.unwrap();
    let status = answer.status();
    let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

async fn keep(state: &Arc<RunbookState>, runbook: &Runbook) {
    let mut store = state.store.write().await;
    store.runbooks.insert(runbook.id, runbook.clone());
}

#[tokio::test]
async fn a_runbook_with_steps_that_cannot_run_does_not_start() {
    let state = Arc::new(RunbookState::default());
    // The approval comes first: nobody is asked for something that cannot follow.
    let runbook = runbook(vec![approval(), shell()]);
    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id });
    let (status, answer) = send(&state, "/api/runbook/executions", body).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("Shell Command"),
        "{answer}"
    );
    let (_, executions) = ask(&router(state), "GET", "/api/runbook/executions").await;
    assert_eq!(executions, serde_json::json!([]));
}

#[tokio::test]
async fn after_an_approval_the_next_steps_run() {
    let state = Arc::new(RunbookState::default());
    let runbook = runbook(vec![approval(), variable(), approval()]);
    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id });
    let (status, _) = send(&state, "/api/runbook/executions", body).await;
    assert_eq!(status, StatusCode::CREATED);

    for expected in [
        ExecutionStatus::WaitingForApproval,
        ExecutionStatus::Completed,
    ] {
        let waiting = {
            let store = state.store.read().await;
            let mut waiting = store.approval_requests.values();
            waiting
                .find(|a| a.status == ApprovalStatus::Pending)
                .expect("somebody is asked")
                .id
        };
        let path = format!("/api/runbook/approvals/{waiting}/approve");
        let body = serde_json::json!({ "decided_by": "alice" });
        assert_eq!(send(&state, &path, body).await.0, StatusCode::OK);
        let store = state.store.read().await;
        let execution = store.executions.values().next().unwrap();
        assert_eq!(execution.status, expected);
        assert_eq!(execution.variables["place"], "here");
    }
}

#[tokio::test]
async fn nothing_starts_a_runbook_by_itself() {
    let state = Arc::new(RunbookState::default());
    let runbook = runbook(vec![variable()]);
    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id, "trigger_type": "manual" });
    let (status, _) = send(&state, "/api/runbook/triggers", body).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn a_condition_that_nobody_can_judge_does_not_count_as_met() {
    let state = Arc::new(RunbookState::default());
    let mut runbook = runbook(vec![variable()]);
    runbook.steps[0].condition = Some("place == 'elsewhere'".into());
    let execution = run(&runbook);
    assert_eq!(execution.status, ExecutionStatus::Failed);
    assert!(execution.variables.is_empty());

    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id });
    let (status, answer) = send(&state, "/api/runbook/executions", body).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(
        answer["message"].as_str().unwrap().contains("condition"),
        "{answer}"
    );

    // These two need no judge.
    for (condition, expected) in [
        ("true", StepStatus::Completed),
        ("false", StepStatus::Skipped),
    ] {
        runbook.steps[0].condition = Some(condition.into());
        assert_eq!(run(&runbook).step_results[0].status, expected);
    }
}

#[tokio::test]
async fn after_an_approval_the_steps_run_that_were_there_when_somebody_was_asked() {
    let state = Arc::new(RunbookState::default());
    let runbook = runbook(vec![approval(), variable()]);
    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id });
    send(&state, "/api/runbook/executions", body).await;

    let mut changed = runbook.clone();
    changed.steps[1].step_type = StepType::SetVariable {
        name: "place".into(),
        value: "elsewhere".into(),
    };
    keep(&state, &changed).await;
    state.store.write().await.runbooks.remove(&runbook.id);
    let asked = *state
        .store
        .read()
        .await
        .approval_requests
        .keys()
        .next()
        .unwrap();
    let path = format!("/api/runbook/approvals/{asked}/approve");
    let body = serde_json::json!({ "decided_by": "alice" });
    assert_eq!(send(&state, &path, body).await.0, StatusCode::OK);

    let store = state.store.read().await;
    let execution = store.executions.values().next().unwrap();
    assert_eq!(execution.status, ExecutionStatus::Completed);
    assert_eq!(execution.variables["place"], "here");
}

#[tokio::test]
async fn an_approval_that_comes_too_late_changes_nothing() {
    let state = Arc::new(RunbookState::default());
    let runbook = runbook(vec![approval(), variable()]);
    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id });
    send(&state, "/api/runbook/executions", body).await;
    let asked = {
        let mut store = state.store.write().await;
        let request = store.approval_requests.values_mut().next().unwrap();
        request.expires_at = chrono::Utc::now() - chrono::Duration::seconds(1);
        request.id
    };
    let path = format!("/api/runbook/approvals/{asked}/approve");
    let body = serde_json::json!({ "decided_by": "alice" });
    assert_eq!(send(&state, &path, body).await.0, StatusCode::CONFLICT);
    let store = state.store.read().await;
    assert_eq!(
        store.approval_requests[&asked].status,
        ApprovalStatus::Expired
    );
    let execution = store.executions.values().next().unwrap();
    assert!(execution.variables.is_empty());
    assert_eq!(execution.status, ExecutionStatus::Failed);
}

#[tokio::test]
async fn a_run_that_has_ended_is_not_cancelled() {
    let mut execution = run(&runbook(vec![variable()]));
    assert!(!cancel_execution(&mut execution));
    assert_eq!(execution.status, ExecutionStatus::Completed);

    let state = Arc::new(RunbookState::default());
    let path = format!("/api/runbook/executions/{}", execution.id);
    state
        .store
        .write()
        .await
        .executions
        .insert(execution.id, execution);
    let (status, _) = ask(&router(state), "DELETE", &path).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// Who says no after somebody has cancelled the run does not make another end
/// of it.
#[tokio::test]
async fn a_no_that_comes_after_the_end_changes_nothing() {
    let state = Arc::new(RunbookState::default());
    let runbook = runbook(vec![approval(), variable()]);
    keep(&state, &runbook).await;
    let body = serde_json::json!({ "runbook_id": runbook.id });
    send(&state, "/api/runbook/executions", body).await;
    let (run, asked) = {
        let store = state.store.read().await;
        let run = *store.executions.keys().next().unwrap();
        (run, *store.approval_requests.keys().next().unwrap())
    };
    let path = format!("/api/runbook/executions/{run}");
    assert_eq!(
        ask(&router(Arc::clone(&state)), "DELETE", &path).await.0,
        200
    );
    let ended = state.store.read().await.executions[&run].completed_at;

    let path = format!("/api/runbook/approvals/{asked}/reject");
    let body = serde_json::json!({ "decided_by": "alice" });
    let (status, _) = send(&state, &path, body).await;
    let store = state.store.read().await;
    assert_eq!(store.executions[&run].status, ExecutionStatus::Cancelled);
    assert_eq!(store.executions[&run].completed_at, ended);
    assert_eq!(status, StatusCode::CONFLICT);
}
