// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the kubelet says about a pod, and how that gets into the object of
//! the apiserver without taking away what others wrote there.

use super::compute;
use super::state::{
    crash_loop, decide, incomplete_init_containers, init_containers, is_initialized, is_sidecar,
    runs_again, ContainerState, End, InstanceState, PodState, Waiting,
};
use chrono::{DateTime, SecondsFormat, Utc};
use k8s_openapi::api::core::v1::{Container, Pod};
use serde_json::{json, Value};
use std::net::IpAddr;

/// How the ids of the containers here begin in a status.
pub const ID_PREFIX: &str = "cave://";

/// What a status has besides the pod itself.
pub struct About {
    /// The addresses of this node.
    pub host_ips: Vec<IpAddr>,
    pub now: DateTime<Utc>,
}

pub fn time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The status of a pod with everything the kubelet has to say. What is not
/// the case is `null`, so that it goes away where it was.
pub fn of_pod(pod: &Pod, state: &PodState, about: &About) -> Value {
    let Some(spec) = pod.spec.as_ref() else {
        return json!({});
    };
    let phase = phase(pod, state, about.now);
    let containers = |list: Vec<&Container>| -> Value {
        let all = list
            .into_iter()
            .map(|c| container(pod, state, c, about.now));
        let all: Vec<Value> = all.collect();
        if all.is_empty() {
            Value::Null
        } else {
            Value::Array(all)
        }
    };
    let ips = |ips: &[IpAddr]| -> Value {
        match ips {
            [] => Value::Null,
            ips => ips.iter().map(|ip| json!({"ip": ip.to_string()})).collect(),
        }
    };
    let first = |ips: &[IpAddr]| ips.first().map(|ip| ip.to_string());
    let host_network = spec.host_network == Some(true);
    let pod_ips = match host_network && state.sandbox.is_some() {
        true => &about.host_ips,
        false => &state.ips,
    };
    let conditions = conditions(pod, state, phase, about.now);
    let end = state.end.as_ref();
    json!({
        "phase": phase,
        "reason": end.map(|end| &end.reason),
        "message": end.map(|end| &end.message),
        "conditions": conditions,
        "startTime": state.started_at.map(time),
        "hostIP": first(&about.host_ips),
        "hostIPs": ips(&about.host_ips),
        "podIP": first(pod_ips),
        "podIPs": ips(pod_ips),
        "qosClass": compute::qos_class(pod),
        "observedGeneration": pod.metadata.generation,
        "containerStatuses": containers(spec.containers.iter().collect()),
        "initContainerStatuses": containers(init_containers(spec).collect()),
    })
}

/// `getPhase` of `pkg/kubelet/kubelet_pods.go`.
fn phase(pod: &Pod, state: &PodState, now: DateTime<Utc>) -> &'static str {
    let Some(spec) = pod.spec.as_ref() else {
        return "Pending";
    };
    // One that is being made may run in a moment.
    if !state.any_running() && !state.any_starting() {
        if state.end.is_some() {
            return "Failed";
        }
        if let Some(phase) = decide(pod, state, now).finished {
            return phase;
        }
        if state.deleted || state.over {
            let mut codes = spec.containers.iter().map(|container| {
                let known = state.get(&container.name);
                known.and_then(ContainerState::end).map(|end| end.exit_code)
            });
            let good = codes.all(|code| code == Some(0));
            return if good { "Succeeded" } else { "Failed" };
        }
    }
    let began = |container: &Container| {
        let known = state.get(&container.name);
        known.is_some_and(|known| {
            let ran = |i: &super::state::Instance| !matches!(i.state, InstanceState::Created);
            known.instances.iter().any(ran)
        })
    };
    let initialized = is_initialized(spec, state) || state.sandbox.is_none();
    match initialized && spec.containers.iter().all(began) {
        true => "Running",
        false if state.is_ending() && state.any_running() => "Running",
        false => "Pending",
    }
}

