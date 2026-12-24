// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The controllers as they run: each watches the objects it is responsible
//! for and writes what is missing.
//!
//! All of them share one local copy of every resource ([`Ctx`]). The answers
//! to their own writes go into that copy at once, so a controller never acts
//! on a state from before its last write; that does the job of the
//! expectations of upstream. The types are those of `k8s-openapi`, the rules
//! those of kube-controller-manager 1.36.

mod accounts;
mod common;
mod cronjob;
mod daemonset;
mod deployment;
mod disruption;
mod endpoints;
mod gc;
mod history;
mod job;
mod namespace;
mod node_lifecycle;
mod quota;
mod replicaset;
pub mod schedule;
mod statefulset;

use cave_scheduler::client::events::{EventApi, Recorder};
use cave_scheduler::client::gate::{WriteGate, gated};
use cave_scheduler::client::informer::{Object, Store};
use cave_scheduler::client::leader::{LeaderConfig, LeaderElector, identity};
use futures::FutureExt;
use futures::future::BoxFuture;
use k8s_openapi::api::apps::v1::{
    ControllerRevision, DaemonSet, Deployment, ReplicaSet, StatefulSet,
};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{
    ConfigMap, Namespace, Node, PersistentVolumeClaim, Pod, ResourceQuota, Service, ServiceAccount,
};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use k8s_openapi::api::rbac::v1::{ClusterRoleBinding, RoleRef, Subject};
use kube::api::ListParams;
use kube::{Api, Client};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub use cave_scheduler::run::RunError;

/// How the controllers run.
#[derive(Clone, Debug)]
pub struct ControllerManagerConfig {
    /// The lease it holds while it works. `None`: it is the only one.
    pub leader: Option<LeaderConfig>,
    /// The certificate of the apiserver for pods, in PEM. It is put into the
    /// ConfigMap `kube-root-ca.crt` of every namespace.
    pub root_ca: Option<String>,
    /// How often the nodes are looked at, how long one may be silent, and how
    /// long a new one may take until it says something.
    pub node_period: Duration,
    pub node_grace: Duration,
    pub node_startup_grace: Duration,
    /// Nodes per second from which the pods are sent away, and the same for a
    /// zone in which most nodes are silent.
    pub eviction_rate: f64,
    pub slow_eviction_rate: f64,
    /// The first pause of a Job after a pod failed, and the longest.
    pub job_backoff: Duration,
    pub job_backoff_limit: Duration,
    /// Pods that have ended and that nobody controls: from this number on the
    /// oldest are deleted.
    pub ended_pods: usize,
    /// How long a pod on a node that does not exist stays.
    pub lost_node_grace: Duration,
    /// How often the resources of the server are looked up, and how often the
    /// quotas are counted anew.
    pub discovery_period: Duration,
    pub quota_period: Duration,
}

impl Default for ControllerManagerConfig {
    fn default() -> Self {
        let s = Duration::from_secs;
        ControllerManagerConfig {
            leader: Some(LeaderConfig::named("kube-controller-manager")),
            root_ca: None,
            node_period: s(5),
            node_grace: s(50),
            node_startup_grace: s(60),
            eviction_rate: 0.1,
            slow_eviction_rate: 0.01,
            job_backoff: s(10),
            job_backoff_limit: s(600),
            ended_pods: 12_500,
            lost_node_grace: s(40),
            discovery_period: s(30),
            quota_period: s(300),
        }
    }
}

/// The controllers, by the name of their ServiceAccount in `kube-system`. The
/// bootstrap policy of Kubernetes binds the ClusterRole
/// `system:controller:<name>` to each, so [`run_as`] needs no other rights.
pub const CONTROLLERS: [&str; 16] = [
    "generic-garbage-collector",
    "replicaset-controller",
    "deployment-controller",
    "job-controller",
    "ttl-after-finished-controller",
    "endpointslice-controller",
    "namespace-controller",
    "daemon-set-controller",
    "statefulset-controller",
    "cronjob-controller",
    "node-controller",
    "pod-garbage-collector",
    "service-account-controller",
    "root-ca-cert-publisher",
    "disruption-controller",
    "resourcequota-controller",
];

/// The ClusterRoles that [`run`] needs, where one identity has them all, see
/// [`role_bindings`]. They are from the bootstrap policy of Kubernetes.
pub const ROLES: [&str; 17] = [
    "system:kube-controller-manager",
    "system:controller:generic-garbage-collector",
    "system:controller:replicaset-controller",
    "system:controller:deployment-controller",
    "system:controller:job-controller",
    "system:controller:ttl-after-finished-controller",
    "system:controller:endpointslice-controller",
    "system:controller:namespace-controller",
    "system:controller:daemon-set-controller",
    "system:controller:statefulset-controller",
    "system:controller:cronjob-controller",
    "system:controller:node-controller",
    "system:controller:pod-garbage-collector",
    "system:controller:service-account-controller",
    "system:controller:root-ca-cert-publisher",
    "system:controller:disruption-controller",
    "system:controller:resourcequota-controller",
];

