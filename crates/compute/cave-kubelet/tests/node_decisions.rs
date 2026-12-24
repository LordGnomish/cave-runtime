// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the kubelet decides about a pod, with a clock of the test: which
//! container is started when, and what is said about it.
//!
//! The expectations are those of kubernetes/kubernetes v1.36.0,
//! `pkg/kubelet/kuberuntime/kuberuntime_manager.go` (`computePodActions`,
//! `doBackOff`), `pkg/kubelet/kubelet_pods.go` (`getPhase`,
//! `convertToAPIContainerStatuses`), `pkg/kubelet/status/generate.go` and
//! `pkg/kubelet/qos/policy.go`.

use cave_kubelet::node::compute::{self, Limits};
use cave_kubelet::node::names;
use cave_kubelet::node::quantity;
use cave_kubelet::node::state::{decide, End, Instance, InstanceState, PodEnd, PodState, Waiting};
use cave_kubelet::node::status::{self, About};
use chrono::{DateTime, Duration, TimeZone, Utc};
use k8s_openapi::api::core::v1::Pod;
use serde_json::{json, Value};
use uuid::Uuid;

fn at(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + seconds, 0).unwrap()
}

fn pod(spec: Value) -> Pod {
    serde_json::from_value(json!({
        "metadata": {"name": "web", "namespace": "shop", "uid": "u-1", "generation": 3},
        "spec": spec
    }))
    .unwrap()
}

/// A pod in a sandbox, and the hand that plays the engine.
struct Scene {
    pod: Pod,
    state: PodState,
}

impl Scene {
    fn new(spec: Value) -> Self {
        let state = PodState {
            sandbox: Some(Uuid::new_v4()),
            started_at: Some(at(0)),
            ..Default::default()
        };
        Self {
            pod: pod(spec),
            state,
        }
    }

    fn next(&self, now: i64) -> Option<String> {
        decide(&self.pod, &self.state, at(now)).start
    }

    fn wake(&self, now: i64) -> Option<i64> {
        let wake = decide(&self.pod, &self.state, at(now)).wake?;
        Some((wake - at(0)).num_seconds())
    }

    fn finished(&self, now: i64) -> Option<&'static str> {
        decide(&self.pod, &self.state, at(now)).finished
    }

    fn start(&mut self, name: &str, now: i64) {
        let sandbox = self.state.sandbox.unwrap();
        let container = self.state.container(name);
        container.note_start(at(now));
        let attempt = container.next_attempt();
        container.push(Instance {
            id: Uuid::new_v4(),
            attempt,
            sandbox,
            image: "example.org/app:v1".into(),
            image_id: "example.org/app@sha256:00".into(),
            state: InstanceState::Running { since: at(now) },
        });
        container.started = true;
        container.ready = true;
    }

    fn end(&mut self, name: &str, code: i32, now: i64) {
        let container = self.state.container(name);
        container.ready = false;
        container.started = false;
        let current = container.instances.last_mut().unwrap();
        let InstanceState::Running { since } = current.state else {
            panic!("{name} does not run")
        };
        current.state = InstanceState::Ended(End {
            exit_code: code,
            signal: None,
            reason: if code == 0 { "Completed" } else { "Error" }.into(),
            message: None,
            started_at: Some(since),
            finished_at: at(now),
        });
    }

    fn status(&self, now: i64) -> Value {
        let about = About {
            host_ips: vec!["192.0.2.10".parse().unwrap()],
            now: at(now),
        };
        status::of_pod(&self.pod, &self.state, &about)
    }

    fn phase(&self, now: i64) -> String {
        self.status(now)["phase"].as_str().unwrap().to_string()
    }

    fn condition(&self, kind: &str, now: i64) -> Value {
        let status = self.status(now);
        let conditions = status["conditions"].as_array().unwrap();
        let found = conditions.iter().find(|c| c["type"] == kind);
        found.unwrap_or_else(|| panic!("no {kind}")).clone()
    }
}

