// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! DaemonSets: a pod on every node that fits (`pkg/controller/daemon`).

use super::common::*;
use super::history::{self, Revision};
use super::replicaset::old_owner;
use super::{Ctx, Work, key};
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::is_already_exists;
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::{Selector, pod_wants_node, untolerated};
use futures::FutureExt;
use k8s_openapi::api::apps::v1::{DaemonSet, DaemonSetSpec, DaemonSetStatus};
use k8s_openapi::api::core::v1::{
    Node, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm, Pod, PodSpec, PodTemplateSpec,
    Toleration,
};

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const FROM: &str = "daemonset-controller";
const HASH: &str = "controller-revision-hash";
const GENERATION: &str = "pod-template-generation";
const GENERATION_NOTE: &str = "deprecated.daemonset.template.generation";
const BURST: usize = 250;

/// When a failed pod on a node was replaced last, and the pause since then.
type Pauses = Mutex<HashMap<String, (Instant, Duration)>>;

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s
        .daemon_sets
        .on_change(move |d| to.add(key(&**d.object())));
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        if let Delta::Updated(old, _) = d {
            old_owner::<DaemonSet>(d, old, &to);
        }
        let m = &d.object().metadata;
        if let Some(k) = owner_key::<DaemonSet>(m) {
            to.add(k);
        } else if let (Some(c), None) = (c.upgrade(), controller_of(m)) {
            for ds in
                c.s.daemon_sets
                    .in_namespace(m.namespace.as_deref().unwrap_or(""))
            {
                if selector(&ds).matches_opt(&m.labels) {
                    to.add(key(&*ds));
                }
            }
        }
    });
    let to = q.clone();
    ctx.s.revisions.on_change(move |d| {
        if let Some(k) = owner_key::<DaemonSet>(&d.object().metadata) {
            to.add(k);
        }
    });
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.nodes.on_change(move |d| {
        if let Delta::Updated(a, b) = d {
            let taints = |n: &Node| {
                n.spec
                    .as_ref()
                    .and_then(|s| s.taints.clone())
                    .unwrap_or_default()
            };
            if a.metadata.labels == b.metadata.labels && taints(a) == taints(b) {
                return;
            }
        }
        for ds in c.upgrade().iter().flat_map(|c| c.s.daemon_sets.list()) {
            to.add(key(&*ds));
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    let pauses: Arc<Pauses> = Arc::default();
    q.work("daemonset", 2, stop, move |k| {
        let (c, q, p) = (c.clone(), again.clone(), pauses.clone());
        async move { sync(&c, &k, &q, &p).await }
    })
    .boxed()
}

fn selector(ds: &DaemonSet) -> Selector {
    Selector::of(ds.spec.as_ref().map(|s| &s.selector))
}

/// What the pods of a DaemonSet put up with, besides what they say themselves.
fn add_tolerations(spec: &mut PodSpec) {
    let list = spec.tolerations.get_or_insert_with(Vec::new);
    let mut wanted = vec![
        ("not-ready", "NoExecute"),
        ("unreachable", "NoExecute"),
        ("disk-pressure", "NoSchedule"),
        ("memory-pressure", "NoSchedule"),
        ("pid-pressure", "NoSchedule"),
        ("unschedulable", "NoSchedule"),
    ];
    if spec.host_network == Some(true) {
        wanted.push(("network-unavailable", "NoSchedule"));
    }
    for (name, effect) in wanted {
        let t = Toleration {
            key: Some(format!("node.kubernetes.io/{name}")),
            operator: Some("Exists".into()),
            effect: Some(effect.into()),
            ..Default::default()
        };
        // One for the same key, effect and value is replaced.
        let same = |o: &Toleration| {
            o.key == t.key
                && o.effect == t.effect
                && o.operator == t.operator
                && o.value.as_deref().unwrap_or("").is_empty()
        };
        match list.iter_mut().find(|o| same(o)) {
            Some(o) => *o = t,
            None => list.push(t),
        }
    }
}

/// Whether the node is to have a pod, and whether one that is there may stay.
fn wants(spec: &DaemonSetSpec, node: &Node) -> (bool, bool) {
    let mut pod = spec.template.spec.clone().unwrap_or_default();
    let name = node.metadata.name.as_deref().unwrap_or("");
    if pod
        .node_name
        .as_deref()
        .is_some_and(|n| !n.is_empty() && n != name)
        || !pod_wants_node(&pod, node)
    {
        return (false, false);
    }
    add_tolerations(&mut pod);
    let taints = node
        .spec
        .as_ref()
        .and_then(|s| s.taints.as_deref())
        .unwrap_or_default();
    let t = pod.tolerations.as_deref().unwrap_or_default();
    let fits = untolerated(taints, t, &["NoSchedule", "NoExecute"]).is_none();
    (
        fits,
        fits || untolerated(taints, t, &["NoExecute"]).is_none(),
    )
}

/// The node for which a pod was made, or on which it is.
fn node_of(p: &Pod) -> String {
    let there = node_name(p);
    if !there.is_empty() {
        return there.into();
    }
    let terms = p
        .spec
        .as_ref()
        .and_then(|s| s.affinity.as_ref()?.node_affinity.as_ref())
        .and_then(|a| {
            a.required_during_scheduling_ignored_during_execution
                .as_ref()
        });
    let fields = terms.iter().flat_map(|t| &t.node_selector_terms);
    fields
        .flat_map(|t| t.match_fields.iter().flatten())
        .find(|r| r.key == "metadata.name" && r.operator == "In")
        .and_then(|r| r.values.as_ref()?.first().cloned())
        .unwrap_or_default()
}

/// The pod of a set for one node: the scheduler puts it there and nowhere else.
fn pod_for(ds: &DaemonSet, template: &PodTemplateSpec, node: &str) -> Pod {
    let mut pod = pod_from(ds, template);
    let only = NodeSelectorRequirement {
        key: "metadata.name".into(),
        operator: "In".into(),
        values: Some(vec![node.into()]),
    };
    let spec = pod.spec.get_or_insert_with(Default::default);
    let affinity = spec.affinity.get_or_insert_with(Default::default);
    let affinity = affinity.node_affinity.get_or_insert_with(Default::default);
    affinity.required_during_scheduling_ignored_during_execution = Some(NodeSelector {
        node_selector_terms: vec![NodeSelectorTerm {
            match_fields: Some(vec![only]),
            match_expressions: None,
        }],
    });
    pod
}

struct Round<'a> {
    ctx: &'a Ctx,
    q: &'a WorkQueue<String>,
    pauses: &'a Pauses,
    ds: Arc<DaemonSet>,
    spec: DaemonSetSpec,
    hash: String,
    template: PodTemplateSpec,
    nodes: Vec<Arc<Node>>,
    surge: i32,
    unavailable: i32,
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>, pauses: &Pauses) -> Result {
    let Some(ds) = ctx.s.daemon_sets.get(k) else {
        return Ok(());
    };
    let spec = ds.spec.clone().unwrap_or_default();
    if selector(&ds).is_empty() {
        ctx.events.named(FROM).warning(
            reference(&*ds),
            "SelectingAll",
            "This daemon set is selecting all pods. A non-empty selector is required.",
        );
        return Ok(());
    }
    if ds.metadata.deletion_timestamp.is_some() {
        return Ok(());
    }
    let (current, old) = revisions(ctx, &ds, &spec).await?;
    let hash = current
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(HASH).cloned())
        .unwrap_or_default();
    let mut template = spec.template.clone();
    add_tolerations(template.spec.get_or_insert_with(Default::default));
    let labels = template
        .metadata
        .get_or_insert_with(Default::default)
        .labels
        .get_or_insert_with(BTreeMap::new);
    if let Some(g) = ds
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(GENERATION_NOTE))
    {
        labels.insert(GENERATION.into(), g.clone());
    }
    labels.insert(HASH.into(), hash.clone());
    let mut nodes = ctx.s.nodes.list();
    nodes.sort_by_key(|n| n.metadata.name.clone());
    let desired = nodes.iter().filter(|n| wants(&spec, n).0).count() as i32;
    let rolling = spec
        .update_strategy
        .as_ref()
        .and_then(|s| s.rolling_update.clone())
        .unwrap_or_default();
    let surge = scaled(rolling.max_surge.as_ref(), desired, true);
    let mut unavailable = match &rolling.max_unavailable {
        Some(m) => scaled(Some(m), desired, true),
        None => i32::from(surge == 0),
    };
    if surge == 0 && unavailable == 0 {
        unavailable = 1;
    }
    let r = Round {
        ctx,
        q,
        pauses,
        ds,
        spec,
        hash,
        template,
        nodes,
        surge,
        unavailable,
    };
    let done = r.act(&old).await;
    let status = r.status().await;
    done.and(status)
}