/// Binds [`ROLES`] to a user, usually `system:kube-controller-manager`. The
/// first is bound to that user by the bootstrap policy already.
pub fn role_bindings(user: &str) -> Vec<ClusterRoleBinding> {
    let bind = |role: &&str| ClusterRoleBinding {
        metadata: kube::api::ObjectMeta {
            name: Some(format!("cave:{}", role.trim_start_matches("system:"))),
            ..Default::default()
        },
        role_ref: RoleRef {
            api_group: Some("rbac.authorization.k8s.io".into()),
            kind: "ClusterRole".into(),
            name: role.to_string(),
        },
        subjects: Some(vec![Subject {
            api_group: Some("rbac.authorization.k8s.io".into()),
            kind: "User".into(),
            name: user.into(),
            namespace: None,
        }]),
    };
    ROLES.iter().map(bind).collect()
}

macro_rules! stores {
    ($($field:ident: $kind:ty),* $(,)?) => {
        /// The local copies, one for each resource.
        #[derive(Default)]
        struct Stores { $($field: Arc<Store<$kind>>),* }

        impl Stores {
            fn follow(&self, client: &Client, stop: &CancellationToken) {
                $(
                    let mut lp = ListParams::default();
                    if stringify!($field) == "root_cas" {
                        lp = lp.fields(&format!("metadata.name={}", accounts::ROOT_CA));
                    }
                    self.$field.clone().spawn(Api::<$kind>::all(client.clone()), lp, stop.clone());
                )*
            }

            async fn synced(&self) { $(self.$field.synced().await;)* }

            fn missing(&self) -> Vec<&'static str> {
                let mut all = Vec::new();
                $(if !self.$field.is_synced() { all.push(stringify!($field)); })*
                all
            }
        }
    };
}

stores! {
    pods: Pod,
    nodes: Node,
    namespaces: Namespace,
    services: Service,
    service_accounts: ServiceAccount,
    root_cas: ConfigMap,
    claims: PersistentVolumeClaim,
    quotas: ResourceQuota,
    replica_sets: ReplicaSet,
    deployments: Deployment,
    stateful_sets: StatefulSet,
    daemon_sets: DaemonSet,
    revisions: ControllerRevision,
    jobs: Job,
    cron_jobs: CronJob,
    slices: EndpointSlice,
    budgets: PodDisruptionBudget,
    leases: Lease,
}

/// What every controller has. The client is its own, the rest is shared.
#[derive(Clone)]
struct Ctx {
    client: Client,
    config: ControllerManagerConfig,
    events: Recorder,
    s: Arc<Stores>,
    /// Every resource that can be deleted, only with the metadata.
    all: Arc<gc::Resources>,
    stop: CancellationToken,
}

type Work = BoxFuture<'static, ()>;

/// [`run_as`] with one identity for everything. It needs the rights of
/// [`role_bindings`].
pub async fn run(
    client: Client,
    config: ControllerManagerConfig,
    stop: CancellationToken,
) -> Result<(), RunError> {
    let same = client.clone();
    run_as(client, move |_| same.clone(), config, stop).await
}