fn two() -> Value {
    json!({"containers": [
        {"name": "a", "image": "example.org/app:v1"},
        {"name": "b", "image": "example.org/app:v1"}
    ]})
}

// ── the order ───────────────────────────────────────────────────────────────

#[test]
fn nothing_is_started_without_a_sandbox() {
    let mut scene = Scene::new(two());
    scene.state.sandbox = None;
    assert_eq!(scene.next(0), None);
    assert_eq!(scene.phase(0), "Pending");
}

#[test]
fn containers_are_started_one_after_the_other() {
    let mut scene = Scene::new(two());
    assert_eq!(scene.next(0).as_deref(), Some("a"));
    scene.state.container("a").starting = true;
    assert_eq!(scene.next(0), None, "one at a time");
    scene.state.container("a").starting = false;
    scene.start("a", 0);
    assert_eq!(scene.next(0).as_deref(), Some("b"));
    scene.start("b", 0);
    assert_eq!(scene.next(0), None);
    assert_eq!(scene.finished(0), None);
}

#[test]
fn init_containers_run_to_their_end_before_the_next() {
    let mut spec = two();
    spec["initContainers"] = json!([
        {"name": "one", "image": "i"}, {"name": "two", "image": "i"}
    ]);
    let mut scene = Scene::new(spec);
    assert_eq!(scene.next(0).as_deref(), Some("one"));
    scene.start("one", 0);
    assert_eq!(scene.next(1), None);
    assert_eq!(scene.phase(1), "Pending");
    let status = scene.status(1);
    let waiting = &status["containerStatuses"][0]["state"]["waiting"];
    assert_eq!(waiting["reason"], "PodInitializing");
    let condition = scene.condition("Initialized", 1);
    assert_eq!(condition["reason"], "ContainersNotInitialized");
    assert_eq!(
        condition["message"],
        "containers with incomplete status: [one two]"
    );
    scene.end("one", 0, 2);
    assert_eq!(scene.next(2).as_deref(), Some("two"));
    scene.start("two", 2);
    scene.end("two", 0, 3);
    assert_eq!(scene.next(3).as_deref(), Some("a"));
    assert_eq!(scene.condition("Initialized", 3)["status"], "True");
    let status = scene.status(3);
    assert_eq!(status["initContainerStatuses"][0]["ready"], true);
}

#[test]
fn a_failed_init_container_is_tried_again_or_ends_the_pod() {
    let mut spec = two();
    spec["initContainers"] = json!([{"name": "one", "image": "i"}]);
    let mut scene = Scene::new(spec.clone());
    scene.start("one", 0);
    scene.end("one", 1, 1);
    assert_eq!(scene.next(1).as_deref(), Some("one"));
    assert_eq!(scene.phase(1), "Pending");

    spec["restartPolicy"] = json!("Never");
    let mut scene = Scene::new(spec);
    scene.start("one", 0);
    scene.end("one", 1, 1);
    assert_eq!(scene.next(1), None);
    assert_eq!(scene.finished(1), Some("Failed"));
    assert_eq!(scene.phase(1), "Failed");
}

