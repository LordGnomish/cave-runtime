// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The scheduler as it runs: it watches pods and nodes, gives each pod a node
//! and writes that down with a binding.
//!
//! One pod is decided on at a time, against [`node::World`], which the watch
//! keeps true and which also has the decisions that are still on their way to
//! the server. The writes run beside that. The rules are those of the default
//! profile of kube-scheduler 1.36 ([`plugins`], [`volumes`], [`preempt`]).

pub mod node;
pub mod pending;
pub mod plugins;
pub mod preempt;
pub mod volumes;

use crate::client::events::{reference, EventApi, Recorder};
use crate::client::gate::{gated, WriteGate};
use crate::client::informer::{Delta, Object, Store};
use crate::client::leader::{identity, LeaderConfig, LeaderElector};
use crate::client::{is_not_found, now};
use k8s_openapi::api::core::v1::{Binding, Namespace, Node, ObjectReference, Pod, PodCondition};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use kube::api::{
    DeleteParams, ListParams, ObjectMeta, Patch, PatchParams, PostParams, Preconditions,
};
use kube::{Api, Client};
use node::{HostPort, NodeInfo, PodInfo, World};
use pending::{Pending, Queued};
use plugins::{Cycle, Groups};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use volumes::{Plan, Volumes};

/// How the scheduler runs.
#[derive(Clone, Debug)]
pub struct SchedulerConfig {
    /// The pods with this `spec.schedulerName` are its own.
    pub name: String,
    /// The lease it holds while it works. `None`: it is the only one.
    pub leader: Option<LeaderConfig>,
    /// The pause of a pod after its first failure, and the longest one.
    pub first_backoff: Duration,
    pub longest_backoff: Duration,
    /// How long a pod waits for its volumes.
    pub bind_timeout: Duration,
    /// Writes that are under way at the same time.
    pub writes: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        SchedulerConfig {
            name: "default-scheduler".into(),
            leader: Some(LeaderConfig::named("kube-scheduler")),
            first_backoff: Duration::from_secs(1),
            longest_backoff: Duration::from_secs(10),
            bind_timeout: Duration::from_secs(600),
            writes: 64,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// Somebody else may hold the lease now. Nothing was written since.
    #[error("the lease was lost")]
    LeaseLost,
    /// A part of the program ended by itself; the lease was given back.
    #[error("{0} ended")]
    Ended(&'static str),
}

/// Why a node, or all of them, cannot have the pod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reject {
    pub plugin: &'static str,
    pub reasons: Vec<String>,
    /// No pod that leaves would change it.
    pub unresolvable: bool,
}

/// The reasons of the nodes, counted.
struct Tally {
    all: usize,
    rest: &'static str,
    told: usize,
    reasons: HashMap<String, usize>,
}

impl Tally {
    /// Nodes that say nothing count with the reason `rest`.
    fn new(all: usize, rest: &'static str) -> Self {
        Tally {
            all,
            rest,
            told: 0,
            reasons: HashMap::new(),
        }
    }

    fn add(&mut self, r: &Reject) {
        self.told += 1;
        for x in &r.reasons {
            *self.reasons.entry(x.clone()).or_insert(0) += 1;
        }
    }

