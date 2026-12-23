// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Nodes that are silent, and their pods (`pkg/controller/nodelifecycle`,
//! `pkg/controller/tainteviction`, `pkg/controller/podgc`).
//!
//! A node speaks by its status and by its lease. The clock of this program
//! decides, not the times the node writes: what counts is when something new
//! was seen last. When all zones are silent at once, it is likely this
//! program that does not hear; then nobody is sent away.

use super::common::*;
use super::{Ctx, Work, key};
use cave_scheduler::client::informer::{Delta, Object, node_index};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::tolerates;
use cave_scheduler::client::{is_not_found, now};
use futures::FutureExt;
use k8s_openapi::api::core::v1::{Node, NodeCondition, Pod, Taint};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, Time};
use kube::Api;
use kube::api::{DeleteParams, Patch, PatchParams, Preconditions};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const FROM: &str = "node-controller";
const NOT_READY: &str = "node.kubernetes.io/not-ready";
const UNREACHABLE: &str = "node.kubernetes.io/unreachable";
const UNSCHEDULABLE: &str = "node.kubernetes.io/unschedulable";
const OUT_OF_SERVICE: &str = "node.kubernetes.io/out-of-service";
const LEASES: &str = "kube-node-lease";
/// Zones up to this size are not emptied when most of their nodes are silent.
const LARGE: usize = 50;

fn condition<'a>(n: &'a Node, kind: &str) -> Option<&'a NodeCondition> {
    n.status
        .as_ref()?
        .conditions
        .as_ref()?
        .iter()
        .find(|c| c.type_ == kind)
}

fn taints(n: &Node) -> Vec<Taint> {
    n.spec
        .as_ref()
        .and_then(|s| s.taints.clone())
        .unwrap_or_default()
}

fn has_taint(n: &Node, key: &str, effect: &str) -> bool {
    taints(n).iter().any(|t| t.key == key && t.effect == effect)
}

fn zone(n: &Node) -> String {
    let l = |k: &str| {
        n.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(k).cloned())
            .unwrap_or_default()
    };
    format!(
        "{}/{}",
        l("topology.kubernetes.io/region"),
        l("topology.kubernetes.io/zone")
    )
}

fn nodes(ctx: &Ctx) -> Api<Node> {
    Api::all(ctx.client.clone())
}

/// Changes a node as it is in the store; it fails when it has changed since.
async fn patch(ctx: &Ctx, n: &Node, mut p: Value, status: bool) -> Result<Node> {
    p["metadata"]["resourceVersion"] = json!(n.metadata.resource_version);
    p["metadata"]["uid"] = json!(n.metadata.uid);
    let (api, name, pp) = (nodes(ctx), n.key(), PatchParams::default());
    let sent = if status {
        api.patch_status(&name, &pp, &Patch::Merge(p)).await
    } else {
        api.patch(&name, &pp, &Patch::Merge(p)).await
    };
    match sent {
        Ok(n) => {
            ctx.s.nodes.wrote(n.clone());
            Ok(n)
        }
        Err(e) => {
            if is_not_found(&e) {
                ctx.s.nodes.drop_uid(&name, n.uid());
            }
            Err(e.into())
        }
    }
}

/// Puts marks on a node and takes others away.
async fn mark(ctx: &Ctx, n: &Node, add: Vec<Taint>, drop: impl Fn(&Taint) -> bool) -> Result<Node> {
    let old = taints(n);
    let mut new: Vec<Taint> = old.iter().filter(|t| !drop(t)).cloned().collect();
    for t in add {
        if !new.iter().any(|x| x.key == t.key && x.effect == t.effect) {
            new.push(Taint {
                time_added: Some(now()),
                ..t
            });
        }
    }
    if new == old {
        return Ok(n.clone());
    }
    patch(ctx, n, json!({"spec": {"taints": new}}), false).await
}