#[test]
fn a_sidecar_runs_as_long_as_the_containers_and_no_longer() {
    let mut spec = two();
    spec["restartPolicy"] = json!("Never");
    spec["initContainers"] = json!([
        {"name": "side", "image": "i", "restartPolicy": "Always"},
        {"name": "after", "image": "i"}
    ]);
    let mut scene = Scene::new(spec);
    assert_eq!(scene.next(0).as_deref(), Some("side"));
    scene.start("side", 0);
    // Its startup probe has to succeed first.
    scene.state.container("side").started = false;
    assert_eq!(scene.next(0), None);
    scene.state.container("side").started = true;
    assert_eq!(scene.next(0).as_deref(), Some("after"));
    scene.start("after", 0);
    scene.end("after", 0, 1);
    scene.start("a", 1);
    scene.start("b", 1);
    // It is started again whatever the pod wants for the others.
    scene.end("side", 1, 2);
    assert_eq!(scene.next(2).as_deref(), Some("side"));
    scene.start("side", 2);
    assert_eq!(scene.next(3), None);
    scene.end("a", 0, 4);
    assert_eq!(scene.finished(4), None);
    scene.end("b", 0, 5);
    // The sidecar still runs: the pod is done, and its end follows.
    assert_eq!(scene.finished(5), Some("Succeeded"));
    assert_eq!(scene.phase(5), "Running");
    scene.end("side", 143, 6);
    assert_eq!(scene.next(6), None);
    assert_eq!(scene.phase(6), "Succeeded");
}

#[test]
fn a_new_sandbox_begins_from_the_start() {
    let mut spec = two();
    spec["initContainers"] = json!([{"name": "one", "image": "i"}]);
    let mut scene = Scene::new(spec);
    scene.start("one", 0);
    scene.end("one", 0, 1);
    scene.start("a", 1);
    scene.start("b", 1);
    scene.end("a", 137, 2);
    scene.end("b", 137, 2);
    scene.state.sandbox = Some(Uuid::new_v4());
    assert_eq!(scene.next(3).as_deref(), Some("one"));
    scene.start("one", 3);
    scene.end("one", 0, 4);
    assert_eq!(scene.next(4).as_deref(), Some("a"));
    scene.start("a", 4);
    let status = scene.status(4);
    assert_eq!(status["containerStatuses"][0]["restartCount"], 1);
}

// ── starting again ──────────────────────────────────────────────────────────

#[test]
fn the_pauses_double_up_to_five_minutes() {
    let mut scene = Scene::new(json!({"containers": [{"name": "a", "image": "i"}]}));
    let mut now = 0;
    let mut pauses = Vec::new();
    for _ in 0..8 {
        scene.start("a", now);
        now += 1;
        scene.end("a", 1, now);
        match scene.next(now) {
            Some(_) => pauses.push(0),
            None => {
                let wake = scene.wake(now).unwrap();
                pauses.push(wake - now);
                assert_eq!(scene.next(wake - 1), None);
                assert_eq!(scene.next(wake).as_deref(), Some("a"));
                now = wake;
            }
        }
    }
    assert_eq!(pauses, [0, 10, 20, 40, 80, 160, 300, 300]);
}

#[test]
fn after_ten_minutes_the_pauses_begin_again() {
    let mut scene = Scene::new(json!({"containers": [{"name": "a", "image": "i"}]}));
    scene.start("a", 0);
    scene.end("a", 1, 1);
    scene.start("a", 1);
    scene.end("a", 1, 2);
    assert_eq!(scene.wake(2), Some(12));
    scene.start("a", 12);
    scene.end("a", 1, 12 + 601);
    assert_eq!(scene.next(12 + 601).as_deref(), Some("a"));
    scene.start("a", 613);
    scene.end("a", 1, 614);
    assert_eq!(scene.wake(614), Some(624));
}

#[test]
fn a_pause_is_shown_as_crash_loop() {
    let mut scene = Scene::new(json!({"containers": [{"name": "a", "image": "i"}]}));
    scene.start("a", 0);
    scene.end("a", 7, 1);
    let ended = scene.status(1);
    let ended = &ended["containerStatuses"][0];
    assert_eq!(ended["state"]["terminated"]["exitCode"], 7);
    assert_eq!(ended["state"]["terminated"]["reason"], "Error");
    scene.start("a", 1);
    scene.end("a", 8, 2);
    let status = scene.status(3);
    assert_eq!(status["phase"], "Running");
    let a = &status["containerStatuses"][0];
    let waiting = &a["state"]["waiting"];
    assert_eq!(waiting["reason"], "CrashLoopBackOff");
    assert_eq!(
        waiting["message"],
        "back-off 10s restarting failed container=a pod=web_shop(u-1)"
    );
    assert_eq!(a["lastState"]["terminated"]["exitCode"], 8);
    assert_eq!(
        (&a["restartCount"], &a["ready"]),
        (&json!(1), &json!(false))
    );
}