    fn message(mut self) -> String {
        if self.told < self.all && !self.rest.is_empty() {
            *self.reasons.entry(self.rest.into()).or_insert(0) += self.all - self.told;
        }
        let mut list: Vec<String> = self
            .reasons
            .iter()
            .map(|(r, n)| format!("{n} {r}"))
            .collect();
        list.sort();
        let head = format!("0/{} nodes are available:", self.all);
        if list.is_empty() {
            head
        } else {
            format!("{head} {}.", list.join(", "))
        }
    }
}

/// Asks the filters, also with the pods of equal or higher priority for which
/// a place on the node is kept.
fn filter_with_nominated(
    c: &Cycle,
    n: &NodeInfo,
    world: &World,
    volumes: &Volumes,
) -> Result<(), Reject> {
    if let Some(kept) = world.nominated.get(n.name()) {
        let kept: Vec<_> = kept
            .values()
            .filter(|p| p.uid != c.pod.uid && p.priority >= c.pod.priority)
            .collect();
        if !kept.is_empty() {
            let (mut c, mut n) = (c.clone(), n.clone());
            for p in kept {
                n.add(p.clone());
                c.change(p, &n, world, 1);
            }
            c.filter(&n, volumes)?;
        }
    }
    c.filter(n, volumes)
}

/// What can happen in the cluster.
#[derive(Clone, Debug)]
enum Happened {
    NodeCame(Arc<Node>),
    NodeChanged(Arc<Node>, Arc<Node>),
    NodeWent,
    /// A pod came to a node, or its labels changed there.
    PodPlaced(Arc<PodInfo>),
    PodChanged(Arc<PodInfo>, Arc<PodInfo>),
    PodWent(Arc<PodInfo>),
    Volumes,
    NamespaceChanged,
}

/// Stands for a plugin when there is no node at all.
const NO_NODES: &str = "NoNodes";

/// Whether something that happened can help a pod to which `by` said no.
fn helps(volumes: &Volumes, p: &PodInfo, by: &BTreeSet<&'static str>, e: &Happened) -> bool {
    let node_info = |n: &Arc<Node>| {
        let mut w = World::default();
        w.set_node(n.clone());
        w
    };
    by.iter().any(|plugin| match e {
        Happened::NodeCame(_) if *plugin == NO_NODES => true,
        Happened::NodeCame(n) | Happened::NodeChanged(_, n) => {
            let old = match e {
                Happened::NodeChanged(o, _) => Some(o),
                _ => None,
            };
            let w = node_info(n);
            let name = n.metadata.name.as_deref().unwrap_or("");
            let Some(info) = w.node(name) else {
                return true;
            };
            match *plugin {
                plugins::FIT => {
                    let grew = old.is_none_or(|o| {
                        let a = o.status.as_ref().and_then(|s| s.allocatable.as_ref());
                        a != n.status.as_ref().and_then(|s| s.allocatable.as_ref())
                    });
                    grew && plugins::could_fit(&p.requests, info)
                }
                plugins::UNSCHEDULABLE
                | plugins::TAINTS
                | plugins::NODE_AFFINITY
                | plugins::NODE_NAME => {
                    // The empty node alone would do now, and did not before.
                    let single = |n: &Arc<Node>| {
                        let w = node_info(n);
                        let Ok(mut c) = Cycle::new(
                            Arc::new(PodInfo::new(p.pod.clone())),
                            &World::default(),
                            volumes,
                        ) else {
                            return true;
                        };
                        c.volumes = Default::default();
                        w.node(name).is_some_and(|i| {
                            c.filter(i, volumes).err().is_none_or(|r| {
                                ![
                                    plugins::UNSCHEDULABLE,
                                    plugins::TAINTS,
                                    plugins::NODE_AFFINITY,
                                    plugins::NODE_NAME,
                                ]
                                .contains(&r.plugin)
                            })
                        })
                    };
                    single(n) && old.is_none_or(|o| !single(o))
                }
                plugins::SPREAD | plugins::POD_AFFINITY => old.is_none_or(|o| {
                    let taints = |n: &Arc<Node>| n.spec.as_ref().and_then(|s| s.taints.clone());
                    o.metadata.labels != n.metadata.labels || taints(o) != taints(n)
                }),
                volumes::BINDING | volumes::ZONE => {
                    old.is_none_or(|o| o.metadata.labels != n.metadata.labels)
                }
                plugins::PORTS | volumes::LIMITS | volumes::RESTRICTIONS => old.is_none(),
                _ => false,
            }
        }
        Happened::NodeWent => *plugin == plugins::SPREAD,
        Happened::PodWent(gone) => match *plugin {
            plugins::FIT => true,
            plugins::PORTS => gone
                .ports
                .iter()
                .any(|a: &HostPort| p.ports.iter().any(|b| a.conflicts(b))),
            plugins::SPREAD => gone.namespace == p.namespace,
            plugins::POD_AFFINITY => true,
            volumes::RESTRICTIONS => {
                gone.claims.iter().any(|c| p.claims.contains(c)) || p.spec().volumes.is_some()
            }
            volumes::LIMITS => !gone.claims.is_empty(),
            _ => false,
        },
        Happened::PodPlaced(new) => match *plugin {
            plugins::SPREAD => new.namespace == p.namespace,
            plugins::POD_AFFINITY => !p.affinity.is_empty(),
            _ => false,
        },
        Happened::PodChanged(old, new) => match *plugin {
            plugins::FIT => {
                let (a, b) = (&old.requests, &new.requests);
                b.cpu < a.cpu || b.memory < a.memory || b.storage < a.storage || a.other != b.other
            }
            plugins::SPREAD | plugins::POD_AFFINITY => old.labels != new.labels,
            _ => false,
        },
        Happened::Volumes => [
            volumes::BINDING,
            volumes::ZONE,
            volumes::LIMITS,
            volumes::RESTRICTIONS,
        ]
        .contains(plugin),
        Happened::NamespaceChanged => *plugin == plugins::POD_AFFINITY,
    })
}

/// The scheduler with what it knows.
pub struct Scheduler {
    config: SchedulerConfig,
    world: Mutex<World>,
    pending: Pending<Happened>,
    pods: Arc<Store<Pod>>,
    nodes: Arc<Store<Node>>,
    namespaces: Arc<Store<Namespace>>,
    budgets: Arc<Store<PodDisruptionBudget>>,
    groups: Groups,
    volumes: Volumes,
    /// Pods for which others are being asked to go right now.
    preempting: Mutex<HashSet<String>>,
    /// Where the search for nodes starts next.
    start: Mutex<usize>,
}

/// A decision about one pod.
enum Decision {
    Node(String, Plan),
    /// Nobody can have it; who said no, the message, and the pods that are
    /// asked to go from a node.
    None {
        by: BTreeSet<&'static str>,
        message: String,
        preempt: Option<preempt::Candidate>,
        forget_nomination: bool,
    },
}

impl Scheduler {
    /// A scheduler without a server, to ask it questions.
    pub fn offline() -> Self {
        Self::new(SchedulerConfig::default())
    }