/// Runs the controllers until `stop`, or until the lease is lost. Then nothing
/// is written any more, and the caller may call it again.
///
/// `client` holds the lease, reads and writes the events; that is what
/// `system:kube-controller-manager` may do. What a controller changes goes
/// through the client that `client_of` gives for its name, one of
/// [`CONTROLLERS`].
pub async fn run_as(
    client: Client,
    client_of: impl Fn(&str) -> Client + Send,
    config: ControllerManagerConfig,
    stop: CancellationToken,
) -> Result<(), RunError> {
    let clients: HashMap<&str, Client> = CONTROLLERS.map(|c| (c, client_of(c))).into();
    let elector = config
        .leader
        .clone()
        .map(|l| LeaderElector::new(client.clone(), l));
    let gate = match &elector {
        Some(e) => match e.acquire(&stop).await {
            Some(g) => g,
            None => return Ok(()),
        },
        None => WriteGate::open(),
    };
    let end = stop.child_token();
    // A caller that drops this future ends everything that belongs to it.
    let _guard = end.clone().drop_guard();
    let _closed = CloseOnDrop(gate.clone());
    let client = gated(client, gate.clone());
    let ctx = Ctx {
        events: Recorder::start(
            client.clone(),
            EventApi::Core,
            "kube-controller-manager",
            identity(),
            end.clone(),
        ),
        client: client.clone(),
        config,
        s: Arc::default(),
        all: Arc::default(),
        stop: end.clone(),
    };
    let own: HashMap<&str, Arc<Ctx>> = clients
        .into_iter()
        .map(|(name, c)| {
            let client = gated(c, gate.clone());
            (
                name,
                Arc::new(Ctx {
                    client,
                    ..ctx.clone()
                }),
            )
        })
        .collect();

    // Each registers what it wants to know before anything is read.
    let mut work: Vec<(&str, Work)> = vec![
        (
            "discovery",
            gc::start_discovery(&own["generic-garbage-collector"]),
        ),
        (
            "ReplicaSets",
            replicaset::start(&own["replicaset-controller"]),
        ),
        (
            "Deployments",
            deployment::start(&own["deployment-controller"]),
        ),
        ("Jobs", job::start(&own["job-controller"])),
        (
            "time to live of Jobs",
            job::start_ttl(&own["ttl-after-finished-controller"]),
        ),
        (
            "endpoint slices",
            endpoints::start(&own["endpointslice-controller"]),
        ),
        (
            "DaemonSets",
            daemonset::start(&own["daemon-set-controller"]),
        ),
        (
            "StatefulSets",
            statefulset::start(&own["statefulset-controller"]),
        ),
        ("CronJobs", cronjob::start(&own["cronjob-controller"])),
        (
            "node life cycle",
            node_lifecycle::start(&own["node-controller"]),
        ),
        (
            "eviction",
            node_lifecycle::start_eviction(&own["node-controller"]),
        ),
        (
            "pod garbage collector",
            node_lifecycle::start_pod_gc(&own["pod-garbage-collector"]),
        ),
        (
            "accounts",
            accounts::start(
                &own["service-account-controller"],
                &own["root-ca-cert-publisher"],
            ),
        ),
        (
            "disruption budgets",
            disruption::start(&own["disruption-controller"]),
        ),
        ("quotas", quota::start(&own["resourcequota-controller"])),
    ];
    // cave-apiserver does the work of two of them itself. Never both do it.
    let by_server = tokio::select! {
        answer = server_collects(&client) => Some(answer),
        _ = end.cancelled() => None,
        _ = gate.lost() => None,
    };
    if by_server == Some(false) {
        let collector = &own["generic-garbage-collector"];
        work.push(("garbage collector", gc::start(collector)));
        let namespaces = &own["namespace-controller"];
        work.push(("namespaces", namespace::start(namespaces)));
    }
    ctx.s.follow(&client, &end);
    let ended = async {
        tokio::select! {
            _ = end.cancelled() => {}
            _ = gate.lost() => {}
        }
    };
    tokio::pin!(ended);
    let late = async {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            tracing::warn!(missing = ?ctx.s.missing(), "not known yet, no controller starts before");
        }
    };
    let ready = tokio::select! {
        _ = &mut ended => false,
        _ = ctx.s.synced() => true,
        _ = late => false,
    };
    let mut set = JoinSet::new();
    let mut early = None;
    if ready {
        tracing::info!("the controllers start");
        set = start_all(work);
        early = tokio::select! {
            biased;
            _ = ended => None,
            name = first_end(&mut set) => Some(name),
        };
    }
    let lost = !gate.may_write() && !stop.is_cancelled();
    end.cancel();
    set.shutdown().await;
    if let Some(e) = elector {
        e.release(&gate).await;
    }
    match early {
        _ if lost => Err(RunError::LeaseLost),
        // They all end together, unless something went wrong.
        Some(name) if !stop.is_cancelled() => Err(RunError::Ended(name)),
        _ => Ok(()),
    }
}

/// Whether the server deletes what belongs to a deleted object, and what is in
/// a deleted namespace, itself. It says so in a header of `/version`, which
/// everybody may ask for. Waits until there is an answer.
async fn server_collects(client: &Client) -> bool {
    loop {
        let request = http::Request::get("/version").body(kube::client::Body::empty());
        match client.send(request.expect("the path is valid")).await {
            Ok(answer) if !answer.status().is_server_error() => {
                return answer.headers().contains_key("cave-collects");
            }
            Ok(answer) => tracing::debug!(status = %answer.status(), "no version"),
            Err(e) => tracing::debug!(error = %e, "no version"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn start_all(work: Vec<(&'static str, Work)>) -> JoinSet<&'static str> {
    let mut set = JoinSet::new();
    for (name, w) in work {
        set.spawn(async move {
            if AssertUnwindSafe(w).catch_unwind().await.is_err() {
                tracing::error!(%name, "the controller panicked");
            }
            name
        });
    }
    set
}

/// The first controller that ends, for whatever reason.
async fn first_end(set: &mut JoinSet<&'static str>) -> &'static str {
    match set.join_next().await {
        Some(Ok(name)) => name,
        _ => "a controller",
    }
}

struct CloseOnDrop(WriteGate);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The key of an object, as the queues hold it.
fn key<K: Object>(o: &K) -> String {
    o.key()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_controller_that_ends_is_noticed() {
        let waits = || -> Work { Box::pin(std::future::pending()) };
        let mut set = start_all(vec![
            ("a", waits()),
            ("b", Box::pin(async {})),
            ("c", waits()),
        ]);
        assert_eq!(first_end(&mut set).await, "b");
        let mut set = start_all(vec![
            ("a", Box::pin(async { panic!("no") })),
            ("b", waits()),
        ]);
        assert_eq!(first_end(&mut set).await, "a");
    }
}