#[test]
fn the_restart_policy_says_who_is_started_again() {
    for (policy, code, again, phase) in [
        ("Always", 0, true, "Running"),
        ("Always", 1, true, "Running"),
        ("OnFailure", 0, false, "Succeeded"),
        ("OnFailure", 1, true, "Running"),
        ("Never", 0, false, "Succeeded"),
        ("Never", 1, false, "Failed"),
    ] {
        let mut scene = Scene::new(json!({
            "restartPolicy": policy, "containers": [{"name": "a", "image": "i"}]
        }));
        scene.start("a", 0);
        scene.end("a", code, 1);
        assert_eq!(scene.next(1).is_some(), again, "{policy} {code}");
        assert_eq!(scene.phase(1), phase, "{policy} {code}");
        assert_eq!(scene.finished(1).is_some(), !again);
    }
}

#[test]
fn a_container_can_have_a_policy_and_rules_of_its_own() {
    let mut scene = Scene::new(json!({
        "restartPolicy": "Never",
        "containers": [
            {"name": "a", "image": "i", "restartPolicy": "Never", "restartPolicyRules": [
                {"action": "Restart", "exitCodes": {"operator": "In", "values": [42]}}
            ]},
            {"name": "b", "image": "i", "restartPolicy": "OnFailure"}
        ]
    }));
    scene.start("a", 0);
    scene.start("b", 0);
    scene.end("a", 42, 1);
    assert_eq!(scene.next(1).as_deref(), Some("a"));
    scene.start("a", 1);
    scene.end("a", 1, 2);
    assert_eq!(scene.next(20), None);
    scene.end("b", 1, 21);
    assert_eq!(scene.next(21).as_deref(), Some("b"));
}

#[test]
fn a_problem_waits_for_its_time_and_holds_up_nobody_else() {
    let mut scene = Scene::new(two());
    let a = scene.state.container("a");
    a.waiting = Some(Waiting::new("ImagePullBackOff", "Back-off pulling image"));
    a.retry_at = Some(at(10));
    assert_eq!(scene.next(1).as_deref(), Some("b"));
    scene.start("b", 1);
    assert_eq!(scene.next(9), None);
    assert_eq!(scene.wake(9), Some(10));
    assert_eq!(scene.next(10).as_deref(), Some("a"));
    let status = scene.status(9);
    assert_eq!(status["phase"], "Pending");
    let waiting = &status["containerStatuses"][0]["state"]["waiting"];
    assert_eq!(waiting["reason"], "ImagePullBackOff");
}

// ── what is said ────────────────────────────────────────────────────────────

#[test]
fn a_pod_that_runs_is_ready_when_all_are() {
    let mut scene = Scene::new(two());
    scene.state.ips = vec!["10.42.0.2".parse().unwrap(), "fd42::2".parse().unwrap()];
    scene.start("a", 1);
    scene.start("b", 1);
    let status = scene.status(2);
    assert_eq!(status["phase"], "Running");
    assert_eq!(status["podIP"], "10.42.0.2");
    let ips = json!([{"ip": "10.42.0.2"}, {"ip": "fd42::2"}]);
    assert_eq!(status["podIPs"], ips);
    assert_eq!(status["hostIP"], "192.0.2.10");
    assert_eq!(status["startTime"], "2023-11-14T22:13:20Z");
    assert_eq!(status["qosClass"], "BestEffort");
    assert_eq!(status["observedGeneration"], 3);
    let a = &status["containerStatuses"][0];
    assert_eq!(a["state"]["running"]["startedAt"], "2023-11-14T22:13:21Z");
    assert_eq!((&a["ready"], &a["started"]), (&json!(true), &json!(true)));
    let id = a["containerID"].as_str().unwrap();
    assert!(id.starts_with("cave://"), "{id}");
    assert_eq!(a["imageID"], "example.org/app@sha256:00");
    for kind in ["Ready", "ContainersReady", "Initialized", "PodScheduled"] {
        assert_eq!(scene.condition(kind, 2)["status"], "True", "{kind}");
    }
    scene.state.container("b").ready = false;
    let ready = scene.condition("Ready", 3);
    assert_eq!(ready["status"], "False");
    assert_eq!(ready["reason"], "ContainersNotReady");
    let message = "containers with unready status: [b]";
    assert_eq!(ready["message"], message);
}