fn taint(key: &str, effect: &str) -> Taint {
    Taint {
        key: key.into(),
        effect: effect.into(),
        ..Default::default()
    }
}

// ── Health ──

struct Health {
    /// When something new was seen, and what that was.
    seen: Instant,
    beat: Option<Time>,
    known: bool,
    lease: Option<MicroTime>,
}

#[derive(Default)]
struct Zone {
    /// Nodes that may be emptied now, and when that was worked out.
    tokens: f64,
    at: Option<Instant>,
}

#[derive(Default)]
struct Watch {
    health: HashMap<String, Health>,
    zones: BTreeMap<String, Zone>,
    all_silent: bool,
    /// Nodes whose pods are still to be marked.
    unmarked: HashSet<String>,
}

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.nodes.on_change(move |d| {
        if !matches!(d, Delta::Deleted(_)) {
            to.add(key(&**d.object()));
        }
    });
    let c = ctx.clone();
    let marks = q.work("node-marks", 8, ctx.stop.clone(), move |k| {
        let c = c.clone();
        async move { mark_conditions(&c, &k).await }
    });
    let c = ctx.clone();
    async move {
        let look = async {
            let mut w = Watch::default();
            loop {
                w.look(&c).await;
                tokio::time::sleep(c.config.node_period).await;
            }
        };
        tokio::select! {
            _ = look => {}
            _ = marks => {}
        }
    }
    .boxed()
}

/// The conditions of a node and that it is cordoned, as marks the scheduler
/// understands.
async fn mark_conditions(ctx: &Ctx, k: &str) -> Result {
    let Some(n) = ctx.s.nodes.get(k) else {
        return Ok(());
    };
    let is = |kind: &str, status: &str| condition(&n, kind).is_some_and(|c| c.status == status);
    let all = [
        (NOT_READY, is("Ready", "False")),
        (UNREACHABLE, is("Ready", "Unknown")),
        (
            "node.kubernetes.io/memory-pressure",
            is("MemoryPressure", "True"),
        ),
        (
            "node.kubernetes.io/disk-pressure",
            is("DiskPressure", "True"),
        ),
        ("node.kubernetes.io/pid-pressure", is("PIDPressure", "True")),
        (
            "node.kubernetes.io/network-unavailable",
            is("NetworkUnavailable", "True"),
        ),
        (
            UNSCHEDULABLE,
            n.spec.as_ref().and_then(|s| s.unschedulable) == Some(true),
        ),
    ];
    let add = all
        .iter()
        .filter(|a| a.1)
        .map(|a| taint(a.0, "NoSchedule"))
        .collect();
    let gone = |t: &Taint| t.effect == "NoSchedule" && all.iter().any(|a| !a.1 && a.0 == t.key);
    mark(ctx, &n, add, gone).await.map(|_| ())
}

