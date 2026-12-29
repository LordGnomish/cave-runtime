// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The controllers as they run, against an apiserver in memory. The test does
//! what the scheduler and the kubelets do: it gives pods nodes and phases.

#[path = "../../cave-scheduler/tests/common/mod.rs"]
mod common;

use cave_controller_manager::run::{ControllerManagerConfig, run};
use common::fake::FakeServer;
use common::{eventually, within};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct Running {
    server: FakeServer,
    stop: CancellationToken,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn quick() -> ControllerManagerConfig {
    ControllerManagerConfig {
        leader: None,
        root_ca: Some("the certificate".into()),
        job_backoff: Duration::from_millis(400),
        quota_period: Duration::from_millis(500),
        ..Default::default()
    }
}

async fn start_with(config: ControllerManagerConfig) -> Running {
    let server = FakeServer::start().await;
    let stop = CancellationToken::new();
    tokio::spawn(run(server.client(), config, stop.clone()));
    Running { server, stop }
}

async fn start() -> Running {
    start_with(quick()).await
}

fn template(app: &str, image: &str) -> Value {
    json!({"metadata": {"labels": {"app": app}},
        "spec": {"containers": [{"name": "c", "image": image}]}})
}

fn deployment(name: &str, replicas: i64, image: &str) -> Value {
    json!({"metadata": {"name": name}, "spec": {
        "replicas": replicas,
        "selector": {"matchLabels": {"app": name}},
        "template": template(name, image),
        "strategy": {"type": "RollingUpdate", "rollingUpdate": {"maxSurge": "25%", "maxUnavailable": "25%"}},
        "revisionHistoryLimit": 10,
        "progressDeadlineSeconds": 600,
    }})
}

fn is_ready(p: &Value) -> bool {
    p["status"]["conditions"].as_array().is_some_and(|c| {
        c.iter()
            .any(|c| c["type"] == "Ready" && c["status"] == "True")
    })
}

impl Running {
    /// The pods with this label that are not going.
    fn pods(&self, app: &str) -> Vec<Value> {
        let all = self.server.list("pods");
        all.into_iter()
            .filter(|p| {
                p["metadata"]["labels"]["app"] == app
                    && p["metadata"]["deletionTimestamp"].is_null()
            })
            .collect()
    }

    fn set(&self, p: &Value, status: Value) {
        let (ns, name) = (
            p["metadata"]["namespace"].as_str().unwrap(),
            p["metadata"]["name"].as_str().unwrap(),
        );
        // The node the pod asks for, or the first one.
        let node = Some(wanted_node(p))
            .filter(|n| !n.is_empty())
            .unwrap_or("n1".into());
        self.server.edit("pods", ns, name, |p| {
            p["spec"]["nodeName"] = json!(node);
            p["status"] = status;
        });
    }

    fn make_ready(&self, p: &Value) {
        self.set(p, json!({"phase": "Running", "startTime": "2026-01-01T00:00:00Z", "podIP": "10.0.0.1",
            "podIPs": [{"ip": "10.0.0.1"}],
            "conditions": [{"type": "Ready", "status": "True", "lastTransitionTime": "2026-01-01T00:00:00Z"}]}));
    }

    /// Makes every pod run, and lets those that are going go.
    fn kubelet(&self) {
        for p in self.server.list("pods") {
            let (ns, name) = (
                p["metadata"]["namespace"].as_str().unwrap(),
                p["metadata"]["name"].as_str().unwrap(),
            );
            if !p["metadata"]["deletionTimestamp"].is_null() {
                if p["metadata"]["deletionGracePeriodSeconds"] != 0 {
                    self.server.edit("pods", ns, name, |p| {
                        p["metadata"]["deletionGracePeriodSeconds"] = json!(0)
                    });
                }
            } else if p["status"]["phase"] == "Pending" && !is_ready(&p) {
                self.make_ready(&p);
            }
        }
    }

    /// Plays the kubelet until `check` says yes.
    async fn until(&self, what: &str, check: impl Fn() -> bool) {
        eventually(what, || async {
            self.kubelet();
            check()
        })
        .await;
    }

    fn get(&self, resource: &str, name: &str) -> Value {
        self.server
            .get(resource, "default", name)
            .unwrap_or_default()
    }

    fn sets_of(&self, d: &str) -> Vec<Value> {
        let mut l: Vec<Value> = self
            .server
            .list("replicasets")
            .into_iter()
            .filter(|r| r["metadata"]["ownerReferences"][0]["name"] == d)
            .collect();
        l.sort_by_key(revision);
        l
    }

    fn rolled_out(&self, name: &str) -> bool {
        let d = self.get("deployments", name);
        let n = &d["spec"]["replicas"];
        let s = &d["status"];
        s["observedGeneration"] == d["metadata"]["generation"]
            && [
                &s["replicas"],
                &s["updatedReplicas"],
                &s["availableReplicas"],
            ]
            .iter()
            .all(|v| *v == n)
    }
}

fn revision(r: &Value) -> i64 {
    r["metadata"]["annotations"]["deployment.kubernetes.io/revision"]
        .as_str()
        .and_then(|r| r.parse().ok())
        .unwrap_or(0)
}

fn condition(o: &Value, kind: &str) -> (String, String) {
    let all = o["status"]["conditions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let c = all
        .into_iter()
        .find(|c| c["type"] == kind)
        .unwrap_or_default();
    let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
    (s("status"), s("reason"))
}

#[tokio::test]
async fn a_replica_set_keeps_its_number() {
    let r = start().await;
    r.server.create("replicasets", json!({"metadata": {"name": "web"}, "spec": {
        "replicas": 3, "selector": {"matchLabels": {"app": "web"}}, "template": template("web", "a")}}));
    r.until("three ready", || {
        r.get("replicasets", "web")["status"]["readyReplicas"] == 3
    })
    .await;
    let p = &r.pods("web")[0];
    let owner = &p["metadata"]["ownerReferences"][0];
    assert_eq!(
        (
            &owner["kind"],
            &owner["controller"],
            &owner["blockOwnerDeletion"]
        ),
        (&json!("ReplicaSet"), &json!(true), &json!(true))
    );
    assert_eq!(p["metadata"]["generateName"], "web-");

    // One is lost, one that fits is there already and is taken in.
    r.server.create(
        "pods",
        json!({"metadata": {"name": "stray", "labels": {"app": "web"}}, "spec": {}}),
    );
    eventually("the stray one is adopted or let go", || async {
        r.pods("web").len() == 3
            && r.pods("web")
                .iter()
                .all(|p| !p["metadata"]["ownerReferences"].is_null())
    })
    .await;
    // A pod whose label changes is released and replaced.
    r.kubelet();
    let name = r.pods("web")[0]["metadata"]["name"]
        .as_str()
        .unwrap()
        .to_string();
    r.server.edit("pods", "default", &name, |p| {
        p["metadata"]["labels"]["app"] = json!("else")
    });
    r.until("it is replaced", || r.pods("web").len() == 3).await;
    eventually("it is on its own", || async {
        r.get("pods", &name)["metadata"]["ownerReferences"]
            .as_array()
            .is_none_or(|o| o.is_empty())
    })
    .await;
    // Fewer: those that are not ready go first.
    r.server.edit("replicasets", "default", "web", |s| {
        s["spec"]["replicas"] = json!(5)
    });
    eventually("five", || async { r.pods("web").len() == 5 }).await;
    r.server.edit("replicasets", "default", "web", |s| {
        s["spec"]["replicas"] = json!(3)
    });
    eventually("three", || async { r.pods("web").len() == 3 }).await;
    assert!(r.pods("web").iter().all(is_ready));
}

#[tokio::test]
async fn no_pod_is_created_twice_when_the_watch_is_slow() {
    let r = start().await;
    r.server.create("replicasets", json!({"metadata": {"name": "web"}, "spec": {
        "replicas": 30, "selector": {"matchLabels": {"app": "web"}}, "template": template("web", "a")}}));
    eventually("some", || async { !r.pods("web").is_empty() }).await;
    r.server.break_watches(true);
    for i in 0..5 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        r.server.break_watches(i % 2 == 0);
    }
    r.server.break_watches(false);
    eventually("thirty", || async {
        r.get("replicasets", "web")["status"]["replicas"] == 30
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.server.count("POST", "pods"), 30);
}

#[tokio::test]
async fn a_deployment_rolls_out_step_by_step_and_back() {
    let r = start().await;
    r.server.create("deployments", deployment("web", 4, "a:1"));
    r.until("version 1", || r.rolled_out("web")).await;
    let first = r.sets_of("web")[0].clone();
    let hash = first["metadata"]["labels"]["pod-template-hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(first["metadata"]["name"], json!(format!("web-{hash}")));
    assert_eq!(
        first["spec"]["selector"]["matchLabels"]["pod-template-hash"],
        json!(hash)
    );
    assert_eq!(
        condition(&r.get("deployments", "web"), "Progressing"),
        ("True".into(), "NewReplicaSetAvailable".into())
    );
    assert_eq!(
        condition(&r.get("deployments", "web"), "Available"),
        ("True".into(), "MinimumReplicasAvailable".into())
    );

    r.server.edit("deployments", "default", "web", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    let done = std::cell::Cell::new(false);
    eventually("version 2", || async {
        let ready = r.pods("web").iter().filter(|p| is_ready(p)).count();
        let all = r.pods("web").len();
        assert!(
            ready >= 3 && all <= 5,
            "never fewer than 3 ready nor more than 5: {ready}, {all}"
        );
        // One pod at a time becomes ready.
        if let Some(p) = r
            .server
            .list("pods")
            .iter()
            .find(|p| !is_ready(p) || !p["metadata"]["deletionTimestamp"].is_null())
        {
            if p["metadata"]["deletionTimestamp"].is_null() {
                r.make_ready(p);
            } else {
                let name = p["metadata"]["name"].as_str().unwrap();
                r.server.edit("pods", "default", name, |p| {
                    p["metadata"]["deletionGracePeriodSeconds"] = json!(0)
                });
            }
        }
        done.set(r.rolled_out("web") && r.sets_of("web").len() == 2);
        done.get()
    })
    .await;
    let sets = r.sets_of("web");
    assert_eq!(sets.iter().map(revision).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(sets[0]["spec"]["replicas"], 0);

    // Back to the first template: its set is used again, with a new number.
    r.server.edit("deployments", "default", "web", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:1")
    });
    r.until("version 1 again", || {
        r.rolled_out("web") && r.sets_of("web").iter().any(|s| revision(s) == 3)
    })
    .await;
    let sets = r.sets_of("web");
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[1]["metadata"]["name"], first["metadata"]["name"]);
    assert_eq!(
        sets[1]["metadata"]["annotations"]["deployment.kubernetes.io/revision-history"],
        "1"
    );
    assert_eq!(
        r.get("deployments", "web")["metadata"]["annotations"]["deployment.kubernetes.io/revision"],
        "3"
    );
}

#[tokio::test]
async fn a_deployment_can_stop_replace_all_and_run_out_of_time() {
    let r = start().await;
    let mut d = deployment("all", 2, "a:1");
    d["spec"]["strategy"] = json!({"type": "Recreate"});
    d["spec"]["revisionHistoryLimit"] = json!(0);
    r.server.create("deployments", d);
    r.until("version 1", || r.rolled_out("all")).await;
    r.server.edit("deployments", "default", "all", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    eventually("the old ones are asked to go", || async {
        r.pods("all").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.pods("all").is_empty(), "no new one while an old one runs");
    r.until("version 2", || r.rolled_out("all")).await;
    eventually("the old set is cleaned up", || async {
        r.sets_of("all").len() == 1
    })
    .await;

    let mut d = deployment("late", 1, "a:1");
    d["spec"]["progressDeadlineSeconds"] = json!(1);
    r.server.create("deployments", d);
    eventually("it ran out of time", || async {
        condition(&r.get("deployments", "late"), "Progressing")
            == ("False".into(), "ProgressDeadlineExceeded".into())
    })
    .await;

    let mut d = deployment("held", 2, "a:1");
    d["spec"]["paused"] = json!(true);
    r.server.create("deployments", d);
    eventually("it is held", || async {
        condition(&r.get("deployments", "held"), "Progressing").1 == "DeploymentPaused"
    })
    .await;
    assert!(r.sets_of("held").is_empty());
    r.server.edit("deployments", "default", "held", |d| {
        d["spec"]["paused"] = json!(false)
    });
    r.until("it goes on", || r.rolled_out("held")).await;
}

#[tokio::test]
async fn a_deployment_that_grows_in_the_middle_grows_in_proportion() {
    let r = start().await;
    let mut d = deployment("web", 10, "a:1");
    d["spec"]["strategy"]["rollingUpdate"] = json!({"maxSurge": 3, "maxUnavailable": 2});
    r.server.create("deployments", d);
    r.until("version 1", || r.rolled_out("web")).await;
    r.server.edit("deployments", "default", "web", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    let sizes = || {
        r.sets_of("web")
            .iter()
            .map(|s| s["spec"]["replicas"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    eventually("the new ones do not start", || async { sizes() == [8, 5] }).await;
    r.server.edit("deployments", "default", "web", |d| {
        d["spec"]["replicas"] = json!(15)
    });
    // The example of the documentation of Deployments: 8 and 5 become 11 and 7.
    eventually("both grow", || async { sizes() == [11, 7] }).await;
}

#[tokio::test]
async fn what_belongs_to_a_deleted_object_goes_too() {
    let r = start().await;
    for d in ["back", "front", "orphan"] {
        r.server.create("deployments", deployment(d, 2, "a:1"));
    }
    r.until("they run", || {
        ["back", "front", "orphan"].iter().all(|d| r.rolled_out(d))
    })
    .await;
    let of = |app: &str| {
        let pods = r.server.list("pods");
        let n = pods
            .iter()
            .filter(|p| p["metadata"]["labels"]["app"] == app)
            .count();
        (
            r.server
                .list("replicasets")
                .iter()
                .filter(|s| s["metadata"]["labels"]["app"] == app)
                .count(),
            n,
        )
    };
    r.server
        .delete("deployments", "default", "back", Some("Background"));
    r.until("sets and pods go", || of("back") == (0, 0)).await;

    r.server
        .delete("deployments", "default", "front", Some("Foreground"));
    eventually("the pods are asked to go", || async {
        r.pods("front").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !r.get("deployments", "front").is_null(),
        "the owner goes last"
    );
    r.until("all gone", || {
        of("front") == (0, 0) && r.get("deployments", "front").is_null()
    })
    .await;

    r.server
        .delete("deployments", "default", "orphan", Some("Orphan"));
    r.until("the owner is gone", || {
        r.get("deployments", "orphan").is_null()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(of("orphan"), (1, 2), "what it had stays");

    // An owner of the same name with another uid is not the owner.
    r.server
        .create("configmaps", json!({"metadata": {"name": "owner"}}));
    r.server.create(
        "configmaps",
        json!({"metadata": {"name": "child", "ownerReferences": [
        {"apiVersion": "v1", "kind": "ConfigMap", "name": "owner", "uid": "another"}]}}),
    );
    eventually("the child goes", || async {
        r.get("configmaps", "child").is_null()
    })
    .await;

    // With one owner left it stays, without the reference to the other.
    let uid = r.get("configmaps", "owner")["metadata"]["uid"].clone();
    r.server.create(
        "configmaps",
        json!({"metadata": {"name": "two", "ownerReferences": [
        {"apiVersion": "v1", "kind": "ConfigMap", "name": "owner", "uid": uid},
        {"apiVersion": "v1", "kind": "ConfigMap", "name": "gone", "uid": "x"}]}}),
    );
    eventually("one owner is left", || async {
        r.get("configmaps", "two")["metadata"]["ownerReferences"]
            .as_array()
            .is_some_and(|o| o.len() == 1)
    })
    .await;
}

#[tokio::test]
async fn an_owner_that_is_gone_is_remembered_by_its_whole_reference() {
    let r = start().await;
    r.server
        .create("namespaces", json!({"metadata": {"name": "other"}}));
    r.server.create("deployments", deployment("web", 2, "a:1"));
    r.until("it runs", || r.rolled_out("web")).await;
    let set = r.server.list("replicasets")[0]["metadata"].clone();
    let pod = r.pods("web")[0]["metadata"]["name"].clone();
    let owned = |ns: &str, name: &str, version: &str, kind: &str| {
        r.server.create("configmaps", json!({"metadata": {"name": name, "namespace": ns,
            "ownerReferences": [{"apiVersion": version, "kind": kind, "name": "nobody", "uid": set["uid"]}]}}));
    };
    owned("other", "a", "v1", "Node");
    owned("default", "b", "apps/v1", "ReplicaSet");
    owned("default", "c", "v1", "Secret");
    eventually("they go, their owners are not there", || async {
        r.server.get("configmaps", "other", "a").is_none()
            && ["b", "c"].iter().all(|n| r.get("configmaps", n).is_null())
    })
    .await;
    // A second owner that is not there is a reason to look at the pod.
    let name = pod.as_str().unwrap();
    r.server.edit("pods", "default", name, |p| {
        p["metadata"]["ownerReferences"]
            .as_array_mut()
            .unwrap()
            .push(json!({"apiVersion": "v1", "kind": "ConfigMap", "name": "nobody", "uid": "none"}))
    });
    eventually("the second owner is let go", || async {
        let p = r.get("pods", name);
        !p["metadata"]["deletionTimestamp"].is_null()
            || p["metadata"]["ownerReferences"]
                .as_array()
                .is_some_and(|o| o.len() == 1)
    })
    .await;
    let p = r.get("pods", name);
    assert!(p["metadata"]["deletionTimestamp"].is_null(), "it stays");
    assert_eq!(p["metadata"]["ownerReferences"][0]["uid"], set["uid"]);
}

#[tokio::test]
async fn an_apiserver_with_moods() {
    let r = start().await;
    let n = std::sync::atomic::AtomicUsize::new(0);
    r.server.fail_when(move |s| {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (s.method != "GET" && i.is_multiple_of(3)).then_some([409, 429, 500, 503][i % 4])
    });
    r.server.create("deployments", deployment("web", 6, "a:1"));
    r.until("version 1", || r.rolled_out("web")).await;
    r.server.edit("deployments", "default", "web", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    r.until("version 2", || {
        r.rolled_out("web") && r.sets_of("web").len() == 2
    })
    .await;
    r.server.fail_nothing();
    let per: BTreeMap<String, usize> = r.pods("web").iter().fold(BTreeMap::new(), |mut m, p| {
        *m.entry(p["spec"]["containers"][0]["image"].as_str().unwrap().into())
            .or_default() += 1;
        m
    });
    assert_eq!(per, [("a:2".to_string(), 6)].into());
}

#[tokio::test]
async fn ended_in_the_middle_and_two_at_once() {
    let server = FakeServer::start().await;
    let config = || {
        let mut c = ControllerManagerConfig::default();
        let l = c.leader.as_mut().unwrap();
        l.lease_duration = Duration::from_secs(3);
        l.renew_deadline = Duration::from_secs(2);
        l.retry_period = Duration::from_millis(300);
        c
    };
    let stop = CancellationToken::new();
    let r = Running {
        server: server.clone(),
        stop: stop.clone(),
    };
    let one = tokio::spawn(run(server.client_as("one"), config(), stop.clone()));
    server.create("deployments", deployment("web", 6, "a:1"));
    r.until("version 1", || r.rolled_out("web")).await;
    let two = tokio::spawn(run(server.client_as("two"), config(), stop.clone()));
    server.edit("deployments", "default", "web", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    eventually("the new version begins", || async {
        r.sets_of("web").len() == 2
    })
    .await;
    one.abort();
    r.until("the other one finishes", || r.rolled_out("web"))
        .await;
    assert_eq!(r.sets_of("web").len(), 2);
    assert_eq!(r.pods("web").len(), 6);
    let writes: Vec<String> = server
        .seen()
        .into_iter()
        .filter(|s| s.method != "GET" && s.resource != "leases")
        .map(|s| s.caller)
        .collect();
    let first = writes.iter().position(|c| c == "two").unwrap();
    assert!(
        writes[first..].iter().all(|c| c == "two"),
        "nobody wrote together with the other"
    );
    stop.cancel();
    two.await.unwrap().unwrap();
}

/// Not two of them delete what belongs to a deleted object.
#[tokio::test]
async fn a_server_that_collects_is_left_to_it() {
    let server = FakeServer::start().await;
    server.say_that_it_collects();
    let stop = CancellationToken::new();
    tokio::spawn(run(server.client(), quick(), stop.clone()));
    let r = Running { server, stop };
    r.server
        .create("namespaces", json!({"metadata": {"name": "old"}}));
    r.server.create("deployments", deployment("web", 2, "a:1"));
    r.server.create(
        "poddisruptionbudgets",
        json!({"metadata": {"name": "web"}, "spec": {"maxUnavailable": 1,
            "selector": {"matchLabels": {"app": "web"}}}}),
    );
    r.until("it runs", || r.rolled_out("web")).await;
    // This needs to know which resources there are.
    r.until("the budget is counted", || {
        r.get("poddisruptionbudgets", "web")["status"]["expectedPods"] == 2
    })
    .await;
    r.server.delete("deployments", "default", "web", None);
    r.server.delete("namespaces", "", "old", None);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        r.server.list("replicasets").len(),
        1,
        "that is up to the server"
    );
    assert_eq!(r.pods("web").len(), 2);
    let seen = r.server.seen();
    assert!(
        seen.iter()
            .all(|s| s.method != "DELETE" && s.subresource != "finalize")
    );
}

// ── Jobs ──

fn job(name: &str, spec: Value) -> Value {
    let mut s = json!({"backoffLimit": 6, "parallelism": 1, "completions": 1,
        "template": {"metadata": {"labels": {"app": name}},
            "spec": {"restartPolicy": "Never", "containers": [{"name": "c", "image": "a"}]}}});
    for (k, v) in spec.as_object().unwrap() {
        s[k] = v.clone();
    }
    json!({"metadata": {"name": name}, "spec": s})
}

impl Running {
    fn end(&self, p: &Value, code: i64) {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        self.set(p, json!({"phase": if code == 0 { "Succeeded" } else { "Failed" },
            "containerStatuses": [{"name": "c", "ready": false, "restartCount": 0, "image": "a", "imageID": "",
                "state": {"terminated": {"exitCode": code, "finishedAt": now, "startedAt": now}}}]}));
    }

    fn open(&self, app: &str) -> Vec<Value> {
        self.pods(app)
            .into_iter()
            .filter(|p| p["status"]["phase"] == "Pending")
            .collect()
    }
}

#[tokio::test]
async fn a_job_runs_until_enough_have_succeeded() {
    let r = start().await;
    r.server.create(
        "jobs",
        job("sum", json!({"completions": 3, "parallelism": 2})),
    );
    eventually("two at once", || async { r.open("sum").len() == 2 }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(r.pods("sum").len(), 2);
    let p = &r.pods("sum")[0];
    assert_eq!(
        p["metadata"]["finalizers"],
        json!(["batch.kubernetes.io/job-tracking"])
    );
    let first = r.open("sum");
    r.end(&first[0], 0);
    r.end(&first[1], 0);
    eventually("the third alone", || async { r.open("sum").len() == 1 }).await;
    r.end(&r.open("sum")[0], 0);
    eventually("it is complete", || async {
        condition(&r.get("jobs", "sum"), "Complete").0 == "True"
    })
    .await;
    let s = &r.get("jobs", "sum")["status"];
    assert_eq!(s["succeeded"], 3);
    assert!(s["completionTime"].is_string());
    assert_eq!(
        condition(&r.get("jobs", "sum"), "SuccessCriteriaMet").1,
        "CompletionsReached"
    );
    assert_eq!(r.server.count("POST", "pods"), 3);
    eventually("the pods are free to go", || async {
        r.pods("sum").iter().all(|p| {
            p["metadata"]["finalizers"]
                .as_array()
                .is_none_or(|f| f.is_empty())
        })
    })
    .await;
}

#[tokio::test]
async fn a_job_that_fails_waits_longer_and_gives_up() {
    let r = start().await;
    r.server
        .create("jobs", job("bad", json!({"backoffLimit": 2})));
    let mut waits = Vec::new();
    for i in 0..3 {
        let t = tokio::time::Instant::now();
        eventually("a pod", || async { r.open("bad").len() == 1 }).await;
        waits.push(t.elapsed().as_millis());
        assert_eq!(
            condition(&r.get("jobs", "bad"), "Failed").0,
            "",
            "not after {i} failures"
        );
        r.end(&r.open("bad")[0], 1);
    }
    eventually("it gave up", || async {
        condition(&r.get("jobs", "bad"), "Failed") == ("True".into(), "BackoffLimitExceeded".into())
    })
    .await;
    assert_eq!(r.get("jobs", "bad")["status"]["failed"], 3);
    assert_eq!(r.server.count("POST", "pods"), 3);
}

#[tokio::test]
async fn an_indexed_job_has_one_pod_for_each_index() {
    let r = start().await;
    r.server.create(
        "jobs",
        job(
            "map",
            json!({"completions": 4, "parallelism": 3, "completionMode": "Indexed"}),
        ),
    );
    let index = |p: &Value| {
        p["metadata"]["annotations"]["batch.kubernetes.io/job-completion-index"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let indexes = |v: Vec<Value>| {
        let mut i: Vec<String> = v.iter().map(index).collect();
        i.sort();
        i
    };
    eventually("three", || async { r.open("map").len() == 3 }).await;
    assert_eq!(indexes(r.open("map")), ["0", "1", "2"]);
    let p = r.open("map").into_iter().find(|p| index(p) == "1").unwrap();
    assert_eq!(p["spec"]["hostname"], "map-1");
    assert!(
        p["metadata"]["name"]
            .as_str()
            .unwrap()
            .starts_with("map-1-")
    );
    assert_eq!(
        p["spec"]["containers"][0]["env"][0]["name"],
        "JOB_COMPLETION_INDEX"
    );
    r.end(&p, 1);
    eventually("the index is tried again", || async {
        indexes(r.open("map")) == ["0", "1", "2"]
    })
    .await;
    for _ in 0..2 {
        for p in r.open("map") {
            r.end(&p, 0);
        }
        eventually("more or done", || async {
            !r.open("map").is_empty() || condition(&r.get("jobs", "map"), "Complete").0 == "True"
        })
        .await;
    }
    eventually("complete", || async {
        condition(&r.get("jobs", "map"), "Complete").0 == "True"
    })
    .await;
    assert_eq!(r.get("jobs", "map")["status"]["completedIndexes"], "0-3");
}

#[tokio::test]
async fn a_job_can_be_held_run_out_of_time_and_be_cleaned_up() {
    let r = start().await;
    r.server
        .create("jobs", job("held", json!({"suspend": true})));
    eventually("it is held", || async {
        condition(&r.get("jobs", "held"), "Suspended").0 == "True"
    })
    .await;
    assert!(r.pods("held").is_empty());
    r.server.edit("jobs", "default", "held", |j| {
        j["spec"]["suspend"] = json!(false)
    });
    eventually("it goes on", || async { r.open("held").len() == 1 }).await;
    eventually("it says so", || async {
        condition(&r.get("jobs", "held"), "Suspended").0 == "False"
    })
    .await;

    r.server
        .create("jobs", job("late", json!({"activeDeadlineSeconds": 1})));
    r.until("it is out of time", || {
        condition(&r.get("jobs", "late"), "Failed") == ("True".into(), "DeadlineExceeded".into())
    })
    .await;
    eventually("its pod is gone", || async { r.pods("late").is_empty() }).await;

    r.server
        .create("jobs", job("brief", json!({"ttlSecondsAfterFinished": 1})));
    eventually("a pod", || async { r.open("brief").len() == 1 }).await;
    r.end(&r.open("brief")[0], 0);
    eventually("complete", || async {
        condition(&r.get("jobs", "brief"), "Complete").0 == "True"
    })
    .await;
    eventually("job and pod are gone", || async {
        r.get("jobs", "brief").is_null() && r.pods("brief").is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_pod_that_a_job_takes_in_is_counted() {
    let r = start().await;
    let labels = json!({"app": "own"});
    r.server.create(
        "pods",
        json!({"metadata": {"name": "mine", "labels": labels},
            "spec": {"containers": [{"name": "c", "image": "a"}]}}),
    );
    let mut j = job("own", json!({"manualSelector": true}));
    j["spec"]["selector"] = json!({"matchLabels": labels});
    r.server.create("jobs", j);
    eventually("it is taken in", || async {
        r.get("pods", "mine")["metadata"]["ownerReferences"][0]["name"] == "own"
    })
    .await;
    assert_eq!(
        r.get("pods", "mine")["metadata"]["finalizers"],
        json!(["batch.kubernetes.io/job-tracking"])
    );
    r.end(&r.get("pods", "mine"), 0);
    eventually("complete", || async {
        condition(&r.get("jobs", "own"), "Complete").0 == "True"
    })
    .await;
    assert_eq!(r.server.count("POST", "pods"), 0, "the work is done once");
}

#[tokio::test]
async fn very_long_times() {
    let mut c = quick();
    c.node_grace = Duration::from_secs(600);
    let r = start_with(c).await;
    for i in 0..5 {
        r.server.create(
            "jobs",
            job(
                &format!("long-{i}"),
                json!({"activeDeadlineSeconds": i64::MAX}),
            ),
        );
    }
    eventually("they have pods", || async {
        (0..5).all(|i| r.open(&format!("long-{i}")).len() == 1)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.server.create("jobs", job("next", json!({})));
    eventually("so has the next one", || async {
        r.open("next").len() == 1
    })
    .await;

    let mut n = node("n1", json!({}));
    n["spec"]["taints"] = json!([{"key": "k", "effect": "NoExecute"}]);
    r.server.create("nodes", n);
    let on = |name: &str, tolerations: Value| {
        json!({"metadata": {"name": name, "labels": {"app": name}}, "spec": {"nodeName": "n1",
            "tolerations": tolerations, "containers": [{"name": "c"}]}, "status": {"phase": "Running"}})
    };
    for i in 0..8 {
        let long = json!([{"key": "k", "operator": "Exists", "effect": "NoExecute",
            "tolerationSeconds": i64::MAX}]);
        r.server.create("pods", on(&format!("stays-{i}"), long));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.server.create("pods", on("goes", json!([])));
    eventually("it has to go", || async { r.pods("goes").is_empty() }).await;
    assert!((0..8).all(|i| r.pods(&format!("stays-{i}")).len() == 1));
}

// ── Identities ──

#[tokio::test]
async fn each_controller_writes_with_its_own_client() {
    use cave_controller_manager::run::{CONTROLLERS, run_as};
    let server = FakeServer::start().await;
    let stop = CancellationToken::new();
    let s = server.clone();
    tokio::spawn(run_as(
        server.client_as("main"),
        move |name| s.client_as(name),
        quick(),
        stop.clone(),
    ));
    let r = Running { server, stop };
    r.server
        .create("deployments", deployment("web", 2, "example.com/web:1"));
    r.server.create("jobs", job("once", json!({})));
    r.until("all are there", || {
        r.get("deployments", "web")["status"]["availableReplicas"] == 2
            && r.get("jobs", "once")["status"]["active"] == 1
    })
    .await;
    let root_ca = || r.server.get("configmaps", "default", "kube-root-ca.crt");
    eventually("the certificate", || async { root_ca().is_some() }).await;
    r.server.delete("deployments", "default", "web", None);
    eventually("all are gone", || async {
        r.server.list("replicasets").is_empty() && r.pods("web").is_empty()
    })
    .await;

    let seen = r.server.seen();
    let by = |method: &str, resource: &str| {
        let mut all: Vec<&str> = seen
            .iter()
            .filter(|s| s.method == method && s.resource == resource)
            .map(|s| s.caller.as_str())
            .collect();
        all.sort();
        all.dedup();
        all
    };
    assert_eq!(by("POST", "replicasets"), ["deployment-controller"]);
    assert_eq!(
        by("POST", "pods"),
        ["job-controller", "replicaset-controller"]
    );
    assert_eq!(by("PUT", "jobs"), ["job-controller"]);
    assert_eq!(by("POST", "configmaps"), ["root-ca-cert-publisher"]);
    assert_eq!(
        by("POST", "serviceaccounts"),
        ["service-account-controller"]
    );
    assert_eq!(by("DELETE", "replicasets"), ["generic-garbage-collector"]);
    assert_eq!(by("POST", "events"), ["main"]);
    for s in &seen {
        let known = ["main", "test"].contains(&&*s.caller) || CONTROLLERS.contains(&&*s.caller);
        assert!(known, "who is {}", s.caller);
    }
}

// ── CronJobs ──

#[test]
fn schedules() {
    use cave_controller_manager::run::schedule::{Schedule, zone};
    let next = |s: &str, tz: &str, from: &str| {
        let s = Schedule::parse(s).unwrap();
        s.next(from.parse().unwrap(), &zone(tz).unwrap())
            .map(|t| t.to_string())
    };
    let from = "2026-01-31T10:17:30Z";
    let n = |s: &str| next(s, "UTC", from).unwrap();
    assert_eq!(n("* * * * *"), "2026-01-31T10:18:00Z");
    assert_eq!(n("*/15 * * * *"), "2026-01-31T10:30:00Z");
    assert_eq!(n("5/20 9-17 * * *"), "2026-01-31T10:25:00Z");
    assert_eq!(n("0 0 1 jan,mar *"), "2026-03-01T00:00:00Z");
    assert_eq!(
        n("0 12 13 * FRI"),
        "2026-02-06T12:00:00Z",
        "one of the two days is enough"
    );
    assert_eq!(n("0 12 * * mon-wed"), "2026-02-02T12:00:00Z");
    assert_eq!(n("0 0 31 * ?"), "2026-03-31T00:00:00Z");
    assert_eq!(n("0 0 * * 7"), "2026-02-01T00:00:00Z");
    assert_eq!(n("@daily"), "2026-02-01T00:00:00Z");
    assert_eq!(n("@every 1h30m"), "2026-01-31T11:47:30Z");
    assert_eq!(next("0 0 30 2 *", "UTC", from), None);
    assert_eq!(
        next("30 9 * * *", "Europe/Istanbul", from).unwrap(),
        "2026-02-01T06:30:00Z"
    );
    // In Berlin the hour from 2 to 3 is missing on March 29 and is there twice
    // on October 25.
    assert_eq!(
        next("30 2 * * *", "Europe/Berlin", "2026-03-28T12:00:00Z").unwrap(),
        "2026-03-30T00:30:00Z"
    );
    assert_eq!(
        next("30 2 * * *", "Europe/Berlin", "2026-10-24T12:00:00Z").unwrap(),
        "2026-10-25T00:30:00Z"
    );
    for bad in [
        "",
        "* * * *",
        "60 * * * *",
        "* * 0 * *",
        "*/0 * * * *",
        "a * * * *",
        "5-1 * * * *",
        "@never",
    ] {
        assert!(Schedule::parse(bad).is_err(), "{bad}");
    }
    assert!(zone("Nowhere/City").is_none());
}

#[tokio::test]
async fn a_cron_job_starts_jobs_and_keeps_to_its_policy() {
    let r = start().await;
    let old = (chrono::Utc::now() - chrono::Duration::minutes(10))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let cron = |name: &str, policy: &str| {
        json!({"metadata": {"name": name, "creationTimestamp": old}, "spec": {
            "schedule": "* * * * *", "concurrencyPolicy": policy, "timeZone": "Asia/Tokyo",
            "successfulJobsHistoryLimit": 1, "failedJobsHistoryLimit": 1,
            "jobTemplate": {"metadata": {"labels": {"cron": name}}, "spec": job(name, json!({}))["spec"]}}})
    };
    let of = |name: &str| {
        let all = r.server.list("jobs");
        all.into_iter()
            .filter(|j| j["metadata"]["labels"]["cron"] == name)
            .collect::<Vec<_>>()
    };
    r.server.create("cronjobs", cron("tick", "Forbid"));
    // It missed ten starts; one job makes up for all of them.
    eventually("a job", || async { of("tick").len() == 1 }).await;
    let j = &of("tick")[0];
    let minutes = chrono::Utc::now().timestamp() / 60;
    let name = j["metadata"]["name"].as_str().unwrap();
    let at: i64 = name.strip_prefix("tick-").unwrap().parse().unwrap();
    assert!(
        (minutes - at).abs() <= 1,
        "the name is the time in minutes: {name}"
    );
    assert!(
        j["metadata"]["annotations"]["batch.kubernetes.io/cronjob-scheduled-timestamp"]
            .as_str()
            .unwrap()
            .ends_with("+09:00")
    );
    eventually("it is noted", || async {
        let s = r.get("cronjobs", "tick")["status"].clone();
        s["active"].as_array().is_some_and(|a| a.len() == 1) && s["lastScheduleTime"].is_string()
    })
    .await;
    // A minute later: the job still runs, so nothing is started.
    r.server.edit("cronjobs", "default", "tick", |c| {
        c["status"]["lastScheduleTime"] = json!(old)
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(of("tick").len(), 1);

    r.server.create("cronjobs", cron("swap", "Replace"));
    eventually("a job", || async { of("swap").len() == 1 }).await;
    eventually("it is noted", || async {
        r.get("cronjobs", "swap")["status"]["active"]
            .as_array()
            .is_some_and(|a| a.len() == 1)
    })
    .await;

    let mut late = cron("late", "Allow");
    late["spec"]["schedule"] = json!("0 0 1 1 *");
    late["spec"]["startingDeadlineSeconds"] = json!(10);
    late["metadata"]["creationTimestamp"] = json!("2020-06-01T00:00:00Z");
    r.server.create("cronjobs", late);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(of("late").is_empty(), "too late to start");

    for p in r.open("tick") {
        r.end(&p, 0);
    }
    // When a minute has just begun, the next job is there already.
    eventually("the job is done and noted", || async {
        let s = r.get("cronjobs", "tick")["status"].clone();
        let is_it = |a: &Value| a["name"] == name;
        !s["active"].as_array().is_some_and(|a| a.iter().any(is_it))
            && s["lastSuccessfulTime"].is_string()
    })
    .await;
}

#[tokio::test]
async fn after_a_long_gap_a_cron_job_starts_once() {
    let r = start().await;
    let now = chrono::Utc::now();
    let hour = (now - chrono::Duration::hours(3)).format("%-H").to_string();
    let old = (now - chrono::Duration::days(5))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    r.server.create(
        "cronjobs",
        json!({"metadata": {"name": "gap", "creationTimestamp": old}, "spec": {
        "schedule": format!("*/5 {hour} * * *"), "concurrencyPolicy": "Allow",
        "successfulJobsHistoryLimit": 1, "failedJobsHistoryLimit": 1,
        "jobTemplate": {"spec": job("gap", json!({}))["spec"]}}}),
    );
    let last = || r.get("cronjobs", "gap")["status"]["lastScheduleTime"].clone();
    eventually("it starts", || async { last().is_string() }).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.server.count("POST", "jobs"), 1);
    let last: chrono::DateTime<chrono::Utc> = last().as_str().unwrap().parse().unwrap();
    assert_eq!(last.format("%-H:%M").to_string(), format!("{hour}:55"));
    assert!(now - last < chrono::Duration::hours(4));
}

// ── DaemonSets and StatefulSets ──

fn node(name: &str, labels: Value) -> Value {
    let mut l = json!({"kubernetes.io/hostname": name});
    for (k, v) in labels.as_object().unwrap() {
        l[k] = v.clone();
    }
    json!({"metadata": {"name": name, "labels": l}, "spec": {},
        "status": {"conditions": [{"type": "Ready", "status": "True"}]}})
}

fn wanted_node(p: &Value) -> String {
    p["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
        ["nodeSelectorTerms"][0]["matchFields"][0]["values"][0].as_str().unwrap_or("").into()
}

#[tokio::test]
async fn a_daemon_set_has_a_pod_on_every_node_that_fits() {
    let r = start().await;
    for (n, l) in [
        ("n1", json!({"d": "y"})),
        ("n2", json!({"d": "y"})),
        ("n3", json!({})),
    ] {
        r.server.create("nodes", node(n, l));
    }
    let mut t = template("agent", "a:1");
    t["spec"]["nodeSelector"] = json!({"d": "y"});
    r.server.create(
        "daemonsets",
        json!({"metadata": {"name": "agent"}, "spec": {
        "selector": {"matchLabels": {"app": "agent"}}, "template": t, "revisionHistoryLimit": 10,
        "updateStrategy": {"type": "RollingUpdate", "rollingUpdate": {"maxUnavailable": 1}}}}),
    );
    let nodes = || {
        let mut n: Vec<String> = r.pods("agent").iter().map(wanted_node).collect();
        n.sort();
        n
    };
    eventually("two", || async { nodes() == ["n1", "n2"] }).await;
    let tolerates = r.pods("agent")[0]["spec"]["tolerations"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(tolerates, 6);
    let run = || r.kubelet();
    eventually("both ready", || async {
        run();
        r.get("daemonsets", "agent")["status"]["numberReady"] == 2
    })
    .await;
    r.server.edit("nodes", "", "n3", |n| {
        n["metadata"]["labels"]["d"] = json!("y")
    });
    eventually("a third", || async {
        run();
        nodes() == ["n1", "n2", "n3"]
    })
    .await;
    r.server.edit("nodes", "", "n1", |n| {
        n["metadata"]["labels"]["d"] = json!("n")
    });
    eventually("one less", || async {
        run();
        nodes() == ["n2", "n3"]
    })
    .await;

    r.server.edit("daemonsets", "default", "agent", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    eventually("the new version, one node after the other", || async {
        let ready = r.pods("agent").iter().filter(|p| is_ready(p)).count();
        assert!(ready >= 1, "one node always has a ready pod");
        run();
        let s = r.get("daemonsets", "agent")["status"].clone();
        s["updatedNumberScheduled"] == 2
            && s["numberAvailable"] == 2
            && r.pods("agent")
                .iter()
                .all(|p| p["spec"]["containers"][0]["image"] == "a:2")
    })
    .await;
    assert_eq!(r.server.list("controllerrevisions").len(), 2);
}

#[tokio::test]
async fn a_stateful_set_goes_in_order() {
    let r = start().await;
    r.server.create("statefulsets", json!({"metadata": {"name": "db"}, "spec": {
        "serviceName": "db", "replicas": 3, "selector": {"matchLabels": {"app": "db"}},
        "template": template("db", "a:1"), "podManagementPolicy": "OrderedReady", "revisionHistoryLimit": 10,
        "updateStrategy": {"type": "RollingUpdate", "rollingUpdate": {"partition": 0}},
        "volumeClaimTemplates": [{"metadata": {"name": "data"}, "spec": {"accessModes": ["ReadWriteOnce"]}}]}}));
    let names = || {
        let mut n: Vec<String> = r
            .pods("db")
            .iter()
            .map(|p| p["metadata"]["name"].as_str().unwrap().into())
            .collect();
        n.sort();
        n
    };
    eventually("the first", || async { names() == ["db-0"] }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(names(), ["db-0"], "the second waits for the first");
    r.until("all three", || {
        r.get("statefulsets", "db")["status"]["readyReplicas"] == 3
    })
    .await;
    let p = r.get("pods", "db-1");
    assert_eq!(p["spec"]["hostname"], "db-1");
    assert_eq!(p["spec"]["subdomain"], "db");
    assert_eq!(p["metadata"]["labels"]["apps.kubernetes.io/pod-index"], "1");
    assert_eq!(
        p["spec"]["volumes"][0]["persistentVolumeClaim"]["claimName"],
        "data-db-1"
    );
    assert_eq!(r.server.list("persistentvolumeclaims").len(), 3);

    r.server.edit("statefulsets", "default", "db", |s| {
        s["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2");
        s["spec"]["updateStrategy"]["rollingUpdate"]["partition"] = json!(1);
    });
    let image = |n: &str| r.get("pods", n)["spec"]["containers"][0]["image"].clone();
    r.until("2 and 1 are new", || {
        image("db-2") == "a:2" && image("db-1") == "a:2"
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.kubelet();
    assert_eq!(image("db-0"), "a:1", "below the partition nothing changes");
    r.server.edit("statefulsets", "default", "db", |s| {
        s["spec"]["updateStrategy"]["rollingUpdate"]["partition"] = json!(0)
    });
    r.until("all new", || {
        let s = r.get("statefulsets", "db")["status"].clone();
        image("db-0") == "a:2"
            && s["currentRevision"] == s["updateRevision"]
            && s["readyReplicas"] == 3
    })
    .await;
    r.server.edit("statefulsets", "default", "db", |s| {
        s["spec"]["replicas"] = json!(1)
    });
    eventually("the last one goes first", || async {
        names() == ["db-0", "db-1"]
    })
    .await;
    r.until("one is left", || names() == ["db-0"]).await;
    assert_eq!(
        r.server.list("persistentvolumeclaims").len(),
        3,
        "the data stays"
    );
}

#[tokio::test]
async fn a_pod_that_comes_back_does_not_start_on_a_claim_that_goes() {
    let r = start().await;
    r.server.create("statefulsets", json!({"metadata": {"name": "db"}, "spec": {
        "serviceName": "db", "replicas": 2, "selector": {"matchLabels": {"app": "db"}},
        "template": template("db", "a:1"), "podManagementPolicy": "OrderedReady", "revisionHistoryLimit": 10,
        "persistentVolumeClaimRetentionPolicy": {"whenScaled": "Delete", "whenDeleted": "Retain"},
        "updateStrategy": {"type": "RollingUpdate", "rollingUpdate": {"partition": 0}},
        "volumeClaimTemplates": [{"metadata": {"name": "data"}, "spec": {"accessModes": ["ReadWriteOnce"]}}]}}));
    r.until("both", || {
        r.get("statefulsets", "db")["status"]["readyReplicas"] == 2
    })
    .await;
    let claim = || r.get("persistentvolumeclaims", "data-db-1");
    let (old, pod) = (
        claim()["metadata"]["uid"].clone(),
        r.get("pods", "db-1")["metadata"]["uid"].clone(),
    );
    let replicas = |n: i32| {
        r.server.edit("statefulsets", "default", "db", |s| {
            s["spec"]["replicas"] = json!(n)
        })
    };
    replicas(1);
    eventually("it goes, and its claim with it", || async {
        !r.get("pods", "db-1")["metadata"]["deletionTimestamp"].is_null()
            && claim()["metadata"]["ownerReferences"][0]["uid"] == pod
    })
    .await;
    replicas(2);
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.kubelet();
    eventually("a new one", || async {
        let p = r.get("pods", "db-1");
        !p.is_null() && p["metadata"]["uid"] != pod
    })
    .await;
    let now = claim()["metadata"]["uid"].clone();
    assert!(now.is_string() && now != old, "with a claim of its own");
}

// ── Services, nodes, namespaces and the rest ──

#[tokio::test]
async fn endpoint_slices_follow_the_pods() {
    let r = start().await;
    r.server.create(
        "nodes",
        node("n1", json!({"topology.kubernetes.io/zone": "a"})),
    );
    r.server.create(
        "services",
        json!({"metadata": {"name": "web", "labels": {"x": "y"}}, "spec": {
        "selector": {"app": "web"}, "clusterIP": "10.0.0.10", "ipFamilies": ["IPv4"],
        "ports": [{"name": "http", "port": 80, "targetPort": "http", "protocol": "TCP"}]}}),
    );
    let slices = || r.server.list("endpointslices");
    eventually("an empty slice", || async { slices().len() == 1 }).await;
    let mut t = template("web", "a");
    t["spec"]["containers"][0]["ports"] =
        json!([{"name": "http", "containerPort": 8080, "protocol": "TCP"}]);
    r.server.create(
        "replicasets",
        json!({"metadata": {"name": "web"}, "spec": {
        "replicas": 2, "selector": {"matchLabels": {"app": "web"}}, "template": t}}),
    );
    r.until("two endpoints", || {
        slices().len() == 1
            && slices()[0]["endpoints"]
                .as_array()
                .is_some_and(|e| e.len() == 2)
    })
    .await;
    let s = &slices()[0];
    assert_eq!(
        s["ports"],
        json!([{"name": "http", "port": 8080, "protocol": "TCP"}])
    );
    assert_eq!(
        s["metadata"]["labels"],
        json!({"x": "y", "kubernetes.io/service-name": "web",
        "endpointslice.kubernetes.io/managed-by": "endpointslice-controller.k8s.io"})
    );
    assert_eq!(
        s["metadata"]["annotations"],
        json!({
        "endpoints.kubernetes.io/last-change-trigger-time": "2026-01-01T00:00:00Z"})
    );
    let e = &s["endpoints"][0];
    assert_eq!(
        (&e["zone"], &e["nodeName"], &e["conditions"]["ready"]),
        (&json!("a"), &json!("n1"), &json!(true))
    );
    let gone = r.pods("web")[0]["metadata"]["name"]
        .as_str()
        .unwrap()
        .to_string();
    r.server.edit("pods", "default", &gone, |p| {
        p["status"]["conditions"][0]["status"] = json!("False")
    });
    eventually("one is not ready", || async {
        slices()[0]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["conditions"]["ready"] == false)
            .count()
            == 1
    })
    .await;
    r.server.delete("services", "default", "web", None);
    eventually("the slice goes with its service", || async {
        slices().is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_silent_node_loses_its_pods_after_their_tolerations() {
    let mut c = quick();
    c.node_period = Duration::from_millis(100);
    c.node_grace = Duration::from_millis(1500);
    c.eviction_rate = 100.0;
    let r = start_with(c).await;
    for n in ["n1", "n2", "n3"] {
        r.server.create("nodes", node(n, json!({})));
    }
    let on = |name: &str, tolerations: Value| {
        json!({"metadata": {"name": name, "labels": {"app": name}}, "spec": {"nodeName": "n1",
            "tolerations": tolerations, "containers": [{"name": "c"}]},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}})
    };
    let unreachable = |s: Value| {
        json!([{"key": "node.kubernetes.io/unreachable", "operator": "Exists",
        "effect": "NoExecute", "tolerationSeconds": s}])
    };
    r.server.create("pods", on("now", json!([])));
    r.server.create("pods", on("soon", unreachable(json!(2))));
    r.server
        .create("pods", on("never", unreachable(json!(null))));
    let beat = |n: &str| {
        let now = chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S%.6fZ")
            .to_string();
        if r.server.get("leases", "kube-node-lease", n).is_none() {
            r.server.create(
                "leases",
                json!({"metadata": {"name": n, "namespace": "kube-node-lease"}, "spec": {}}),
            );
        }
        r.server.edit("leases", "kube-node-lease", n, |l| {
            l["spec"]["renewTime"] = json!(now)
        });
    };
    let taints = |n: &str| {
        let n = r.server.get("nodes", "", n).unwrap();
        let mut t: Vec<String> = n["spec"]["taints"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| {
                format!(
                    "{}:{}",
                    t["key"].as_str().unwrap(),
                    t["effect"].as_str().unwrap()
                )
            })
            .collect();
        t.sort();
        t
    };
    let start = tokio::time::Instant::now();
    eventually("n1 is unreachable", || async {
        beat("n2");
        beat("n3");
        taints("n1")
            == [
                "node.kubernetes.io/unreachable:NoExecute",
                "node.kubernetes.io/unreachable:NoSchedule",
            ]
    })
    .await;
    assert!(start.elapsed() > Duration::from_millis(1400));
    assert!(taints("n2").is_empty());
    let n = r.server.get("nodes", "", "n1").unwrap();
    assert_eq!(
        condition(&n, "Ready"),
        ("Unknown".into(), "NodeStatusUnknown".into())
    );
    let going = |p: &str| r.pods(p).is_empty();
    eventually("the first one has to go", || async {
        beat("n2");
        beat("n3");
        going("now")
    })
    .await;
    assert!(!going("soon"));
    assert_eq!(condition(&r.get("pods", "soon"), "Ready").0, "False");
    let p = r.get("pods", "now");
    assert_eq!(
        condition(&p, "DisruptionTarget").1,
        "DeletionByTaintManager"
    );
    eventually("the second one after its time", || async {
        beat("n2");
        beat("n3");
        going("soon")
    })
    .await;
    assert!(!going("never"));
    // It is back.
    r.server.edit("nodes", "", "n1", |n| {
        n["status"]["conditions"] = json!([{"type": "Ready", "status": "True", "lastHeartbeatTime": "2027-01-01T00:00:00Z"}])
    });
    eventually("the marks are gone", || async {
        ["n1", "n2", "n3"].iter().for_each(|n| beat(n));
        taints("n1").is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_namespace_begins_with_its_account_and_ends_with_nothing() {
    let r = start().await;
    r.server
        .create("namespaces", json!({"metadata": {"name": "team"}}));
    eventually("the account and the certificate", || async {
        r.server.get("serviceaccounts", "team", "default").is_some()
            && r.server
                .get("configmaps", "team", "kube-root-ca.crt")
                .is_some_and(|c| c["data"]["ca.crt"] == "the certificate")
    })
    .await;
    r.server
        .edit("configmaps", "team", "kube-root-ca.crt", |c| {
            c["data"] = json!({"ca.crt": "x"})
        });
    eventually("it is put right", || async {
        r.server
            .get("configmaps", "team", "kube-root-ca.crt")
            .unwrap()["data"]["ca.crt"]
            == "the certificate"
    })
    .await;
    let mut d = deployment("web", 2, "a");
    d["metadata"]["namespace"] = json!("team");
    r.server.create("deployments", d);
    r.until("pods", || {
        r.pods("web").iter().filter(|p| is_ready(p)).count() == 2
    })
    .await;
    r.server.delete("namespaces", "", "team", None);
    eventually("it says what it waits for", || async {
        r.server
            .get("namespaces", "", "team")
            .is_none_or(|n| condition(&n, "NamespaceContentRemaining").0 == "True")
    })
    .await;
    r.until("it is gone", || {
        r.server.get("namespaces", "", "team").is_none()
    })
    .await;
    for k in [
        "pods",
        "deployments",
        "replicasets",
        "serviceaccounts",
        "configmaps",
    ] {
        assert!(
            r.server
                .list(k)
                .iter()
                .all(|o| o["metadata"]["namespace"] != "team"),
            "{k}"
        );
    }
}

#[tokio::test]
async fn budgets_and_quotas_are_counted() {
    let r = start().await;
    r.server.create(
        "resourcequotas",
        json!({"metadata": {"name": "q"}, "spec": {"hard": {
        "pods": "10", "requests.cpu": "2", "count/replicasets.apps": "5"}}}),
    );
    let mut t = template("web", "a");
    t["spec"]["containers"][0]["resources"] = json!({"requests": {"cpu": "250m"}});
    r.server.create(
        "replicasets",
        json!({"metadata": {"name": "web"}, "spec": {
        "replicas": 4, "selector": {"matchLabels": {"app": "web"}}, "template": t}}),
    );
    r.server.create(
        "poddisruptionbudgets",
        json!({"metadata": {"name": "web"}, "spec": {
        "minAvailable": "50%", "selector": {"matchLabels": {"app": "web"}}}}),
    );
    r.until("the budget", || {
        let s = r.get("poddisruptionbudgets", "web")["status"].clone();
        (
            &s["currentHealthy"],
            &s["desiredHealthy"],
            &s["expectedPods"],
            &s["disruptionsAllowed"],
        ) == (&json!(4), &json!(2), &json!(4), &json!(2))
    })
    .await;
    assert_eq!(
        condition(&r.get("poddisruptionbudgets", "web"), "DisruptionAllowed"),
        ("True".into(), "SufficientPods".into())
    );
    eventually("the quota", || async {
        r.get("resourcequotas", "q")["status"]["used"]
            == json!({"pods": "4", "requests.cpu": "1", "count/replicasets.apps": "1"})
    })
    .await;
    r.server.edit("replicasets", "default", "web", |s| {
        s["spec"]["replicas"] = json!(1)
    });
    r.until("less", || {
        r.get("resourcequotas", "q")["status"]["used"]["requests.cpu"] == "250m"
    })
    .await;
}

#[tokio::test]
async fn one_pod_that_cannot_be_ended_holds_up_no_other() {
    let mut c = quick();
    c.lost_node_grace = Duration::from_millis(200);
    let r = start_with(c).await;
    r.server
        .fail_when(|s| (s.method != "GET" && s.path.contains("/pods/p-0")).then_some(403));
    for i in 0..20 {
        r.server.create(
            "pods",
            json!({"metadata": {"name": format!("p-{i}"), "labels": {"app": "lost"}},
                "spec": {"nodeName": "nowhere", "containers": [{"name": "c"}]},
                "status": {"phase": "Running"}}),
        );
    }
    within(Duration::from_secs(5), "all others go", || async {
        r.pods("lost").len() == 1
    })
    .await;
    assert_eq!(r.pods("lost")[0]["metadata"]["name"], "p-0");
}

#[tokio::test]
async fn an_apiserver_that_is_away_for_a_while() {
    let r = start().await;
    r.server.create("deployments", deployment("web", 4, "a:1"));
    r.until("version 1", || r.rolled_out("web")).await;
    r.server.edit("deployments", "default", "web", |d| {
        d["spec"]["template"]["spec"]["containers"][0]["image"] = json!("a:2")
    });
    // Nothing answers, the watches end, and the history from before is gone
    // when it is back.
    r.server.break_watches(true);
    r.server.fail_when(|_| Some(503));
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        r.kubelet();
    }
    let lost = r.pods("web")[0]["metadata"]["name"]
        .as_str()
        .unwrap()
        .to_string();
    r.server.delete("pods", "default", &lost, None);
    r.kubelet();
    r.server.compact();
    r.server.fail_nothing();
    r.server.break_watches(false);
    r.until("version 2", || {
        r.rolled_out("web") && r.sets_of("web").len() == 2
    })
    .await;
    assert_eq!(r.pods("web").len(), 4);
}

/// Keeps the warnings of the program.
#[derive(Clone, Default)]
struct Warnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
        *m.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, e: &tracing::Event<'_>) {
        struct Text(String);
        impl tracing::field::Visit for Text {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                self.0 += &format!("{f}={v:?} ");
            }
        }
        let mut t = Text(String::new());
        e.record(&mut t);
        self.0.lock().unwrap().push(t.0);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_list_that_is_refused_is_told() {
    let told = Warnings::default();
    let _on = tracing::subscriber::set_default(told.clone());
    let server = FakeServer::start().await;
    server.fail_when(|s| (s.resource == "poddisruptionbudgets").then_some(403));
    let stop = CancellationToken::new();
    tokio::spawn(run(server.client(), quick(), stop.clone()));
    let _r = Running { server, stop };
    let has = |parts: &[&str]| {
        let all = told.0.lock().unwrap();
        all.iter().any(|t| parts.iter().all(|p| t.contains(p)))
    };
    eventually("the refusal", || async {
        has(&["poddisruptionbudgets", "refused"])
    })
    .await;
    within(Duration::from_secs(40), "what is missing", || async {
        has(&["budgets", "not known yet"])
    })
    .await;
}