#[test]
fn readiness_gates_count_for_ready_and_not_for_the_containers() {
    let mut spec = two();
    spec["readinessGates"] = json!([{"conditionType": "example.org/gate"}]);
    let mut scene = Scene::new(spec);
    scene.start("a", 0);
    scene.start("b", 0);
    assert_eq!(scene.condition("ContainersReady", 1)["status"], "True");
    let ready = scene.condition("Ready", 1);
    assert_eq!(ready["reason"], "ReadinessGatesNotReady");
    let status = json!({"conditions": [{"type": "example.org/gate", "status": "True"}]});
    scene.pod.status = serde_json::from_value(status).unwrap();
    assert_eq!(scene.condition("Ready", 1)["status"], "True");
}

#[test]
fn a_pod_that_is_done_says_so() {
    let mut spec = two();
    spec["restartPolicy"] = json!("Never");
    let mut scene = Scene::new(spec);
    scene.start("a", 0);
    scene.start("b", 0);
    scene.end("a", 0, 1);
    scene.end("b", 0, 1);
    assert_eq!(scene.phase(2), "Succeeded");
    let ready = scene.condition("Ready", 2);
    assert_eq!(
        (&ready["status"], &ready["reason"]),
        (&json!("False"), &json!("PodCompleted"))
    );
    let initialized = scene.condition("Initialized", 2);
    assert_eq!(initialized["reason"], "PodCompleted");
}

#[test]
fn a_pod_that_was_ended_keeps_the_reason() {
    let mut scene = Scene::new(two());
    scene.start("a", 0);
    scene.state.end = Some(PodEnd::new("DeadlineExceeded", "it took too long"));
    assert_eq!(scene.next(1), None);
    // As long as something runs it is not over.
    assert_eq!(scene.phase(1), "Running");
    scene.end("a", 137, 2);
    let status = scene.status(3);
    assert_eq!(status["phase"], "Failed");
    assert_eq!(status["reason"], "DeadlineExceeded");
    assert_eq!(status["message"], "it took too long");
    let b = &status["containerStatuses"][1];
    assert_eq!(b["state"]["waiting"]["reason"], "ContainerCreating");
}

#[test]
fn a_patch_changes_what_is_ours_and_keeps_the_rest() {
    let mut scene = Scene::new(two());
    scene.start("a", 0);
    scene.start("b", 0);
    let live = json!({
        "metadata": {"name": "web", "uid": "u-1", "resourceVersion": "7"},
        "status": {
            "phase": "Pending",
            "nominatedNodeName": "somebody-else-wrote-this",
            "conditions": [
                {"type": "PodScheduled", "status": "True",
                 "lastTransitionTime": "2023-11-14T22:00:00Z"},
                {"type": "example.org/gate", "status": "False", "note": "kept as it is"},
                {"type": "Ready", "status": "False",
                 "lastTransitionTime": "2023-11-14T22:00:00Z"}
            ]
        }
    });
    let patch = status::patch(&live, &scene.status(5)).unwrap();
    let expected = json!({"uid": "u-1", "resourceVersion": "7"});
    assert_eq!(patch["metadata"], expected);
    assert_eq!(patch["status"].get("nominatedNodeName"), None);
    let conditions = patch["status"]["conditions"].as_array().unwrap();
    let find = |kind: &str| conditions.iter().find(|c| c["type"] == kind).unwrap();
    assert_eq!(find("example.org/gate")["note"], "kept as it is");
    // The time of a change is that of a change.
    let time = "lastTransitionTime";
    assert_eq!(find("PodScheduled")[time], "2023-11-14T22:00:00Z");
    assert_eq!(find("Ready")[time], "2023-11-14T22:13:25Z");

    // What is there already is not written again.
    let mut now = live.clone();
    now["status"] = patch["status"].clone();
    assert_eq!(status::patch(&now, &scene.status(50)), None);
}