impl Watch {
    async fn look(&mut self, ctx: &Ctx) {
        let all = ctx.s.nodes.list();
        let names: HashSet<String> = all.iter().map(|n| n.key()).collect();
        let ev = ctx.events.named(FROM);
        for gone in self
            .health
            .keys()
            .filter(|n| !names.contains(*n))
            .cloned()
            .collect::<Vec<_>>()
        {
            self.health.remove(&gone);
            self.unmarked.remove(&gone);
            let m = format!("Node {gone} event: Removing Node {gone} from Controller");
            ev.normal(node_reference(&gone), "RemovingNode", m);
        }
        let mut states: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut silent: Vec<Arc<Node>> = Vec::new();
        for n in &all {
            let name = n.key();
            if !self.health.contains_key(&name) {
                let m = format!("Node {name} event: Registered Node {name} in Controller");
                ev.normal(node_reference(&name), "RegisteredNode", m);
            }
            let was = condition(n, "Ready")
                .map(|c| c.status.clone())
                .unwrap_or("Unknown".into());
            let n = match self.judge(ctx, n).await {
                Ok(n) => n,
                Err(e) => {
                    tracing::debug!(node = %name, error = %e, "again in the next round");
                    continue;
                }
            };
            let ready = condition(&n, "Ready").map(|c| c.status.as_str() == "True");
            let s = states.entry(zone(&n)).or_default();
            s.0 += 1;
            s.1 += usize::from(ready != Some(true));
            if ready == Some(false) {
                if was == "True" {
                    let m = format!("Node {name} status is now: NodeNotReady");
                    ev.normal(node_reference(&name), "NodeNotReady", m);
                }
                if (was == "True" || self.unmarked.contains(&name))
                    && !self.mark_pods(ctx, &name).await
                {
                    self.unmarked.insert(name.clone());
                } else {
                    self.unmarked.remove(&name);
                }
                silent.push(Arc::new(n));
            } else if ready == Some(true) {
                self.unmarked.remove(&name);
                let r = mark(ctx, &n, vec![], |t| {
                    t.effect == "NoExecute" && (t.key == NOT_READY || t.key == UNREACHABLE)
                })
                .await;
                if let Err(e) = r {
                    tracing::debug!(node = %name, error = %e, "the marks stay for now");
                }
            }
        }
        self.empty(ctx, &all, &states, silent).await;
    }

    /// Looks whether a node has said something, and writes down when it has
    /// not for too long.
    async fn judge(&mut self, ctx: &Ctx, n: &Arc<Node>) -> Result<Node> {
        let name = n.key();
        let ready = condition(n, "Ready");
        let beat = ready.and_then(|c| c.last_heartbeat_time.clone());
        let lease = ctx.s.leases.get_in(LEASES, &name);
        let renewed = lease.and_then(|l| l.spec.as_ref()?.renew_time.clone());
        let time = Instant::now();
        let h = self.health.entry(name).or_insert_with(|| {
            // One without a condition counts from its creation.
            let age = n
                .metadata
                .creation_timestamp
                .as_ref()
                .map_or(Duration::ZERO, since);
            let seen = if ready.is_none() {
                time.checked_sub(age).unwrap_or(time)
            } else {
                time
            };
            Health {
                seen,
                beat: beat.clone(),
                known: ready.is_some(),
                lease: renewed.clone(),
            }
        });
        if h.known != ready.is_some() || h.beat != beat {
            h.seen = time;
            h.beat = beat;
            h.known = ready.is_some();
        }
        let newer = |a: &MicroTime, b: &MicroTime| a.0 > b.0;
        if renewed
            .as_ref()
            .is_some_and(|r| h.lease.as_ref().is_none_or(|l| newer(r, l)))
        {
            h.seen = time;
            h.lease = renewed;
        }
        let grace = if ready.is_some() {
            ctx.config.node_grace
        } else {
            ctx.config.node_startup_grace
        };
        if h.seen.elapsed() <= grace {
            return Ok((**n).clone());
        }
        let mut all = n
            .status
            .as_ref()
            .and_then(|s| s.conditions.clone())
            .unwrap_or_default();
        let before = all.clone();
        for kind in ["Ready", "MemoryPressure", "DiskPressure", "PIDPressure"] {
            match all.iter_mut().find(|c| c.type_ == kind) {
                None => all.push(NodeCondition {
                    type_: kind.into(),
                    status: "Unknown".into(),
                    reason: Some("NodeStatusNeverUpdated".into()),
                    message: Some("Kubelet never posted node status.".into()),
                    last_heartbeat_time: n.metadata.creation_timestamp.clone(),
                    last_transition_time: Some(now()),
                }),
                Some(c) if c.status != "Unknown" => {
                    c.status = "Unknown".into();
                    c.reason = Some("NodeStatusUnknown".into());
                    c.message = Some("Kubelet stopped posting node status.".into());
                    c.last_transition_time = Some(now());
                }
                _ => {}
            }
        }
        if all == before {
            return Ok((**n).clone());
        }
        let new = patch(ctx, n, json!({"status": {"conditions": all}}), true).await?;
        // What was just written is not a sign of the node.
        h.known = true;
        h.beat = condition(&new, "Ready").and_then(|c| c.last_heartbeat_time.clone());
        Ok(new)
    }