fn container(pod: &Pod, state: &PodState, container: &Container, now: DateTime<Utc>) -> Value {
    let nothing = ContainerState::default();
    let known = state.get(&container.name).unwrap_or(&nothing);
    let spec = pod.spec.as_ref();
    let is_init = spec.is_some_and(|s| init_containers(s).any(|c| c.name == container.name));
    let initialized = spec.is_some_and(|spec| is_initialized(spec, state));

    let creating = || match is_init || initialized {
        true => Waiting::new("ContainerCreating", ""),
        false => Waiting::new("PodInitializing", ""),
    };
    let waiting = known.waiting.clone();
    let mut before = known.instances.iter().rev().skip(1);
    let mut last = before.find_map(|instance| match &instance.state {
        InstanceState::Ended(end) => Some(terminated(end, &instance.id.to_string())),
        _ => None,
    });
    let current = known.current();
    let now_state = match current.map(|instance| (&instance.state, instance)) {
        None | Some((InstanceState::Created, _)) => {
            waiting_value(&waiting.unwrap_or_else(creating))
        }
        Some((InstanceState::Running { since }, _)) => {
            json!({"running": {"startedAt": time(*since)}})
        }
        Some((InstanceState::Ended(end), instance)) => {
            let ended = terminated(end, &instance.id.to_string());
            let again = spec.is_some_and(|spec| runs_again(spec, state, container, end.exit_code));
            let is_old = state
                .sandbox
                .is_some_and(|sandbox| sandbox != instance.sandbox);
            let why = match (again, is_old && !state.is_ending()) {
                (_, true) => Some(waiting.unwrap_or_else(creating)),
                (true, _) => waiting.or_else(|| crash_loop(pod, container, known, now)),
                _ => None,
            };
            match why {
                Some(why) => {
                    last = Some(ended);
                    waiting_value(&why)
                }
                None => ended,
            }
        }
    };
    let completed =
        is_init && !is_sidecar(container) && known.end().is_some_and(|end| end.exit_code == 0);
    // One that has to end first is never ready before.
    let running = known.is_running() && !(is_init && !is_sidecar(container));
    json!({
        "name": container.name,
        "image": current.map_or(container.image.as_deref().unwrap_or(""), |i| &i.image),
        "imageID": current.map_or("", |i| &i.image_id),
        "containerID": current.map(|i| format!("{ID_PREFIX}{}", i.id)),
        "ready": completed || (running && known.ready),
        "started": running && known.started,
        "restartCount": current.map_or(0, |i| i.attempt),
        "state": now_state,
        "lastState": last.unwrap_or_else(|| json!({})),
    })
}

fn waiting_value(why: &Waiting) -> Value {
    let mut waiting = json!({"reason": why.reason});
    if !why.message.is_empty() {
        waiting["message"] = json!(why.message);
    }
    json!({"waiting": waiting})
}

fn terminated(end: &End, id: &str) -> Value {
    let mut value = json!({
        "exitCode": end.exit_code,
        "reason": end.reason,
        "startedAt": end.started_at.map(time),
        "finishedAt": time(end.finished_at),
        "containerID": format!("{ID_PREFIX}{id}"),
    });
    if let Some(message) = end.message.as_ref().filter(|message| !message.is_empty()) {
        value["message"] = json!(message);
    }
    if let Some(signal) = end.signal {
        value["signal"] = json!(signal);
    }
    json!({"terminated": value})
}

/// The conditions of a pod (`pkg/kubelet/status/generate.go`).
fn conditions(pod: &Pod, state: &PodState, phase: &str, now: DateTime<Utc>) -> Value {
    let Some(spec) = pod.spec.as_ref() else {
        return json!([]);
    };
    let generation = pod.metadata.generation;
    let make = |kind: &str, problem: Option<(&str, String)>, good: Option<&str>| {
        let mut made = json!({
            "type": kind,
            "status": if problem.is_none() { "True" } else { "False" },
            "lastProbeTime": null,
            "lastTransitionTime": time(now),
        });
        if let Some(generation) = generation {
            made["observedGeneration"] = json!(generation);
        }
        if let Some(reason) = problem.as_ref().map(|(reason, _)| *reason).or(good) {
            made["reason"] = json!(reason);
        }
        if let Some((_, message)) = problem.filter(|(_, message)| !message.is_empty()) {
            made["message"] = json!(message);
        }
        made
    };
    let is_ready = |container: &&Container| {
        let known = state.get(&container.name);
        !known.is_some_and(|known| known.is_running() && known.ready)
    };
    let sidecars = init_containers(spec).filter(|c| is_sidecar(c));
    let unready = sidecars.chain(&spec.containers).filter(is_ready);
    let unready: Vec<String> = unready.map(|c| c.name.clone()).collect();
    let containers = match phase {
        "Succeeded" => Some(("PodCompleted", String::new())),
        "Failed" => Some(("PodFailed", String::new())),
        _ if unready.is_empty() => None,
        _ => {
            let names = unready.join(" ");
            let why = format!("containers with unready status: [{names}]");
            Some(("ContainersNotReady", why))
        }
    };
    let ready = containers.clone().or_else(|| {
        let why = closed_gates(pod);
        (!why.is_empty()).then(|| ("ReadinessGatesNotReady", why.join(", ")))
    });
    let incomplete = incomplete_init_containers(spec, state);
    let initialized = match phase {
        "Succeeded" => None,
        _ if is_initialized(spec, state) => None,
        _ => {
            let names = incomplete.join(" ");
            let why = format!("containers with incomplete status: [{names}]");
            Some(("ContainersNotInitialized", why))
        }
    };
    let has_sandbox = match state.sandbox.filter(|_| !state.released) {
        Some(_) => None,
        None => Some(("", String::new())),
    };
    let mut started = make("PodReadyToStartContainers", has_sandbox, None);
    if started["reason"] == "" {
        started.as_object_mut().map(|made| made.remove("reason"));
    }
    let completed = (phase == "Succeeded").then_some("PodCompleted");
    let mut all = vec![
        started,
        make("Initialized", initialized, completed),
        make("Ready", ready, None),
        make("ContainersReady", containers, None),
        make("PodScheduled", None, None),
    ];
    if let Some(end) = state.end.as_ref().filter(|end| end.reason == "Evicted") {
        let mut made = make("DisruptionTarget", None, Some("TerminationByKubelet"));
        made["message"] = json!(end.message);
        all.push(made);
    }
    Value::Array(all)
}