#[test]
fn a_patch_takes_away_what_is_not_true_any_more() {
    let mut scene = Scene::new(two());
    let live = json!({
        "metadata": {"uid": "u-1", "resourceVersion": "7"},
        "status": {"podIP": "10.42.0.2", "podIPs": [{"ip": "10.42.0.2"}], "phase": "Running"}
    });
    scene.state.ips.clear();
    let patch = status::patch(&live, &scene.status(5)).unwrap();
    assert_eq!(patch["status"]["podIP"], Value::Null);
    assert_eq!(patch["status"]["podIPs"], Value::Null);
    // A pod that is over does not come back.
    let mut over = live.clone();
    over["status"]["phase"] = json!("Failed");
    let patch = status::patch(&over, &scene.status(5)).unwrap();
    assert_eq!(patch["status"].get("phase"), None);
}

// ── resources ───────────────────────────────────────────────────────────────

#[test]
fn quantities_are_read_as_kubernetes_writes_them() {
    for (text, milli) in [
        ("0", 0),
        ("1", 1000),
        ("100m", 100),
        ("0.5", 500),
        (".5", 500),
        ("1.", 1000),
        ("1k", 1_000_000),
        ("1Ki", 1_024_000),
        ("1.5Gi", 1_610_612_736_000),
        ("1e3", 1_000_000),
        ("1E3", 1_000_000),
        ("5E-1", 500),
        ("+2", 2000),
        ("-2", -2000),
        ("1u", 1),
        ("1n", 1),
        ("2E", 2_000_000_000_000_000_000_000),
    ] {
        assert_eq!(quantity::milli(text), Some(milli), "{text}");
    }
    for text in [
        "", "m", "1 Gi", "1gi", "1KI", "1e", "--1", "1.2.3", "e3", ".",
    ] {
        assert_eq!(quantity::milli(text), None, "{text}");
    }
    assert_eq!(quantity::value("1100m"), Some(2));
    assert_eq!(quantity::value("128Mi"), Some(134_217_728));
}

fn resources(cpu: (&str, &str), memory: (&str, &str)) -> Value {
    let mut made = json!({"requests": {}, "limits": {}});
    for (name, (request, limit)) in [("cpu", cpu), ("memory", memory)] {
        if !request.is_empty() {
            made["requests"][name] = json!(request);
        }
        if !limit.is_empty() {
            made["limits"][name] = json!(limit);
        }
    }
    made
}

fn with_resources(all: &[Value]) -> Pod {
    let containers: Vec<Value> = all
        .iter()
        .enumerate()
        .map(|(n, r)| json!({"name": format!("c{n}"), "image": "i", "resources": r}))
        .collect();
    pod(json!({"containers": containers}))
}