    /// The pods of a silent node do not get requests any more.
    async fn mark_pods(&self, ctx: &Ctx, name: &str) -> bool {
        let mut ok = true;
        for p in ctx
            .s
            .pods
            .by(&node_index(name))
            .iter()
            .filter(|p| is_ready(p))
        {
            let c = json!({"type": "Ready", "status": "False", "lastTransitionTime": now()});
            let r = ctx
                .patch_status(&ctx.s.pods, &**p, json!({"status": {"conditions": [c]}}))
                .await;
            match r {
                Ok(p) => ctx.events.named(FROM).warning(
                    cave_scheduler::client::events::reference(&p),
                    "NodeNotReady",
                    "Node is not ready",
                ),
                Err(e) if is_not_found(&e) => {}
                Err(_) => ok = false,
            }
        }
        ok
    }

    /// Marks silent nodes so that their pods go, not too many at once.
    async fn empty(
        &mut self,
        ctx: &Ctx,
        all: &[Arc<Node>],
        states: &BTreeMap<String, (usize, usize)>,
        silent: Vec<Arc<Node>>,
    ) {
        let dark = !states.is_empty() && states.values().all(|(n, bad)| n == bad);
        if dark {
            if !self.all_silent {
                tracing::warn!("all nodes are silent, no pod is sent away");
            }
            self.all_silent = true;
            for n in all {
                let _ = mark(ctx, n, vec![], |t| {
                    t.effect == "NoExecute" && (t.key == NOT_READY || t.key == UNREACHABLE)
                })
                .await;
            }
            return;
        }
        if std::mem::take(&mut self.all_silent) {
            // Everybody gets the time to be heard again.
            self.health
                .values_mut()
                .for_each(|h| h.seen = Instant::now());
        }
        self.zones.retain(|z, _| states.contains_key(z));
        for (z, (n, bad)) in states {
            let partly = *bad > 2 && *bad as f64 / *n as f64 >= 0.55 && bad != n;
            let rate = match partly {
                false => ctx.config.eviction_rate,
                true if *n > LARGE => ctx.config.slow_eviction_rate,
                true => 0.0,
            };
            let s = self.zones.entry(z.clone()).or_default();
            let gone =
                s.at.replace(Instant::now())
                    .map(|t| t.elapsed().as_secs_f64());
            s.tokens = gone.map_or(1.0, |g| (s.tokens + g * rate).min(1.0));
            if rate == 0.0 {
                s.tokens = 0.0;
            }
        }
        for n in silent {
            let unknown = condition(&n, "Ready").is_some_and(|c| c.status == "Unknown");
            let (add, drop) = if unknown {
                (UNREACHABLE, NOT_READY)
            } else {
                (NOT_READY, UNREACHABLE)
            };
            if has_taint(&n, add, "NoExecute") {
                continue;
            }
            if !has_taint(&n, drop, "NoExecute") {
                let Some(z) = self.zones.get_mut(&zone(&n)) else {
                    continue;
                };
                if z.tokens < 1.0 {
                    continue;
                }
                z.tokens -= 1.0;
            }
            let gone = |t: &Taint| t.key == drop && t.effect == "NoExecute";
            if let Err(e) = mark(ctx, &n, vec![taint(add, "NoExecute")], gone).await {
                tracing::debug!(node = %n.key(), error = %e, "again in the next round");
                if let Some(z) = self.zones.get_mut(&zone(&n)) {
                    z.tokens = 1.0;
                }
            }
        }
    }
}

// ── Eviction ──