    fn new(config: SchedulerConfig) -> Self {
        Scheduler {
            pending: Pending::new(config.first_backoff, config.longest_backoff),
            config,
            world: Mutex::default(),
            pods: Arc::default(),
            nodes: Arc::default(),
            namespaces: Arc::default(),
            budgets: Arc::default(),
            groups: Groups::default(),
            volumes: Volumes::new(),
            preempting: Mutex::default(),
            start: Mutex::new(0),
        }
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn happened(&self, e: Happened) {
        self.pending
            .happened(e, |p, by, e| helps(&self.volumes, p, by, e));
    }

    /// A node as it is now.
    pub fn see_node(&self, n: Node) {
        self.world().set_node(Arc::new(n));
    }

    /// A pod that has a node.
    pub fn see_pod(&self, p: Pod) {
        let info = Arc::new(PodInfo::new(Arc::new(p)));
        let node = info.spec().node_name.clone().unwrap_or_default();
        self.world().place(info, &node);
    }

    /// The score of every node for the pod, by plugin and with its weight.
    pub fn scores(&self, p: &Pod) -> BTreeMap<String, BTreeMap<&'static str, i64>> {
        let info = PodInfo::new(Arc::new(p.clone()));
        let world = self.world();
        let nodes: Vec<&NodeInfo> = world.nodes().collect();
        let s = plugins::scores(&info, &nodes, &world, &self.groups);
        nodes.iter().map(|n| n.name().to_string()).zip(s).collect()
    }

    fn on_node(&self, d: &Delta<Node>) {
        match d {
            Delta::Added(n) => {
                self.world().set_node(n.clone());
                self.happened(Happened::NodeCame(n.clone()));
            }
            Delta::Updated(old, n) => {
                self.world().set_node(n.clone());
                let alloc = |n: &Node| n.status.as_ref().and_then(|s| s.allocatable.clone());
                if old.spec != n.spec
                    || old.metadata.labels != n.metadata.labels
                    || alloc(old) != alloc(n)
                {
                    self.happened(Happened::NodeChanged(old.clone(), n.clone()));
                }
            }
            Delta::Deleted(n) => {
                self.world()
                    .remove_node(n.metadata.name.as_deref().unwrap_or(""));
                self.happened(Happened::NodeWent);
            }
        }
    }