/// The revision for the template as it is now, and the others.
async fn revisions(
    ctx: &Ctx,
    ds: &DaemonSet,
    spec: &DaemonSetSpec,
) -> Result<(Revision, Vec<Revision>)> {
    let all = history::of(ctx, ds, &spec.selector).await?;
    let data = history::data_of(&spec.template);
    let (mut same, old): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|r| history::same_data(r, &data));
    let number = old.iter().map(|r| r.revision).max().unwrap_or(0) + 1;
    if let Some(mut current) = same.pop() {
        for twin in same {
            ctx.delete(&ctx.s.revisions, &*twin, None).await?;
        }
        if current.revision < number {
            current = history::renumber(ctx, &current, number).await?;
        }
        return Ok((current, old));
    }
    let collision = ds
        .status
        .as_ref()
        .and_then(|s| s.collision_count)
        .unwrap_or(0);
    let (new, _) = history::new(ds, &spec.template, number, collision, HASH);
    match ctx.create(&ctx.s.revisions, &new).await {
        Ok(r) => Ok((Arc::new(r), old)),
        Err(e) if is_already_exists(&e) => {
            // The name is taken by another template: count up, and next time
            // it is another name.
            let mut ds = ds.clone();
            let s = ds.status.get_or_insert_with(Default::default);
            s.collision_count = Some(collision + 1);
            ctx.replace_status(&ctx.s.daemon_sets, &ds).await?;
            Err(e.into())
        }
        Err(e) => Err(e.into()),
    }
}