/// Sends pods away from nodes with a mark they do not tolerate, or not any
/// longer.
pub fn start_eviction(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.pods.on_change(move |d| {
        if !node_name(d.object()).is_empty() {
            to.add(key(&**d.object()));
        }
    });
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.nodes.on_change(move |d| {
        let hard = |n: &Node| -> Vec<Taint> {
            taints(n)
                .into_iter()
                .filter(|t| t.effect == "NoExecute")
                .collect()
        };
        let changed = match d {
            Delta::Updated(a, b) => hard(a) != hard(b),
            Delta::Added(n) => !hard(n).is_empty(),
            Delta::Deleted(_) => true,
        };
        let Some(c) = c.upgrade().filter(|_| changed) else {
            return;
        };
        for p in c.s.pods.by(&node_index(&d.object().key())) {
            to.add(key(&*p));
        }
    });
    /// Since when a pod has been counting down, by uid.
    type Since = Mutex<HashMap<String, Instant>>;
    let since: Arc<Since> = Arc::default();
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("taint-eviction", 8, stop, move |k| {
        let (c, q, since) = (c.clone(), again.clone(), since.clone());
        async move {
            let map = || since.lock().unwrap_or_else(|e| e.into_inner());
            let Some(p) = c.s.pods.get(&k) else {
                map().retain(|uid, _| c.s.pods.by_uid(uid).is_some());
                return Ok(());
            };
            let uid = p.uid().to_string();
            let node = c.s.nodes.get(node_name(&p));
            match node.and_then(|n| stays(&p, &n)) {
                None => {
                    map().remove(&uid);
                    Ok(())
                }
                Some(_) if is_going(&p) => Ok(()),
                Some(time) => {
                    let from = *map().entry(uid).or_insert_with(Instant::now);
                    let left = time.saturating_sub(from.elapsed());
                    if left.is_zero() {
                        evict(&c, &p).await
                    } else {
                        q.add_after(k, left);
                        Ok(())
                    }
                }
            }
        }
    })
    .boxed()
}

/// How long the pod may stay on the node. `None`: for ever.
fn stays(p: &Pod, n: &Node) -> Option<Duration> {
    let tolerations = p
        .spec
        .as_ref()
        .and_then(|s| s.tolerations.clone())
        .unwrap_or_default();
    let mut least: Option<i64> = None;
    for t in taints(n).iter().filter(|t| t.effect == "NoExecute") {
        // Without a toleration it has to go at once.
        let Some(by) = tolerations.iter().find(|x| tolerates(x, t)) else {
            return Some(Duration::ZERO);
        };
        if let Some(s) = by.toleration_seconds {
            least = Some(least.map_or(s, |l| l.min(s)));
        }
    }
    least.map(|s| Duration::from_secs(s.max(0) as u64))
}

async fn evict(ctx: &Ctx, p: &Pod) -> Result {
    let c = json!({"type": "DisruptionTarget", "status": "True", "reason": "DeletionByTaintManager",
        "observedGeneration": p.metadata.generation, "message": "Taint manager: deleting due to NoExecute taint", "lastTransitionTime": now()});
    match ctx
        .patch_status(&ctx.s.pods, p, json!({"status": {"conditions": [c]}}))
        .await
    {
        Err(e) if is_not_found(&e) => return Ok(()),
        r => r?,
    };
    let what = cave_scheduler::client::events::reference(p);
    let m = format!("Marking for deletion Pod {}", p.key());
    ctx.events
        .named("taint-eviction-controller")
        .normal(what, "TaintManagerEviction", m);
    ctx.delete(&ctx.s.pods, p, None).await?;
    Ok(())
}

// ── Pods nobody ends ──

