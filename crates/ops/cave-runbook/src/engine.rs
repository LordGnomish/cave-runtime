// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Runbook execution engine — sequential, parallel, conditional steps.
use crate::models::*;
use chrono::Utc;
use std::collections::HashMap;
use uuid::Uuid;

/// Create a new execution for a runbook.
pub fn create_execution(
    runbook: &Runbook,
    triggered_by: &str,
    trigger_type: TriggerType,
    parameters: HashMap<String, serde_json::Value>,
) -> Execution {
    let step_results = runbook
        .steps
        .iter()
        .map(|s| StepResult {
            step_id: s.id.clone(),
            step_name: s.name.clone(),
            status: StepStatus::Pending,
            output: None,
            error: None,
            logs: vec![],
            started_at: None,
            completed_at: None,
            retry_count: 0,
        })
        .collect();

    Execution {
        id: Uuid::new_v4(),
        runbook_id: runbook.id,
        runbook_name: runbook.name.clone(),
        steps: runbook.steps.clone(),
        status: ExecutionStatus::Running,
        triggered_by: triggered_by.to_string(),
        trigger_type,
        parameters,
        step_results,
        current_step: runbook.steps.first().map(|s| s.id.clone()),
        variables: HashMap::new(),
        started_at: Some(Utc::now()),
        completed_at: None,
        created_at: Utc::now(),
    }
}

/// Why this step cannot run, if it cannot.
pub fn not_there_yet(step: &Step) -> Option<String> {
    if !matches!(step.condition.as_deref(), None | Some("true" | "false")) {
        return Some("steps with a condition other than true and false are not there yet".into());
    }
    match &step.step_type {
        StepType::ManualApproval { .. } | StepType::SetVariable { .. } => None,
        _ => Some(format!(
            "steps of the kind \"{}\" are not there yet",
            crate::steps::step_type_name(step)
        )),
    }
}

/// Runs a step, or says why not. `variables` are those of the execution.
fn run_step(
    step: &Step,
    parameters: &HashMap<String, serde_json::Value>,
    variables: &mut HashMap<String, serde_json::Value>,
) -> StepResult {
    let now = Utc::now();
    let error = not_there_yet(step);
    let (status, output) = match &step.step_type {
        _ if error.is_some() => (StepStatus::Failed, None),
        StepType::ManualApproval {
            message, approvers, ..
        } => (
            StepStatus::WaitingForApproval,
            Some(serde_json::json!({
                "message": resolve_template(message, parameters),
                "approvers": approvers,
            })),
        ),
        StepType::SetVariable { name, value } => {
            variables.insert(name.clone(), value.clone());
            (
                StepStatus::Completed,
                Some(serde_json::json!({ "variable": name, "value": value })),
            )
        }
        _ => (StepStatus::Failed, None),
    };
    let line = match (&error, &status) {
        (Some(why), _) => format!("Step '{}' did not run: {why}", step.name),
        (None, StepStatus::WaitingForApproval) => format!("Step '{}' waits", step.name),
        (None, _) => format!("Step '{}' is done", step.name),
    };
    StepResult {
        step_id: step.id.clone(),
        step_name: step.name.clone(),
        completed_at: (status != StepStatus::WaitingForApproval).then_some(now),
        status,
        output,
        error,
        logs: vec![format!("[{}] {line}", now.to_rfc3339())],
        started_at: Some(now),
        retry_count: 0,
    }
}

/// Runs the steps that are still pending, one after the other, up to the next
/// approval.
pub fn run_execution(execution: &mut Execution) {
    for step in execution.steps.clone() {
        let Some(at) = execution
            .step_results
            .iter()
            .position(|r| r.step_id == step.id && r.status == StepStatus::Pending)
        else {
            continue;
        };
        if step.condition.as_deref() == Some("false") {
            execution.step_results[at].status = StepStatus::Skipped;
            continue;
        }

        execution.current_step = Some(step.id.clone());
        let result = run_step(&step, &execution.parameters, &mut execution.variables);
        let status = result.status.clone();
        execution.step_results[at] = result;

        if status == StepStatus::Failed && step.on_failure == FailureAction::Stop {
            execution.status = ExecutionStatus::Failed;
            execution.completed_at = Some(Utc::now());
            return;
        }
        if status == StepStatus::WaitingForApproval {
            execution.status = ExecutionStatus::WaitingForApproval;
            return;
        }
    }

    if execution.status == ExecutionStatus::Running {
        execution.status = ExecutionStatus::Completed;
        execution.completed_at = Some(Utc::now());
    }
}

fn resolve_template(template: &str, params: &HashMap<String, serde_json::Value>) -> String {
    let mut result = template.to_string();
    for (key, value) in params {
        let placeholder = format!("{{{{{}}}}}", key);
        let replacement = match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        result = result.replace(&placeholder, &replacement);
    }
    result
}

/// Cancels an execution. `false` if it has ended already.
pub fn cancel_execution(execution: &mut Execution) -> bool {
    if execution.completed_at.is_some() {
        return false;
    }
    execution.status = ExecutionStatus::Cancelled;
    execution.completed_at = Some(Utc::now());
    for step in execution.step_results.iter_mut() {
        if step.status == StepStatus::Pending {
            step.status = StepStatus::Skipped;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::builtin_templates;

    #[test]
    fn test_create_execution() {
        let templates = builtin_templates();
        let runbook = &templates[0];
        let exec = create_execution(runbook, "admin", TriggerType::Manual, HashMap::new());
        assert_eq!(exec.status, ExecutionStatus::Running);
        assert_eq!(exec.step_results.len(), runbook.steps.len());
    }

    #[test]
    fn test_run_execution() {
        let templates = builtin_templates();
        let runbook = templates
            .into_iter()
            .find(|r| r.name == "Pod Restart")
            .unwrap_or_else(|| Runbook {
                id: Uuid::new_v4(),
                name: "Test".to_string(),
                description: "".to_string(),
                version: "1.0".to_string(),
                tags: vec![],
                parameters: vec![],
                steps: vec![Step {
                    id: "step-1".to_string(),
                    name: "Wait".to_string(),
                    step_type: StepType::Wait {
                        duration_seconds: 1,
                        message: None,
                    },
                    description: "".to_string(),
                    condition: None,
                    depends_on: vec![],
                    timeout_seconds: 30,
                    retry_count: 0,
                    continue_on_error: false,
                    on_failure: FailureAction::Stop,
                }],
                timeout_seconds: 300,
                on_failure: FailureAction::Stop,
                is_template: false,
                created_by: "system".to_string(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            });
        let mut exec = create_execution(&runbook, "test", TriggerType::Manual, HashMap::new());
        run_execution(&mut exec);
        // Its first step is a command, and no command runs yet.
        assert_eq!(exec.status, ExecutionStatus::Failed);
    }

    #[test]
    fn test_resolve_template() {
        let mut params = HashMap::new();
        params.insert("namespace".to_string(), serde_json::json!("production"));
        let result = resolve_template("kubectl get pods -n {{namespace}}", &params);
        assert_eq!(result, "kubectl get pods -n production");
    }

    #[test]
    fn test_cancel_execution() {
        let templates = builtin_templates();
        let runbook = &templates[0];
        let mut exec = create_execution(runbook, "admin", TriggerType::Manual, HashMap::new());
        assert!(cancel_execution(&mut exec));
        assert_eq!(exec.status, ExecutionStatus::Cancelled);
    }
}