/// The pod on a node that counts.
fn by_age(pods: &mut [Arc<Pod>]) {
    pods.sort_by_key(|p| {
        let t = p
            .metadata
            .creation_timestamp
            .as_ref()
            .map_or(0, |t| t.0.as_second());
        (node_name(p).is_empty(), t, p.metadata.name.clone())
    });
}

impl Round<'_> {
    async fn pods(&self) -> Result<BTreeMap<String, Vec<Arc<Pod>>>> {
        let all = self
            .ctx
            .claim(&*self.ds, &self.ctx.s.pods, &selector(&self.ds), |_| true)
            .await?;
        let mut on: BTreeMap<String, Vec<Arc<Pod>>> = BTreeMap::new();
        for p in all {
            on.entry(node_of(&p)).or_default().push(p);
        }
        on.values_mut().for_each(|p| by_age(p));
        Ok(on)
    }

    fn min_ready(&self) -> i32 {
        self.spec.min_ready_seconds.unwrap_or(0)
    }

    fn is_new(&self, p: &Pod) -> bool {
        let l = p.metadata.labels.as_ref();
        let generation = self
            .ds
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get(GENERATION_NOTE));
        l.and_then(|l| l.get(HASH)) == Some(&self.hash)
            || (generation.is_some() && l.and_then(|l| l.get(GENERATION)) == generation)
    }

    async fn act(&self, old: &[Revision]) -> Result {
        let on = self.pods().await?;
        let (mut need, mut gone) = (Vec::new(), Vec::new());
        for n in &self.nodes {
            let name = n.metadata.name.clone().unwrap_or_default();
            let pods = on.get(&name).map(Vec::as_slice).unwrap_or_default();
            self.on_node(n, &name, pods, &mut need, &mut gone);
        }
        // Pods for nodes that are not there and that never got one.
        for (n, pods) in &on {
            if !self
                .nodes
                .iter()
                .any(|x| x.metadata.name.as_ref() == Some(n))
            {
                gone.extend(
                    pods.iter()
                        .filter(|p| node_name(p).is_empty() && !is_going(p))
                        .cloned(),
                );
            }
        }
        if !(need.is_empty() && gone.is_empty()) {
            // The update goes on in the next round, with what comes of this.
            return self.write(need, gone).await;
        }
        let kind = self
            .spec
            .update_strategy
            .as_ref()
            .and_then(|s| s.type_.as_deref());
        if kind != Some("OnDelete") {
            let (need, gone) = self.roll(&on);
            self.write(need, gone).await?;
        }
        let used: Vec<&String> = on
            .values()
            .flatten()
            .filter_map(|p| p.metadata.labels.as_ref()?.get(HASH))
            .collect();
        let over = old
            .len()
            .saturating_sub(self.spec.revision_history_limit.unwrap_or(10).max(0) as usize);
        let hash = |r: &Revision| {
            r.metadata
                .labels
                .as_ref()
                .and_then(|l| l.get(HASH).cloned())
        };
        for r in old
            .iter()
            .filter(|r| !hash(r).is_some_and(|h| used.contains(&&h)))
            .take(over)
        {
            self.ctx.delete(&self.ctx.s.revisions, &**r, None).await?;
        }
        Ok(())
    }

    fn on_node(
        &self,
        n: &Node,
        name: &str,
        pods: &[Arc<Pod>],
        need: &mut Vec<String>,
        gone: &mut Vec<Arc<Pod>>,
    ) {
        let (should, may_stay) = wants(&self.spec, n);
        let live = pods.iter().filter(|p| !is_going(p));
        if !may_stay {
            gone.extend(live.cloned());
            return;
        }
        if pods.is_empty() {
            if should {
                need.push(name.into());
            }
            return;
        }
        let mut running = Vec::new();
        for p in live {
            match phase(p) {
                "Failed" => {
                    if let Some(wait) = self.pause(name) {
                        self.q.add_after(self.ds.key(), wait);
                        continue;
                    }
                    let m = format!(
                        "Found failed daemon pod {} on node {name}, will try to kill it",
                        p.key()
                    );
                    self.ctx
                        .events
                        .named(FROM)
                        .warning(reference(&*self.ds), "FailedDaemonPod", m);
                    gone.push(p.clone());
                }
                "Succeeded" => {
                    let m = format!(
                        "Found succeeded daemon pod {} on node {name}, will try to delete it",
                        p.key()
                    );
                    self.ctx.events.named(FROM).normal(
                        reference(&*self.ds),
                        "SucceededDaemonPod",
                        m,
                    );
                    gone.push(p.clone());
                }
                _ => running.push(p.clone()),
            }
        }
        if self.surge == 0 {
            gone.extend(running.into_iter().skip(1));
            return;
        }
        if running.is_empty() && should {
            need.push(name.into());
            return;
        }
        // During an update there may be one of each version.
        let (mut new, mut old) = (None, None);
        for p in running {
            let slot = if self.is_new(&p) { &mut new } else { &mut old };
            if slot.is_none() {
                *slot = Some(p);
            } else {
                gone.push(p);
            }
        }
        if let (Some(new), Some(old)) = (new, old) {
            if !is_ready(&old) || is_available(&new, self.min_ready()) {
                gone.push(old);
            }
        }
    }

    /// A pod that fails again and again is replaced after longer and longer
    /// pauses, from one second to 15 minutes.
    fn pause(&self, node: &str) -> Option<Duration> {
        let k = format!("{}/{:?}/{node}", self.ds.uid(), self.ds.metadata.generation);
        let mut all = self.pauses.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|_, (t, d)| t.elapsed() < *d * 2 + Duration::from_secs(60));
        match all.get_mut(&k) {
            None => {
                all.insert(k, (Instant::now(), Duration::from_secs(1)));
                None
            }
            Some((t, d)) if t.elapsed() < *d => Some(d.saturating_sub(t.elapsed())),
            Some((t, d)) => {
                *t = Instant::now();
                *d = (*d * 2).min(Duration::from_secs(900));
                None
            }
        }
    }

    /// Which pods of former versions are replaced now.
    fn roll(&self, on: &BTreeMap<String, Vec<Arc<Pod>>>) -> (Vec<String>, Vec<Arc<Pod>>) {
        let min = self.min_ready();
        let mut down = 0;
        let mut surging = 0;
        let (mut broken, mut working) = (Vec::new(), Vec::new());
        let (mut need_now, mut need) = (Vec::new(), Vec::new());
        let mut gone = Vec::new();
        for n in &self.nodes {
            let name = n.metadata.name.clone().unwrap_or_default();
            let should = wants(&self.spec, n).0;
            let Some(pods) = on.get(&name) else {
                down += i32::from(should);
                continue;
            };
            let live: Vec<_> = pods.iter().filter(|p| !is_going(p)).collect();
            let new = live.iter().find(|p| self.is_new(p));
            let old = live.iter().find(|p| !self.is_new(p));
            match (new, old) {
                (None, None) => down += 1,
                (Some(new), None) => down += i32::from(!is_available(new, min)),
                (None, Some(old)) if !is_available(old, min) => {
                    down += 1;
                    if self.surge > 0 && should {
                        need_now.push(name);
                    } else {
                        broken.push((*old).clone());
                    }
                }
                (None, Some(_)) if self.surge > 0 && should => need.push(name),
                (None, Some(old)) => working.push((*old).clone()),
                (Some(new), Some(old)) => {
                    if self.surge > 0 && is_available(new, min) {
                        gone.push((*old).clone());
                    } else if self.surge > 0 {
                        surging += 1;
                    } else {
                        down += 1;
                    }
                }
            }
        }
        let room = (self.unavailable - down).max(0) as usize;
        gone.extend(broken);
        gone.extend(working.into_iter().take(room));
        let room = (self.surge - surging).max(0) as usize;
        need_now.extend(need.into_iter().take(room));
        (need_now, gone)
    }

    async fn write(&self, need: Vec<String>, gone: Vec<Arc<Pod>>) -> Result {
        let need = &need[..need.len().min(BURST)];
        let (_, failed) = slow_start(need.len(), |i| {
            let pod = pod_for(&self.ds, &self.template, &need[i]);
            async move { self.ctx.create_pod(&*self.ds, &pod, FROM).await }
        })
        .await;
        let went = gone
            .iter()
            .take(BURST)
            .map(|p| self.ctx.delete_pod(&*self.ds, p, FROM));
        all_of(went).await?;
        match failed {
            Some(e)
                if !e
                    .kube()
                    .is_some_and(cave_scheduler::client::is_namespace_terminating) =>
            {
                Err(e)
            }
            _ => Ok(()),
        }
    }

    async fn status(&self) -> Result {
        let on = self.pods().await?;
        let mut s = DaemonSetStatus {
            observed_generation: self.ds.metadata.generation,
            collision_count: self.ds.status.as_ref().and_then(|s| s.collision_count),
            conditions: self.ds.status.as_ref().and_then(|s| s.conditions.clone()),
            ..Default::default()
        };
        let (mut available, mut updated) = (0, 0);
        for n in &self.nodes {
            let pod = on
                .get(n.metadata.name.as_deref().unwrap_or(""))
                .and_then(|p| p.first());
            if !wants(&self.spec, n).0 {
                s.number_misscheduled += i32::from(pod.is_some());
                continue;
            }
            s.desired_number_scheduled += 1;
            let Some(p) = pod else { continue };
            s.current_number_scheduled += 1;
            s.number_ready += i32::from(is_ready(p));
            available += i32::from(is_available(p, self.min_ready()));
            updated += i32::from(self.is_new(p));
        }
        let some = |n: i32| (n != 0).then_some(n);
        s.number_available = some(available);
        s.updated_number_scheduled = some(updated);
        s.number_unavailable = some(s.desired_number_scheduled - available);
        if s.number_ready != available {
            let all = on.values().flatten().map(|p| &**p);
            if let Some(d) = next_available(all, self.min_ready()) {
                self.q.add_after(self.ds.key(), d);
            }
        }
        if self.ds.status.as_ref() == Some(&s) {
            return Ok(());
        }
        let mut ds = (*self.ds).clone();
        ds.status = Some(s);
        self.ctx
            .replace_status(&self.ctx.s.daemon_sets, &ds)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tolerations_are_added_once() {
        let mut s: PodSpec = serde_json::from_value(json!({"containers": [], "tolerations": [
            {"key": "node.kubernetes.io/not-ready", "operator": "Exists", "effect": "NoExecute",
             "tolerationSeconds": 5}]}))
        .unwrap();
        add_tolerations(&mut s);
        add_tolerations(&mut s);
        let t = s.tolerations.unwrap();
        assert_eq!(t.len(), 6);
        assert!(t.iter().all(|t| t.toleration_seconds.is_none()));
    }
}