    fn on_pod(&self, d: &Delta<Pod>) {
        let (old, pod) = match d {
            Delta::Added(p) => (None, p),
            Delta::Updated(o, p) => (Some(o), p),
            Delta::Deleted(p) => {
                self.pending.remove(p.uid());
                let gone = {
                    let mut w = self.world();
                    w.forget_nomination(p.uid());
                    w.displace(p.uid())
                };
                if let Some(g) = gone {
                    self.happened(Happened::PodWent(g));
                } else if p
                    .status
                    .as_ref()
                    .is_some_and(|s| s.nominated_node_name.is_some())
                {
                    // The place that was kept for it is free.
                    self.happened(Happened::PodWent(Arc::new(PodInfo::new(p.clone()))));
                }
                return;
            }
        };
        let status = pod.status.as_ref();
        let ended = matches!(
            status.and_then(|s| s.phase.as_deref()),
            Some("Succeeded" | "Failed")
        );
        let node = pod
            .spec
            .as_ref()
            .and_then(|s| s.node_name.clone())
            .filter(|n| !n.is_empty());
        if ended {
            self.pending.remove(pod.uid());
            let gone = {
                let mut w = self.world();
                w.forget_nomination(pod.uid());
                w.displace(pod.uid())
            };
            if let Some(g) = gone {
                self.happened(Happened::PodWent(g));
            }
            return;
        }
        if let Some(node) = node {
            self.pending.remove(pod.uid());
            let info = Arc::new(PodInfo::new(pod.clone()));
            let was = {
                let mut w = self.world();
                let was = w.displace(&info.uid);
                w.place(info.clone(), &node);
                was
            };
            let had = old.is_some_and(|o| o.spec.as_ref().is_some_and(|s| s.node_name.is_some()));
            match was {
                Some(w) if had => {
                    if w.labels != info.labels || w.requests != info.requests {
                        self.happened(Happened::PodChanged(w, info));
                    }
                }
                _ => self.happened(Happened::PodPlaced(info)),
            }
            return;
        }
        if pod
            .spec
            .as_ref()
            .and_then(|s| s.scheduler_name.as_deref())
            .unwrap_or("default-scheduler")
            != self.config.name
        {
            return;
        }
        let info = Arc::new(PodInfo::new(pod.clone()));
        {
            let mut w = self.world();
            if w.is_placed(&info.uid) {
                // A binding of ours is on its way.
                return;
            }
            match info.nominated() {
                Some(n) => {
                    let n = n.to_string();
                    w.nominate(info.clone(), &n);
                }
                // A nomination that was just made is not on the server yet.
                None if old.is_some_and(|o| {
                    o.status
                        .as_ref()
                        .is_some_and(|s| s.nominated_node_name.is_some())
                }) =>
                {
                    w.forget_nomination(&info.uid)
                }
                None => {}
            }
        }
        if info.is_going() {
            self.pending.remove(&info.uid);
            return;
        }
        self.pending.upsert(info);
    }