#[test]
fn the_qos_class_follows_from_requests_and_limits() {
    let full = resources(("1", "1"), ("1Gi", "1Gi"));
    for (all, class) in [
        (vec![json!({})], "BestEffort"),
        (vec![full.clone(), full.clone()], "Guaranteed"),
        // A limit alone is a request as well.
        (vec![resources(("", "1"), ("", "1Gi"))], "Guaranteed"),
        (vec![full.clone(), json!({})], "Burstable"),
        (vec![resources(("500m", "1"), ("1Gi", "1Gi"))], "Burstable"),
        (vec![resources(("", ""), ("1Gi", ""))], "Burstable"),
    ] {
        assert_eq!(compute::qos_class(&with_resources(&all)), class, "{all:?}");
    }
}

#[test]
fn the_kernel_ends_the_ones_that_promised_least_first() {
    let score = |pod: &Pod| {
        let container = &pod.spec.as_ref().unwrap().containers[0];
        compute::oom_score_adj(pod, container, 8 << 30)
    };
    assert_eq!(score(&with_resources(&[json!({})])), 1000);
    let full = with_resources(&[resources(("1", "1"), ("1Gi", "1Gi"))]);
    assert_eq!(score(&full), -997);
    let half = with_resources(&[resources(("", ""), ("4Gi", ""))]);
    assert_eq!(score(&half), 500);
    let little = with_resources(&[resources(("", ""), ("1", ""))]);
    assert_eq!(score(&little), 999);
    let all = with_resources(&[resources(("", ""), ("8Gi", ""))]);
    assert_eq!(score(&all), 3);
    let mut critical = with_resources(&[json!({})]);
    critical.spec.as_mut().unwrap().priority = Some(2_000_001_000);
    assert_eq!(score(&critical), -997);
}

#[test]
fn a_pod_is_limited_only_if_all_its_containers_are() {
    let one = resources(("100m", "200m"), ("64Mi", "128Mi"));
    let limits = compute::pod_limits(&with_resources(&[one.clone(), one.clone()]));
    let expected = Limits {
        cpu_shares: 204,
        cpu_quota: Some(40_000),
        memory: Some(256 << 20),
    };
    assert_eq!(limits, expected);
    let limits = compute::pod_limits(&with_resources(&[one, json!({})]));
    assert_eq!((limits.cpu_quota, limits.memory), (None, None));
    assert_eq!(limits.cpu_shares, 102);
    let none = compute::pod_limits(&with_resources(&[json!({})]));
    assert_eq!(none.cpu_shares, 2);
}

#[test]
fn init_containers_count_where_they_need_more() {
    let one = |cpu: &str| resources((cpu, ""), ("", ""));
    let mut pod = with_resources(&[one("300m"), one("300m")]);
    pod.spec.as_mut().unwrap().init_containers = serde_json::from_value(json!([
        {"name": "side", "image": "i", "restartPolicy": "Always", "resources": one("100m")},
        {"name": "big", "image": "i", "resources": one("1")}
    ]))
    .unwrap();
    assert_eq!(compute::requests(&pod)["cpu"], 1100);
}

// ── names ───────────────────────────────────────────────────────────────────

#[test]
fn a_pod_has_a_host_name_and_a_full_one() {
    let of = |spec: Value| {
        let mut full = two();
        for (key, value) in spec.as_object().unwrap() {
            full[key] = value.clone();
        }
        names::of_pod(&pod(full), "cluster.example")
    };
    let plain = of(json!({}));
    assert_eq!((plain.host.as_str(), plain.full), ("web", None));
    let named = of(json!({"hostname": "db", "subdomain": "data"}));
    assert_eq!(named.host, "db");
    let full = "db.data.shop.svc.cluster.example";
    assert_eq!(named.full.as_deref(), Some(full));
    let as_host = of(json!({"hostname": "db", "subdomain": "d", "setHostnameAsFQDN": true}));
    assert_eq!(as_host.host, "db.d.shop.svc.cluster.example");
    let other = of(json!({"hostnameOverride": "a.example.com"}));
    assert_eq!(other.host, "a.example.com");
    // The kernel takes 64 characters, and Kubernetes 63.
    let mut long = pod(two());
    long.metadata.name = Some("x".repeat(62) + "-y");
    assert_eq!(names::of_pod(&long, "c").host, "x".repeat(62));
}

