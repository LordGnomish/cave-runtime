// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The controllers as they run, against an apiserver in memory. The test does
//! what the scheduler and the kubelets do: it gives pods nodes and phases.

#[path = "../../cave-scheduler/tests/common/mod.rs"]
mod common;

use cave_controller_manager::run::{ControllerManagerConfig, run};
use common::eventually;
use common::fake::FakeServer;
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
        self.server.edit("pods", ns, name, |p| {
            p["spec"]["nodeName"] = json!("n1");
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
        l.sort_by_key(|r| revision(r));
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
async fn an_apiserver_with_moods() {
    let r = start().await;
    let n = std::sync::atomic::AtomicUsize::new(0);
    r.server.fail_when(move |s| {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (s.method != "GET" && i % 3 == 0).then_some([409, 429, 500, 503][i % 4])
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