    /// Chooses a node for the pod.
    fn decide(&self, q: &Queued) -> Decision {
        let world = self.world();
        let all = world.nodes().count();
        let none = |by: BTreeSet<&'static str>, message: String| Decision::None {
            by,
            message,
            preempt: None,
            forget_nomination: false,
        };
        if all == 0 {
            return none(
                [NO_NODES].into(),
                "no nodes available to schedule pods".into(),
            );
        }
        let pod = q.info.clone();
        let cycle = match Cycle::new(pod.clone(), &world, &self.volumes) {
            Ok(c) => c,
            Err(r) => {
                // No node was looked at, so nobody who leaves one can help.
                let why = r.reasons.join(", ");
                return none(
                    [r.plugin].into(),
                    format!("0/{all} nodes are available: {why}."),
                );
            }
        };
        let mut failed: BTreeMap<String, Reject> = BTreeMap::new();
        let kept = world.nomination(&pod.uid).map(str::to_string);
        let mut feasible: Vec<&NodeInfo> = Vec::new();
        if let Some(n) = kept.as_deref().and_then(|n| world.node(n)) {
            if filter_with_nominated(&cycle, n, &world, &self.volumes).is_ok() {
                feasible.push(n);
            }
        }
        if feasible.is_empty() {
            let nodes: Vec<&NodeInfo> = match &cycle.only {
                Some(names) => names.iter().filter_map(|n| world.node(n)).collect(),
                None => world.nodes().collect(),
            };
            let enough = nodes_to_find(nodes.len());
            let mut start = self.start.lock().unwrap_or_else(|e| e.into_inner());
            let mut looked = 0;
            for i in 0..nodes.len() {
                let n = nodes[(*start + i) % nodes.len()];
                looked += 1;
                match filter_with_nominated(&cycle, n, &world, &self.volumes) {
                    Ok(()) => feasible.push(n),
                    Err(r) => {
                        failed.insert(n.name().to_string(), r);
                    }
                }
                if feasible.len() >= enough {
                    break;
                }
            }
            *start = (*start + looked) % all;
        }
        if feasible.is_empty() {
            let rest = if cycle.only.is_some() {
                "node(s) didn't satisfy plugin(s) [NodeAffinity]"
            } else {
                ""
            };
            let mut tally = Tally::new(all, rest);
            failed.values().for_each(|r| tally.add(r));
            let mut by: BTreeSet<&'static str> = failed.values().map(|r| r.plugin).collect();
            if cycle.only.is_some() {
                by.insert(plugins::NODE_AFFINITY);
            }
            let message = tally.message();
            let busy = self
                .preempting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&pod.uid);
            if busy {
                return none(by, message);
            }
            return match preempt::find(&cycle, &world, &self.volumes, &failed, &self.budgets.list())
            {
                preempt::Outcome::Found(c) => Decision::None {
                    by,
                    message: format!(
                        "{message} preemption: found a potential placement for pod on node {}, \
                         preempting {} victims",
                        c.node,
                        c.victims.len()
                    ),
                    preempt: Some(c),
                    forget_nomination: false,
                },
                preempt::Outcome::None(why) => Decision::None {
                    by,
                    message: format!("{message} preemption: {why}"),
                    preempt: None,
                    forget_nomination: kept.is_some() && !why.starts_with("not eligible"),
                },
            };
        }
        let chosen = if feasible.len() == 1 {
            feasible[0]
        } else {
            let s = plugins::scores(&pod, &feasible, &world, &self.groups);
            let sums: Vec<i64> = s.iter().map(|m| m.values().sum()).collect();
            let best = sums.iter().copied().max().unwrap_or(0);
            let among: Vec<&NodeInfo> = feasible
                .iter()
                .zip(&sums)
                .filter(|(_, s)| **s == best)
                .map(|(n, _)| *n)
                .collect();
            among[rand::random::<usize>() % among.len()]
        };
        let name = chosen.name().to_string();
        let plan = match chosen
            .node
            .as_deref()
            .map(|n| self.volumes.plan(&cycle.volumes, n))
        {
            Some(Ok(p)) => p,
            Some(Err(r)) => return none([r.plugin].into(), r.reasons.join(", ")),
            None => Plan::default(),
        };
        drop(world);
        self.volumes.reserve(&plan);
        self.world().assume(pod, &name);
        Decision::Node(name, plan)
    }
}

/// In a large cluster not every node is looked at.
fn nodes_to_find(all: usize) -> usize {
    if all < 100 {
        return all.max(1);
    }
    let percent = 50usize.saturating_sub(all / 125).max(5);
    (all * percent / 100).max(100)
}

/// The writing side.
struct Writer {
    sched: Arc<Scheduler>,
    client: Client,
    events: Recorder,
    slots: Arc<Semaphore>,
    gate: WriteGate,
}

