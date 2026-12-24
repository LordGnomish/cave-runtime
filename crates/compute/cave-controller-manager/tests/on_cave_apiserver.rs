// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The controllers and the scheduler on the apiserver of this workspace, over
//! HTTP. Every program is somebody of its own and has what its default role
//! gives it: a request that is refused ends the test.

#[path = "../../cave-scheduler/tests/common/mod.rs"]
mod common;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use cave_apiserver::access::{Access, Decision, Identity};
use cave_apiserver::api::body::content_type;
use cave_controller_manager::run::{ControllerManagerConfig, run_as};
use cave_scheduler::client::leader::LeaderConfig;
use cave_scheduler::run::SchedulerConfig;
use common::{from, within};
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{ConfigMap, Event, Namespace, Node, Pod, Service, ServiceAccount};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams, PostParams};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const NODES: [&str; 3] = ["n1", "n2", "n3"];

struct Server {
    port: u16,
    access: Access,
    refused: Mutex<Vec<String>>,
}

/// Who is who: here the token is the name of the user.
fn identity(request: &Request) -> Option<Identity> {
    let token = request.headers().get("authorization")?.to_str().ok()?;
    let user = token.strip_prefix("Bearer ")?.to_string();
    let group = match &*user {
        "admin" => "system:masters",
        node if node.starts_with("system:node:") => "system:nodes",
        account if account.starts_with("system:serviceaccount:") => "system:serviceaccounts",
        _ => "others",
    };
    Some(Identity {
        user,
        groups: vec![group.into()],
    })
}

/// Lets through what the roles in the store allow, as a cluster does it.
async fn guard(State(server): State<Arc<Server>>, mut request: Request, next: Next) -> Response {
    let who = identity(&request);
    let line = format!(
        "{} {} {}",
        who.as_ref().map_or("nobody", |who| &who.user),
        request.method(),
        request.uri()
    );
    let refuse = |answer: Response| {
        server.refused.lock().unwrap().push(line.clone());
        answer
    };
    let access = &server.access;
    let decision = access.decide(who.as_ref(), request.method(), request.uri());
    let no_create = |who| access.no_create(who, request.method(), request.uri());
    if let Some(answer) = who.as_ref().and_then(no_create) {
        request.extensions_mut().insert(answer);
    }
    match decision {
        Decision::Allowed => next.run(request).await,
        Decision::AllowedTo(node) => {
            request.extensions_mut().insert(node);
            next.run(request).await
        }
        Decision::Refused(refusal) => refuse(refusal.into_response()),
        Decision::AllowedFor(check) => {
            let (head, body) = request.into_parts();
            let body = to_bytes(body, 4 << 20).await.unwrap();
            match check.examine(content_type(&head.headers), &body) {
                Ok(()) => next.run(Request::from_parts(head, Body::from(body))).await,
                Err(refusal) => refuse(refusal.into_response()),
            }
        }
    }
}

impl Server {
    async fn start() -> Arc<Self> {
        let store = cave_apiserver::new_state();
        cave_apiserver::default_roles::create(&store);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(Server {
            port: listener.local_addr().unwrap().port(),
            access: Access::new(store.clone()),
            refused: Mutex::default(),
        });
        let app = cave_apiserver::router(store)
            .fallback(cave_apiserver::api::serve::no_such_path)
            .layer(axum::middleware::from_fn_with_state(server.clone(), guard));
        // Otherwise every connection gets a copy of all routes.
        let app = app.into_make_service();
        tokio::spawn(async move { axum::serve(listener, app).await });
        server
    }

    fn client(&self, user: &str) -> kube::Client {
        let url = format!("http://127.0.0.1:{}", self.port);
        let mut config = kube::Config::new(url.parse().unwrap());
        config.auth_info.token = Some(user.to_string().into());
        common::kube_client(config)
    }

    /// Starts the controllers and the scheduler, as `name`.
    fn programs(self: &Arc<Self>, name: &str) -> CancellationToken {
        let stop = CancellationToken::new();
        let leader = |lock: &str| {
            Some(LeaderConfig {
                identity: name.into(),
                retry_period: Duration::from_millis(500),
                ..LeaderConfig::named(lock)
            })
        };
        let config = ControllerManagerConfig {
            leader: leader("kube-controller-manager"),
            root_ca: Some("the certificate".into()),
            ..Default::default()
        };
        let server = self.clone();
        tokio::spawn(run_as(
            self.client("system:kube-controller-manager"),
            move |name| server.client(&format!("system:serviceaccount:kube-system:{name}")),
            config,
            stop.clone(),
        ));
        let config = SchedulerConfig {
            leader: leader("kube-scheduler"),
            ..Default::default()
        };
        let client = self.client("system:kube-scheduler");
        tokio::spawn(cave_scheduler::run::run(client, config, stop.clone()));
        stop
    }
}