#[test]
fn the_hosts_file_has_the_addresses_of_the_pod_and_its_aliases() {
    let mut spec = two();
    spec["hostAliases"] = json!([{"ip": "192.0.2.7", "hostnames": ["one.example", "two.example"]}]);
    let pod = pod(spec);
    let names = names::Names {
        host: "db".into(),
        full: Some("db.data.shop.svc.cluster.example".into()),
    };
    let file = names::hosts_file(&pod, &names, &["10.42.0.2".parse().unwrap()], None);
    assert!(file.contains("127.0.0.1\tlocalhost\n"), "{file}");
    assert!(
        file.contains("\n10.42.0.2\tdb.data.shop.svc.cluster.example\tdb\n"),
        "{file}"
    );
    assert!(
        file.ends_with("\n192.0.2.7\tone.example\ttwo.example\n"),
        "{file}"
    );
    // With the network of the computer it is its file.
    let file = names::hosts_file(&pod, &names, &[], Some("127.0.0.1 here\n"));
    assert!(file.contains("127.0.0.1 here\n"), "{file}");
    assert!(
        file.ends_with("\n192.0.2.7\tone.example\ttwo.example\n"),
        "{file}"
    );
}

#[test]
fn the_name_servers_follow_the_policy() {
    let of_node = "nameserver 192.0.2.53\nsearch example.org\noptions edns0\n";
    let of = |spec: Value| {
        let mut full = two();
        for (key, value) in spec.as_object().unwrap() {
            full[key] = value.clone();
        }
        let cluster = ["10.43.0.10".to_string()];
        names::dns(&pod(full), &cluster, "cluster.example", of_node).unwrap()
    };
    let first = of(json!({}));
    assert_eq!(first.servers, ["10.43.0.10"]);
    assert_eq!(
        first.searches,
        [
            "shop.svc.cluster.example",
            "svc.cluster.example",
            "cluster.example",
            "example.org"
        ]
    );
    assert_eq!(first.options, ["ndots:5"]);
    for spec in [
        json!({"dnsPolicy": "Default"}),
        // Upstream, a pod in the network of the computer asks for the other.
        json!({"dnsPolicy": "ClusterFirst", "hostNetwork": true}),
    ] {
        let node = of(spec);
        assert_eq!(node.servers, ["192.0.2.53"]);
        assert_eq!(
            (node.searches, node.options),
            (vec!["example.org".into()], vec!["edns0".into()])
        );
    }
    let with_host = of(json!({"dnsPolicy": "ClusterFirstWithHostNet", "hostNetwork": true}));
    assert_eq!(with_host.servers, ["10.43.0.10"]);
    let own = of(json!({"dnsPolicy": "None", "dnsConfig": {
        "nameservers": ["192.0.2.1"], "searches": ["a.example"],
        "options": [{"name": "ndots", "value": "2"}, {"name": "rotate"}]
    }}));
    assert_eq!(own.servers, ["192.0.2.1"]);
    assert_eq!(own.options, ["ndots:2", "rotate"]);
    // What the pod says is added, and replaces an option.
    let both = of(json!({"dnsConfig": {
        "nameservers": ["10.43.0.10", "192.0.2.1"], "options": [{"name": "ndots", "value": "1"}]
    }}));
    assert_eq!(both.servers, ["10.43.0.10", "192.0.2.1"]);
    assert_eq!(both.options, ["ndots:1"]);
}

#[test]
fn a_deadline_counts_from_the_start_of_the_pod() {
    let mut spec = two();
    spec["activeDeadlineSeconds"] = json!(30);
    let scene = Scene::new(spec);
    let deadline = cave_kubelet::node::state::deadline(&scene.pod, &scene.state);
    assert_eq!(deadline, Some(at(0) + Duration::seconds(30)));
}