impl Writer {
    fn pods(&self, p: &PodInfo) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &p.namespace)
    }

    async fn bind(&self, q: Queued, node: String, plan: Plan) {
        let mut _slot = self.slots.acquire().await;
        let p = q.info.clone();
        let name = p.pod.metadata.name.clone().unwrap_or_default();
        let volumes = &self.sched.volumes;
        let mut ready = volumes.write(&self.client, &plan, &node).await;
        if ready.is_ok() {
            // Others may write while this pod waits for its volumes.
            drop(_slot);
            let limit = self.sched.config.bind_timeout;
            ready = tokio::select! {
                r = volumes.wait(&plan, &node, limit) => r,
                _ = self.gate.lost() => return,
            };
            _slot = self.slots.acquire().await;
        }
        let result = async {
            ready.map_err(|e| (e, None))?;
            let binding = Binding {
                metadata: ObjectMeta {
                    name: Some(name.clone()),
                    namespace: Some(p.namespace.clone()),
                    uid: Some(p.uid.clone()),
                    ..Default::default()
                },
                target: ObjectReference {
                    kind: Some("Node".into()),
                    name: Some(node.clone()),
                    ..Default::default()
                },
            };
            let sent: kube::Result<kube::core::Status> = self
                .pods(&p)
                .create_subresource("binding", &name, &PostParams::default(), &binding)
                .await;
            sent.map(|_| ()).map_err(|e| (e.to_string(), Some(e)))
        }
        .await;
        self.sched.volumes.unreserve(&plan);
        match result {
            Ok(()) => {
                self.sched.pending.done(&p.uid);
                self.events.action(
                    reference(&*p.pod),
                    "Normal",
                    "Scheduled",
                    "Binding",
                    format!("Successfully assigned {} to {node}", p.key),
                );
            }
            Err((message, e)) => {
                let freed = self.sched.world().unassume(&p.uid);
                if freed {
                    self.sched.happened(Happened::PodWent(p.clone()));
                }
                if e.as_ref().is_some_and(is_not_found) || !freed {
                    // The pod has gone, or the watch says that it has its node.
                    self.sched.pending.done(&p.uid);
                    return;
                }
                self.failed(q, BTreeSet::new(), "SchedulerError", message, None, false)
                    .await;
            }
        }
    }

    /// Writes down why the pod has no node and puts it back.
    async fn failed(
        &self,
        q: Queued,
        by: BTreeSet<&'static str>,
        reason: &str,
        message: String,
        nominate: Option<String>,
        forget: bool,
    ) {
        let uid = q.info.uid.clone();
        let s = &self.sched;
        s.pending
            .put_back(q, by, |p, by, e| helps(&s.volumes, p, by, e));
        let Some(pod) = s.pods.by_uid(&uid) else {
            return;
        };
        if pod.spec.as_ref().is_some_and(|s| s.node_name.is_some()) {
            return;
        }
        self.events.action(
            reference(&*pod),
            "Warning",
            "FailedScheduling",
            "Scheduling",
            message.clone(),
        );
        let info = PodInfo::new(pod.clone());
        let conditions = pod
            .status
            .iter()
            .flat_map(|s| s.conditions.iter().flatten());
        let old = conditions.into_iter().find(|c| c.type_ == "PodScheduled");
        let same = old.is_some_and(|c| {
            c.status == "False"
                && c.reason.as_deref() == Some(reason)
                && c.message.as_deref() == Some(message.as_str())
        });
        let had = info.nominated().map(str::to_string);
        let nomination = match (&nominate, forget) {
            (Some(n), _) if had.as_ref() != Some(n) => Some(json!(n)),
            (None, true) if had.is_some() => Some(json!(null)),
            _ => None,
        };
        if same && nomination.is_none() {
            return;
        }
        let since = old
            .filter(|c| c.status == "False")
            .and_then(|c| c.last_transition_time.clone());
        let c = PodCondition {
            type_: "PodScheduled".into(),
            status: "False".into(),
            reason: Some(reason.into()),
            message: Some(message),
            last_transition_time: Some(since.unwrap_or_else(now)),
            observed_generation: pod.metadata.generation,
            ..Default::default()
        };
        let mut status = json!({"conditions": [c]});
        if let Some(n) = nomination {
            status["nominatedNodeName"] = n;
        }
        let patch = json!({"metadata": {"uid": uid}, "status": status});
        let name = pod.metadata.name.as_deref().unwrap_or("");
        let sent = self
            .pods(&info)
            .patch_status(name, &PatchParams::default(), &Patch::Strategic(patch))
            .await;
        match sent {
            Ok(p) => s.pods.wrote(p),
            Err(e) if is_not_found(&e) => {}
            Err(e) => tracing::debug!(pod = %info.key, error = %e, "the condition was not written"),
        }
    }

    /// Asks the pods to go that are in the way.
    async fn preempt(&self, pod: Arc<PodInfo>, c: preempt::Candidate) {
        let mut ok = true;
        // Whom a place was promised that is not there any more, looks again.
        let lower: Vec<Arc<PodInfo>> = {
            let w = self.sched.world();
            let kept = w.nominated.get(&c.node);
            kept.into_iter()
                .flat_map(|m| m.values())
                .filter(|p| p.priority < pod.priority)
                .cloned()
                .collect()
        };
        for p in lower {
            self.sched.world().forget_nomination(&p.uid);
            let patch = json!({"status": {"nominatedNodeName": null}});
            let name = p.pod.metadata.name.as_deref().unwrap_or("");
            let api = self.pods(&p);
            if let Ok(p) = api
                .patch_status(name, &PatchParams::default(), &Patch::Merge(patch))
                .await
            {
                self.sched.pods.wrote(p);
            }
        }
        for v in c.victims.iter().filter(|v| !v.is_going()) {
            let name = v.pod.metadata.name.as_deref().unwrap_or("");
            let condition = PodCondition {
                type_: "DisruptionTarget".into(),
                status: "True".into(),
                reason: Some(preempt::REASON.into()),
                message: Some(format!(
                    "{}: preempting to accommodate a higher priority pod",
                    self.sched.config.name
                )),
                last_transition_time: Some(now()),
                observed_generation: v.pod.metadata.generation,
                ..Default::default()
            };
            let patch = json!({"metadata": {"uid": v.uid}, "status": {"conditions": [condition]}});
            let api = self.pods(v);
            let marked = api
                .patch_status(name, &PatchParams::default(), &Patch::Strategic(patch))
                .await;
            let gone = match marked {
                Ok(p) => {
                    self.sched.pods.wrote(p);
                    let dp = DeleteParams {
                        preconditions: Some(Preconditions {
                            uid: Some(v.uid.clone()),
                            resource_version: None,
                        }),
                        ..Default::default()
                    };
                    api.delete(name, &dp).await
                }
                Err(e) => Err(e),
            };
            match gone {
                Ok(e) => {
                    if let Some(p) = e.left() {
                        self.sched.pods.removed(p);
                    }
                    self.events.action(
                        reference(&*v.pod),
                        "Normal",
                        "Preempted",
                        "Preempting",
                        format!("Preempted by pod {} on node {}", pod.uid, c.node),
                    );
                }
                Err(e) if is_not_found(&e) => {}
                Err(e) => {
                    tracing::warn!(pod = %v.key, error = %e, "the pod was not asked to go");
                    ok = false;
                    break;
                }
            }
        }
        self.sched
            .preempting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pod.uid);
        if !ok {
            self.sched.pending.activate(&pod.uid);
        }
    }

    async fn work(self: Arc<Self>, tasks: TaskTracker) {
        while let Some(q) = self.sched.pending.next().await {
            let pod = q.info.clone();
            match self.sched.decide(&q) {
                Decision::Node(node, plan) => {
                    let me = self.clone();
                    tasks.spawn(async move { me.bind(q, node, plan).await });
                }
                Decision::None {
                    by,
                    message,
                    preempt,
                    forget_nomination,
                } => {
                    let nominate = preempt.as_ref().map(|c| c.node.clone());
                    if let Some(c) = preempt {
                        let s = &self.sched;
                        s.preempting
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(pod.uid.clone());
                        s.world().nominate(pod.clone(), &c.node);
                        let (me, pod) = (self.clone(), pod.clone());
                        tasks.spawn(async move { me.preempt(pod, c).await });
                    } else if forget_nomination {
                        self.sched.world().forget_nomination(&pod.uid);
                    }
                    let me = self.clone();
                    tasks.spawn(async move {
                        me.failed(q, by, "Unschedulable", message, nominate, forget_nomination)
                            .await
                    });
                }
            }
            tokio::task::yield_now().await;
        }
    }
}