/// The readiness gates nobody opened yet.
fn closed_gates(pod: &Pod) -> Vec<String> {
    let status = pod.status.as_ref();
    let conditions = status.and_then(|status| status.conditions.as_ref());
    let gates = pod.spec.iter().flat_map(|spec| &spec.readiness_gates);
    let gates = gates.flatten().filter_map(|gate| {
        let kind = &gate.condition_type;
        let found = conditions.into_iter().flatten().find(|c| c.type_ == *kind);
        match found.map(|condition| condition.status.as_str()) {
            Some("True") => None,
            Some(status) => Some(format!(
                "the status of pod readiness gate {kind:?} is not \"True\", but {status}"
            )),
            None => Some(format!(
                "corresponding condition of pod readiness gate {kind:?} does not exist."
            )),
        }
    });
    gates.collect()
}

/// The merge patch (RFC 7386) that brings `live`, the pod as the apiserver
/// has it, to the status `ours`. `None` if there is nothing to change.
///
/// It names the version of the object it was made for: if somebody wrote in
/// between, the apiserver refuses it, and it is made again. A list is only
/// replaced as a whole in a merge patch, so the conditions of others are in
/// it as they are.
pub fn patch(live: &Value, ours: &Value) -> Option<Value> {
    let there = &live["status"];
    let is_over = matches!(there["phase"].as_str(), Some("Failed" | "Succeeded"));
    let mut changed = serde_json::Map::new();
    for (name, value) in ours.as_object()? {
        let value = match name.as_str() {
            // What is over does not begin again.
            "phase" | "reason" | "message" if is_over => continue,
            "conditions" => merged_conditions(&there["conditions"], value),
            _ => value.clone(),
        };
        if without_nulls(&there[name]) != without_nulls(&value) {
            changed.insert(name.clone(), value);
        }
    }
    if changed.is_empty() {
        return None;
    }
    let meta = &live["metadata"];
    Some(json!({
        "metadata": {"uid": meta["uid"], "resourceVersion": meta["resourceVersion"]},
        "status": changed
    }))
}

/// `null` and a member that is missing are the same.
fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(members) => {
            let members = members.iter().filter(|(_, value)| !value.is_null());
            let members = members.map(|(name, value)| (name.clone(), without_nulls(value)));
            Value::Object(members.collect())
        }
        Value::Array(items) => items.iter().map(without_nulls).collect(),
        value => value.clone(),
    }
}

fn merged_conditions(there: &Value, ours: &Value) -> Value {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut merged = list(there);
    for mut condition in list(ours) {
        let kind = condition["type"].clone();
        let Some(old) = merged.iter_mut().find(|c| c["type"] == kind) else {
            merged.push(condition);
            continue;
        };
        if kind == "PodScheduled" {
            // The scheduler wrote that.
            continue;
        }
        if old["status"] == condition["status"] && !old["lastTransitionTime"].is_null() {
            condition["lastTransitionTime"] = old["lastTransitionTime"].clone();
        }
        *old = condition;
    }
    Value::Array(merged)
}