/// A node: it registers itself, runs the pods it is given and ends those that
/// are to go.
async fn kubelet(client: kube::Client, name: &'static str) {
    let nodes: Api<Node> = Api::all(client.clone());
    let resources = json!({"cpu": "8", "memory": "16Gi", "pods": "110"});
    let node = json!({"metadata": {"name": name, "labels": {"kubernetes.io/hostname": name}},
        "status": {"allocatable": resources, "capacity": resources,
            "conditions": [{"type": "Ready", "status": "True"}]}});
    let node = nodes.create(&PostParams::default(), &from(node)).await;
    let owner = json!([{"apiVersion": "v1", "kind": "Node", "name": name,
        "uid": node.unwrap().metadata.uid}]);
    let leases: Api<Lease> = Api::namespaced(client.clone(), "kube-node-lease");
    let lease = json!({"metadata": {"name": name, "ownerReferences": owner},
        "spec": {"holderIdentity": name, "leaseDurationSeconds": 40}});
    leases
        .create(&PostParams::default(), &from(lease))
        .await
        .unwrap();
    let all: Api<Pod> = Api::all(client.clone());
    let own = ListParams::default().fields(&format!("spec.nodeName={name}"));
    let mut round = 0;
    loop {
        if round % 50 == 0 {
            let now = k8s_openapi::jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S.%6fZ");
            let beat = json!({"spec": {"renewTime": now.to_string()}});
            leases
                .patch(name, &PatchParams::default(), &Patch::Merge(beat))
                .await
                .unwrap();
        }
        round += 1;
        for pod in all.list(&own).await.unwrap() {
            let pods: Api<Pod> = Api::namespaced(client.clone(), &pod.metadata.namespace.unwrap());
            let pod_name = pod.metadata.name.unwrap();
            let phase = pod.status.unwrap_or_default().phase;
            // The pod can go in between.
            if pod.metadata.deletion_timestamp.is_some() {
                let now = DeleteParams::default().grace_period(0);
                let _ = pods.delete(&pod_name, &now).await;
            } else if phase.as_deref() == Some("Pending") {
                let status = json!({"status": {"phase": "Running", "podIP": "192.0.2.7",
                    "podIPs": [{"ip": "192.0.2.7"}],
                    "conditions": [{"type": "Ready", "status": "True",
                        "lastTransitionTime": "2026-01-01T00:00:00Z"}]}});
                let _ = pods
                    .patch_status(
                        &pod_name,
                        &PatchParams::default(),
                        &Patch::Strategic(status),
                    )
                    .await;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

struct World {
    client: kube::Client,
}

impl World {
    fn api<K>(&self) -> Api<K>
    where
        K: kube::Resource<Scope = k8s_openapi::NamespaceResourceScope, DynamicType = ()>,
    {
        Api::namespaced(self.client.clone(), "shop")
    }

    async fn apply<K>(&self, name: &str, object: Value)
    where
        K: kube::Resource<Scope = k8s_openapi::NamespaceResourceScope, DynamicType = ()>
            + Clone
            + std::fmt::Debug
            + serde::de::DeserializeOwned,
    {
        let mut object = object;
        object["apiVersion"] = json!(K::api_version(&()));
        object["kind"] = json!(K::kind(&()));
        object["metadata"]["name"] = json!(name);
        let how = PatchParams::apply("kubectl");
        let sent = self
            .api::<K>()
            .patch(name, &how, &Patch::Apply(object))
            .await;
        sent.unwrap_or_else(|e| panic!("{name}: {e}"));
    }

    async fn pods(&self, app: &str) -> Vec<Pod> {
        let of = ListParams::default().labels(&format!("app={app}"));
        self.api::<Pod>().list(&of).await.unwrap().items
    }

    async fn sees(&self, what: &str, check: impl AsyncFn() -> bool) {
        within(Duration::from_secs(30), what, || check()).await;
    }

    async fn available(&self, name: &str) -> i32 {
        let d = self.api::<Deployment>().get(name).await.unwrap();
        let status = d.status.unwrap_or_default();
        let up_to_date = status.observed_generation == d.metadata.generation
            && status.replicas == status.updated_replicas;
        if up_to_date {
            status.available_replicas.unwrap_or(0)
        } else {
            -1
        }
    }
}

fn template(app: &str, image: &str) -> Value {
    json!({"metadata": {"labels": {"app": app}}, "spec": {"containers": [
        {"name": "c", "image": image, "ports": [{"name": "http", "containerPort": 8080}],
         "resources": {"requests": {"cpu": "100m", "memory": "64Mi"}}}]}})
}

fn workload(app: &str, image: &str, more: Value) -> Value {
    let mut spec =
        json!({"selector": {"matchLabels": {"app": app}}, "template": template(app, image)});
    for (field, value) in more.as_object().unwrap() {
        spec[field] = value.clone();
    }
    json!({"spec": spec})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deployment_becomes_pods_on_nodes() {
    let server = Server::start().await;
    for name in NODES {
        tokio::spawn(kubelet(server.client(&format!("system:node:{name}")), name));
    }
    let first = server.programs("one");
    let w = World {
        client: server.client("admin"),
    };
    let spaces: Api<Namespace> = Api::all(w.client.clone());
    let shop = from(json!({"metadata": {"name": "shop"}}));
    spaces.create(&PostParams::default(), &shop).await.unwrap();
    w.sees("what every namespace has", async || {
        let account = w.api::<ServiceAccount>().get_opt("default").await.unwrap();
        let root = w.api::<ConfigMap>().get_opt("kube-root-ca.crt").await;
        account.is_some() && root.unwrap().is_some()
    })
    .await;

    // A manifest becomes a replica set, pods, and pods on nodes.
    w.apply::<Service>(
        "web",
        json!({"spec": {"selector": {"app": "web"}, "ports": [{"port": 80, "targetPort": "http"}]}}),
    )
    .await;
    w.apply::<PodDisruptionBudget>(
        "web",
        json!({"spec": {"minAvailable": 2, "selector": {"matchLabels": {"app": "web"}}}}),
    )
    .await;
    let web = |image: &str| workload("web", image, json!({"replicas": 3}));
    w.apply::<Deployment>("web", web("example.com/web:1")).await;
    w.sees("three are available", async || {
        w.available("web").await == 3
    })
    .await;
    let on: BTreeSet<_> = w
        .pods("web")
        .await
        .into_iter()
        .map(|p| p.spec.unwrap().node_name.unwrap())
        .collect();
    assert_eq!(on.len(), 3, "they are spread over the nodes");
    let d = w.api::<Deployment>().get("web").await.unwrap();
    let notes = d.metadata.annotations.unwrap();
    assert_eq!(notes["deployment.kubernetes.io/revision"], "1");
    w.sees("the service has their addresses", async || {
        let slices = w.api::<EndpointSlice>().list(&Default::default()).await;
        let slices = slices.unwrap().items;
        slices
            .iter()
            .flat_map(|s| s.endpoints.iter().flatten())
            .count()
            == 3
    })
    .await;
    w.sees("one may be missing", async || {
        let budget = w.api::<PodDisruptionBudget>().get("web").await.unwrap();
        budget.status.unwrap_or_default().disruptions_allowed == Some(1)
    })
    .await;

    // A second instance waits for the first.
    let second = server.programs("two");

    // More of them, and another version.
    let five = json!({"spec": {"replicas": 5}});
    w.api::<Deployment>()
        .patch_scale("web", &PatchParams::default(), &Patch::Merge(five))
        .await
        .unwrap();
    w.sees("five are available", async || w.available("web").await == 5)
        .await;
    let least = Arc::new(AtomicUsize::new(5));
    let (watched, pods) = (least.clone(), w.api::<Pod>());
    let watching = tokio::spawn(async move {
        loop {
            let all = pods.list(&ListParams::default().labels("app=web")).await;
            let ready = all.unwrap().items.into_iter().filter(|p| {
                let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
                p.metadata.deletion_timestamp.is_none() && phase == Some("Running")
            });
            watched.fetch_min(ready.count(), Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let image = json!({"spec": {"template": {"spec": {"containers": [
        {"name": "c", "image": "example.com/web:2"}]}}}});
    w.api::<Deployment>()
        .patch("web", &PatchParams::default(), &Patch::Strategic(image))
        .await
        .unwrap();
    w.sees("five of the new version", async || {
        let pods = w.pods("web").await;
        let new = |p: &Pod| {
            p.spec.as_ref().unwrap().containers[0].image.as_deref() == Some("example.com/web:2")
        };
        w.available("web").await == 5 && pods.len() == 5 && pods.iter().all(new)
    })
    .await;
    watching.abort();
    assert!(
        least.load(Ordering::SeqCst) >= 4,
        "never less than 75% of five"
    );
    let sets = w
        .api::<ReplicaSet>()
        .list(&Default::default())
        .await
        .unwrap();
    let mut sizes: Vec<_> = sets
        .items
        .iter()
        .map(|s| s.spec.as_ref().unwrap().replicas)
        .collect();
    sizes.sort();
    assert_eq!(sizes, [Some(0), Some(5)]);

    // The others. A cron job that has missed its times starts one job.
    w.apply::<StatefulSet>(
        "db",
        workload(
            "db",
            "example.com/db:1",
            json!({"replicas": 2, "serviceName": "db"}),
        ),
    )
    .await;
    w.apply::<DaemonSet>("agent", workload("agent", "example.com/agent:1", json!({})))
        .await;
    let mut pod = template("tick", "example.com/tick:1");
    pod["spec"]["restartPolicy"] = json!("Never");
    w.apply::<CronJob>(
        "tick",
        json!({"spec": {"schedule": "* * * * *", "concurrencyPolicy": "Forbid",
            "jobTemplate": {"spec": {"template": pod}}}}),
    )
    .await;
    let old = k8s_openapi::jiff::Timestamp::now() - Duration::from_secs(600);
    let old = old.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
    let missed = json!({"status": {"lastScheduleTime": old}});
    w.api::<CronJob>()
        .patch_status("tick", &PatchParams::default(), &Patch::Merge(missed))
        .await
        .unwrap();
    w.sees("they run", async || {
        let (db, agent, tick) = (
            w.pods("db").await,
            w.pods("agent").await,
            w.pods("tick").await,
        );
        let mut names: Vec<_> = db
            .iter()
            .map(|p| p.metadata.name.clone().unwrap())
            .collect();
        names.sort();
        let on_nodes = agent
            .iter()
            .filter(|p| p.spec.as_ref().unwrap().node_name.is_some());
        names == ["db-0", "db-1"] && on_nodes.count() == 3 && tick.len() == 1
    })
    .await;
    let jobs = w.api::<Job>().list(&Default::default()).await.unwrap();
    assert_eq!(jobs.items.len(), 1);

    // There is one lease for two, and the second takes over when the first ends.
    let leases: Api<Lease> = Api::namespaced(w.client.clone(), "kube-system");
    let holders = async || {
        let mut holders = Vec::new();
        for lock in ["kube-controller-manager", "kube-scheduler"] {
            let lease = leases.get(lock).await.unwrap();
            holders.push(lease.spec.unwrap().holder_identity.unwrap());
        }
        holders
    };
    assert_eq!(holders().await, ["one", "one"]);
    first.cancel();
    w.sees("the second leads", async || {
        holders().await == ["two", "two"]
    })
    .await;
    let six = json!({"spec": {"replicas": 6}});
    w.api::<Deployment>()
        .patch_scale("web", &PatchParams::default(), &Patch::Merge(six))
        .await
        .unwrap();
    w.sees("six are available", async || w.available("web").await == 6)
        .await;

    // Nobody did anything twice.
    let events = w.api::<Event>().list(&Default::default()).await.unwrap();
    let assigned: Vec<_> = events
        .items
        .iter()
        .filter(|e| e.reason.as_deref() == Some("Scheduled"))
        .filter_map(|e| e.involved_object.name.clone())
        .collect();
    let once: BTreeSet<_> = assigned.iter().collect();
    assert_eq!((once.len(), once.is_empty()), (assigned.len(), false));

    // With the deployment everything goes that belongs to it.
    w.api::<Deployment>()
        .delete("web", &DeleteParams::default())
        .await
        .unwrap();
    w.sees("sets and pods are gone", async || {
        let sets = w
            .api::<ReplicaSet>()
            .list(&Default::default())
            .await
            .unwrap();
        sets.items.is_empty() && w.pods("web").await.is_empty()
    })
    .await;
    spaces
        .delete("shop", &DeleteParams::default())
        .await
        .unwrap();
    w.sees("the namespace is gone", async || {
        spaces.get_opt("shop").await.unwrap().is_none()
    })
    .await;

    second.cancel();
    let refused = server.refused.lock().unwrap().clone();
    let refused: BTreeSet<_> = refused.into_iter().collect();
    assert!(refused.is_empty(), "refused: {refused:#?}");
}