/// Runs the scheduler until `stop`, or until its lease is lost. Then nothing
/// is written any more, and the caller may call it again.
pub async fn run(
    client: Client,
    config: SchedulerConfig,
    stop: CancellationToken,
) -> Result<(), RunError> {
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
    let sched = Arc::new(Scheduler::new(config));

    let s = sched.clone();
    sched.nodes.on_change(move |d| s.on_node(d));
    let s = sched.clone();
    sched.pods.on_change(move |d| s.on_pod(d));
    let s = sched.clone();
    sched.namespaces.on_change(move |d| {
        let o = d.object();
        let name = o.key();
        match d {
            Delta::Deleted(_) => {
                s.world().namespaces.remove(&name);
            }
            _ => {
                let labels = o.metadata.labels.clone().unwrap_or_default();
                let old = s.world().namespaces.insert(name, labels.clone());
                if old.is_some_and(|o| o != labels) {
                    s.happened(Happened::NamespaceChanged);
                }
            }
        }
    });
    macro_rules! volumes {
        ($($store:ident),*) => {$(
            let s = sched.clone();
            sched.volumes.$store.on_change(move |_| s.happened(Happened::Volumes));
        )*};
    }
    volumes!(claims, volumes, classes, csi_nodes);

    // The pods come last, so that the first decision has everything else.
    let lp = ListParams::default;
    macro_rules! follow {
        ($($store:expr),* $(,)?) => {
            $($store.clone().spawn(Api::all(client.clone()), lp(), end.clone());)*
            let late = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let mut missing: Vec<&str> = Vec::new();
                    $(if !$store.is_synced() { missing.push(stringify!($store)); })*
                    tracing::warn!(?missing, "not known yet, nothing is decided before");
                }
            };
            tokio::select! {
                _ = async { $($store.synced().await;)* } => {}
                _ = late => {}
                _ = end.cancelled() => {}
                _ = gate.lost() => {}
            }
        };
    }
    follow!(
        sched.nodes,
        sched.namespaces,
        sched.budgets,
        sched.groups.services,
        sched.groups.replica_sets,
        sched.groups.stateful_sets,
        sched.groups.controllers,
        sched.volumes.claims,
        sched.volumes.volumes,
        sched.volumes.classes,
        sched.volumes.csi_nodes,
    );
    follow!(sched.pods);

    let events = Recorder::start(
        client.clone(),
        EventApi::Events,
        "default-scheduler",
        identity(),
        end.clone(),
    );
    let writer = Arc::new(Writer {
        slots: Arc::new(Semaphore::new(sched.config.writes)),
        sched: sched.clone(),
        client,
        events,
        gate: gate.clone(),
    });
    let tasks = TaskTracker::new();
    let work = writer.work(tasks.clone());
    let flush = async {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            sched.pending.flush(Duration::from_secs(300));
        }
    };
    tokio::select! {
        _ = work => {}
        _ = flush => {}
        _ = end.cancelled() => {}
        _ = gate.lost() => {}
    }
    sched.pending.close();
    let lost = !gate.may_write() && !stop.is_cancelled();
    if !lost {
        // What is under way may finish, but not for long.
        tasks.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), tasks.wait()).await;
    }
    end.cancel();
    if let Some(e) = elector {
        e.release(&gate).await;
    }
    if lost {
        Err(RunError::LeaseLost)
    } else {
        Ok(())
    }
}

struct CloseOnDrop(WriteGate);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}