/// Ends pods that no kubelet will end: those on nodes that do not exist,
/// those that never had a node, those on a node that was declared out of
/// service, and the oldest of too many that have ended.
pub fn start_pod_gc(ctx: &Arc<Ctx>) -> Work {
    let ctx = ctx.clone();
    async move {
        // Nodes that are not there, and since when.
        let mut missing: HashMap<String, Instant> = HashMap::new();
        loop {
            let period = Duration::from_secs(20).min(ctx.config.lost_node_grace);
            tokio::time::sleep(period.max(Duration::from_millis(100))).await;
            if let Err(e) = pod_gc(&ctx, &mut missing).await {
                tracing::debug!(error = %e, "again in the next round");
            }
        }
    }
    .boxed()
}

async fn pod_gc(ctx: &Ctx, missing: &mut HashMap<String, Instant>) -> Result {
    let pods = ctx.s.pods.list();
    // One that cannot be ended must not hold up the others.
    let mut first = Ok(());
    let mut ended: Vec<_> = pods
        .iter()
        .filter(|p| has_ended(p) && !is_going(p))
        .cloned()
        .collect();
    let over = ended.len().saturating_sub(ctx.config.ended_pods);
    if ctx.config.ended_pods > 0 && over > 0 {
        ended.sort_by_key(|p| {
            let evicted = p.status.as_ref().and_then(|s| s.reason.as_deref()) == Some("Evicted");
            (
                !evicted,
                p.metadata
                    .creation_timestamp
                    .as_ref()
                    .map(|t| t.0.as_second()),
            )
        });
        for p in &ended[..over] {
            first = first.and(end(ctx, p, None).await);
        }
    }
    for p in pods.iter().filter(|p| is_going(p)) {
        let node = ctx.s.nodes.get(node_name(p));
        let out = node.is_some_and(|n| {
            let ready = condition(&n, "Ready").is_some_and(|c| c.status == "True");
            !ready && taints(&n).iter().any(|t| t.key == OUT_OF_SERVICE)
        });
        if out || node_name(p).is_empty() {
            first = first.and(end(ctx, p, None).await);
        }
    }
    let lost: HashSet<String> = pods
        .iter()
        .map(|p| node_name(p).to_string())
        .filter(|n| !n.is_empty() && ctx.s.nodes.get(n).is_none())
        .collect();
    missing.retain(|n, _| lost.contains(n));
    for n in lost {
        let since = *missing.entry(n.clone()).or_insert_with(Instant::now);
        if since.elapsed() < ctx.config.lost_node_grace {
            continue;
        }
        match nodes(ctx).get_opt(&n).await {
            Ok(None) => {}
            Ok(Some(_)) => continue,
            Err(e) => {
                first = first.and(Err(e.into()));
                continue;
            }
        }
        let c = json!({"type": "DisruptionTarget", "status": "True", "reason": "DeletionByPodGC",
            "message": "PodGC: node no longer exists", "lastTransitionTime": now()});
        for p in pods.iter().filter(|p| node_name(p) == n) {
            first = first.and(end(ctx, p, Some(c.clone())).await);
        }
    }
    first
}

async fn end(ctx: &Ctx, p: &Pod, why: Option<Value>) -> Result {
    if !has_ended(p) {
        let mut s = json!({"status": {"phase": "Failed"}});
        if let Some(c) = why {
            s["status"]["conditions"] = json!([c]);
        }
        match ctx.patch_status(&ctx.s.pods, p, s).await {
            Err(e) if is_not_found(&e) => return Ok(()),
            r => r?,
        };
    }
    let dp = DeleteParams {
        grace_period_seconds: Some(0),
        preconditions: Some(Preconditions {
            uid: p.metadata.uid.clone(),
            resource_version: None,
        }),
        ..Default::default()
    };
    let api = ctx.api::<Pod>(p.metadata.namespace.as_deref().unwrap_or(""));
    match api
        .delete(p.metadata.name.as_deref().unwrap_or(""), &dp)
        .await
    {
        Ok(e) => {
            if let Some(p) = e.left() {
                ctx.s.pods.removed(p);
            }
            Ok(())
        }
        Err(e) if is_not_found(&e) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
