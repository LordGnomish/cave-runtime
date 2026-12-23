// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! StatefulSets: pods with numbers, one after the other, each with its own
//! volumes (`pkg/controller/statefulset`).

use super::common::*;
use super::history::{self, Revision};
use super::replicaset::old_owner;
use super::{Ctx, Work, key};
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::is_already_exists;
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::Selector;
use futures::FutureExt;
use k8s_openapi::api::apps::v1::{StatefulSet, StatefulSetSpec, StatefulSetStatus};
use k8s_openapi::api::core::v1::{
    PersistentVolumeClaim, PersistentVolumeClaimVolumeSource, Pod, PodTemplateSpec, Volume,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use std::collections::BTreeMap;
use std::sync::Arc;

const FROM: &str = "statefulset-controller";
const HASH: &str = "controller.kubernetes.io/hash";
const REVISION: &str = "controller-revision-hash";
const POD_NAME: &str = "statefulset.kubernetes.io/pod-name";
const POD_INDEX: &str = "apps.kubernetes.io/pod-index";

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s
        .stateful_sets
        .on_change(move |d| to.add(key(&**d.object())));
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        if let Delta::Updated(old, _) = d {
            old_owner::<StatefulSet>(d, old, &to);
        }
        let m = &d.object().metadata;
        if let Some(k) = owner_key::<StatefulSet>(m) {
            to.add(k);
        } else if let (Some(c), None) = (c.upgrade(), controller_of(m)) {
            for s in
                c.s.stateful_sets
                    .in_namespace(m.namespace.as_deref().unwrap_or(""))
            {
                if selector(&s).matches_opt(&m.labels) {
                    to.add(key(&*s));
                }
            }
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("statefulset", 5, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { sync(&c, &k, &q).await }
    })
    .boxed()
}

fn selector(s: &StatefulSet) -> Selector {
    Selector::of(s.spec.as_ref().map(|s| &s.selector))
}

/// The number at the end of the name, if the rest is the name of the set.
fn ordinal(set: &str, p: &Pod) -> Option<i32> {
    let (parent, n) = p.metadata.name.as_deref()?.rsplit_once('-')?;
    (parent == set)
        .then(|| n.parse().ok())
        .flatten()
        .filter(|n| *n >= 0)
}

fn revision_of(p: &Pod) -> &str {
    p.metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(REVISION))
        .map_or("", |r| r)
}

struct Round<'a> {
    ctx: &'a Ctx,
    set: Arc<StatefulSet>,
    spec: StatefulSetSpec,
    name: String,
    current: Revision,
    update: Revision,
    /// What a pod below the partition is made of.
    current_template: PodTemplateSpec,
    collision: i32,
    first: i32,
    count: i32,
    partition: Option<i32>,
    unavailable: i32,
    rolling: bool,
    /// One at a time.
    ordered: bool,
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>) -> Result {
    let Some(set) = ctx.s.stateful_sets.get(k) else {
        return Ok(());
    };
    let spec = set.spec.clone().unwrap_or_default();
    let name = set.metadata.name.clone().unwrap_or_default();
    let sel = selector(&set);
    if sel.is_empty() {
        return Ok(());
    }
    let mut revisions = history::of(ctx, &*set, &spec.selector).await?;
    let (update, collision) = newest(ctx, &set, &spec, &mut revisions).await?;
    let was = set.status.as_ref().and_then(|s| s.current_revision.clone());
    let current = revisions
        .iter()
        .find(|r| Some(history::name(r)) == was.as_deref())
        .cloned()
        .unwrap_or_else(|| update.clone());
    let pods = ctx
        .claim(&*set, &ctx.s.pods, &sel, |p| ordinal(&name, p).is_some())
        .await?;

    let strategy = spec.update_strategy.clone().unwrap_or_default();
    let rolling = strategy.type_.as_deref() != Some("OnDelete");
    let r = strategy.rolling_update;
    let count = spec.replicas.unwrap_or(1).max(0);
    let round = Round {
        ctx,
        current_template: history::template_of(&current).unwrap_or_else(|| spec.template.clone()),
        partition: r.as_ref().and_then(|r| r.partition),
        unavailable: match r.as_ref().and_then(|r| r.max_unavailable.as_ref()) {
            Some(m) => scaled(Some(m), count, true).max(1),
            None => 1,
        },
        first: spec.ordinals.as_ref().and_then(|o| o.start).unwrap_or(0),
        ordered: spec.pod_management_policy.as_deref() != Some("Parallel"),
        set,
        spec,
        name,
        current,
        update,
        collision,
        count,
        rolling,
    };
    let done = if round.set.metadata.deletion_timestamp.is_none() {
        round.act(&pods).await
    } else {
        Ok(())
    };
    round.status(q).await?;
    round.trim(&revisions).await?;
    done
}

/// The revision of the template as it is now.
async fn newest(
    ctx: &Ctx,
    set: &StatefulSet,
    spec: &StatefulSetSpec,
    all: &mut Vec<Revision>,
) -> Result<(Revision, i32)> {
    let mut collision = set
        .status
        .as_ref()
        .and_then(|s| s.collision_count)
        .unwrap_or(0);
    let data = history::data_of(&spec.template);
    let next = all.last().map_or(1, |r| r.revision + 1);
    let last = all.last().cloned();
    if let Some(i) = all.iter().rposition(|r| history::same_data(r, &data)) {
        let r = all[i].clone();
        if last.is_some_and(|l| l.uid() == r.uid()) {
            return Ok((r, collision));
        }
        // An older template is wanted again: it is the newest now.
        let r = history::renumber(ctx, &r, next).await?;
        all[i] = r.clone();
        history::sort(all);
        return Ok((r, collision));
    }
    loop {
        let (new, _) = history::new(set, &spec.template, next, collision, HASH);
        match ctx.create(&ctx.s.revisions, &new).await {
            Ok(r) => {
                let r = Arc::new(r);
                all.push(r.clone());
                return Ok((r, collision));
            }
            Err(e) if is_already_exists(&e) => {
                let ns = set.metadata.namespace.as_deref().unwrap_or("");
                let live = ctx.api(ns).get(history::name(&new)).await?;
                if history::same_data(&live, &data) {
                    ctx.s.revisions.wrote(live);
                    return Err(Error::Other("the revision was not known yet".into()));
                }
                collision += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

impl Round<'_> {
    fn min_ready(&self) -> i32 {
        self.spec.min_ready_seconds.unwrap_or(0)
    }

    fn in_range(&self, n: i32) -> bool {
        (self.first..self.first + self.count).contains(&n)
    }

    fn works(&self, p: &Pod) -> bool {
        phase(p) == "Running" && is_available(p, self.min_ready()) && !is_going(p)
    }

    fn claim_name(&self, template: &PersistentVolumeClaim, n: i32) -> String {
        format!(
            "{}-{}-{n}",
            template.metadata.name.as_deref().unwrap_or(""),
            self.name
        )
    }

    /// The pod with this number, of the version that number is to have.
    fn pod(&self, n: i32) -> Pod {
        let old = self.rolling
            && match self.partition {
                Some(p) => n < self.first + p,
                None => {
                    let s = self.set.status.as_ref().and_then(|s| s.current_replicas);
                    n < self.first + s.unwrap_or(0)
                }
            };
        let (t, r) = if old {
            (&self.current_template, &self.current)
        } else {
            (&self.spec.template, &self.update)
        };
        let mut pod = pod_from(&*self.set, t);
        let name = format!("{}-{n}", self.name);
        // The prefix is there as well, as upstream leaves it.
        pod.metadata.name = Some(name.clone());
        let labels = pod.metadata.labels.get_or_insert_with(BTreeMap::new);
        labels.insert(POD_NAME.into(), name.clone());
        labels.insert(POD_INDEX.into(), n.to_string());
        labels.insert(REVISION.into(), history::name(r).into());
        let spec = pod.spec.get_or_insert_with(Default::default);
        spec.hostname = Some(name);
        spec.subdomain = self.spec.service_name.clone();
        let claims = self
            .spec
            .volume_claim_templates
            .as_deref()
            .unwrap_or_default();
        let mut volumes: Vec<Volume> = claims
            .iter()
            .map(|c| Volume {
                name: c.metadata.name.clone().unwrap_or_default(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: self.claim_name(c, n),
                    read_only: None,
                }),
                ..Default::default()
            })
            .collect();
        let others = spec.volumes.take().unwrap_or_default();
        let own: Vec<String> = volumes.iter().map(|v| v.name.clone()).collect();
        volumes.extend(others.into_iter().filter(|v| !own.contains(&v.name)));
        spec.volumes = (!volumes.is_empty()).then_some(volumes);
        pod
    }

    async fn act(&self, pods: &[Arc<Pod>]) -> Result {
        let mut have: BTreeMap<i32, Arc<Pod>> = BTreeMap::new();
        let mut over: Vec<(i32, Arc<Pod>)> = Vec::new();
        for p in pods {
            let Some(n) = ordinal(&self.name, p) else {
                continue;
            };
            if self.in_range(n) {
                have.insert(n, p.clone());
            } else {
                over.push((n, p.clone()));
            }
        }
        over.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        let numbers: Vec<i32> = (self.first..self.first + self.count).collect();
        if self.ordered {
            for n in &numbers {
                if !self.keep(*n, have.get(n)).await? {
                    return Ok(());
                }
            }
        } else {
            let (_, failed) = slow_start(numbers.len(), |i| {
                self.keep(numbers[i], have.get(&numbers[i]))
            })
            .await;
            if let Some(e) = failed {
                return Err(e);
            }
        }
        for (n, p) in &over {
            self.own_claims(*n, p, true).await?;
        }
        // From the highest number down. In order, each has to be gone before
        // the next, and one that works waits until all others do.
        let broken = have
            .values()
            .chain(over.iter().rev().map(|(_, p)| p))
            .find(|p| !self.works(p));
        for (_, p) in &over {
            if is_going(p) {
                if self.ordered {
                    return Ok(());
                }
                continue;
            }
            let first_broken = broken.is_some_and(|b| b.uid() == p.uid());
            if self.ordered && !self.works(p) && !first_broken {
                return Ok(());
            }
            self.ctx.delete_pod(&*self.set, p, FROM).await?;
            if self.ordered {
                return Ok(());
            }
        }
        if self.rolling && !numbers.iter().any(|n| !have.contains_key(n)) {
            self.roll(&have).await?;
        }
        Ok(())
    }

    /// Looks after one number. `false`: the next has to wait.
    async fn keep(&self, n: i32, p: Option<&Arc<Pod>>) -> Result<bool> {
        let Some(p) = p else {
            let pod = self.pod(n);
            self.make_claims(n, None).await?;
            self.ctx.create_pod(&*self.set, &pod, FROM).await?;
            return Ok(false);
        };
        if has_ended(p) {
            if !is_going(p) {
                self.ctx.delete_pod(&*self.set, p, FROM).await?;
            }
            return Ok(false);
        }
        if phase(p) == "Pending" {
            self.make_claims(n, Some(p)).await?;
        }
        if self.ordered && !self.works(p) {
            return Ok(false);
        }
        self.own_claims(n, p, false).await?;
        let labels = p.metadata.labels.as_ref();
        if labels.and_then(|l| l.get(POD_NAME)) != p.metadata.name.as_ref() {
            let patch = serde_json::json!({"metadata": {"labels": {
                POD_NAME: p.metadata.name, POD_INDEX: n.to_string()}}});
            self.ctx.patch(&self.ctx.s.pods, &**p, patch).await?;
        }
        Ok(true)
    }

    /// Makes the claims that are missing for a pod, which may not be there yet.
    async fn make_claims(&self, n: i32, p: Option<&Pod>) -> Result {
        let pod = format!("{}-{n}", self.name);
        let ns = self.set.metadata.namespace.clone();
        for t in self.spec.volume_claim_templates.iter().flatten() {
            let name = self.claim_name(t, n);
            let store = &self.ctx.s.claims;
            if let Some(c) = store.get_in(ns.as_deref().unwrap_or(""), &name) {
                if c.metadata.deletion_timestamp.is_some() {
                    return Err(Error::Other(format!("the claim {name} is being deleted")));
                }
                // It goes with a pod of this name that was here before.
                let uid = p.map(|p| p.uid());
                let former =
                    |r: &OwnerReference| r.kind == "Pod" && r.name == pod && Some(&*r.uid) != uid;
                if c.metadata.owner_references.iter().flatten().any(former) {
                    return Err(Error::Other(format!(
                        "the claim {name} goes with the former pod"
                    )));
                }
                continue;
            }
            let mut c = t.clone();
            c.metadata.name = Some(name.clone());
            c.metadata.namespace = ns.clone();
            c.status = None;
            let labels = c.metadata.labels.get_or_insert_with(BTreeMap::new);
            labels.extend(self.spec.selector.match_labels.clone().unwrap_or_default());
            let ev = self.ctx.events.named(FROM);
            match self.ctx.create(store, &c).await {
                Ok(_) => ev.normal(
                    reference(&*self.set),
                    "SuccessfulCreate",
                    format!(
                        "create Claim {name} Pod {0}-{n} in StatefulSet {0} success",
                        self.name
                    ),
                ),
                Err(e) if is_already_exists(&e) => {}
                Err(e) => {
                    let m = format!(
                        "create Claim {name} for Pod {0}-{n} in StatefulSet {0} failed error: {1}",
                        self.name,
                        message(&e)
                    );
                    ev.warning(reference(&*self.set), "FailedCreate", m);
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }

    /// Who the claims of a pod go with: the set, the pod, or nobody.
    async fn own_claims(&self, n: i32, p: &Pod, over: bool) -> Result {
        let policy = self
            .spec
            .persistent_volume_claim_retention_policy
            .clone()
            .unwrap_or_default();
        let delete = |w: &Option<String>| w.as_deref() == Some("Delete");
        let with_pod = delete(&policy.when_scaled) && over;
        let with_set = delete(&policy.when_deleted) && !with_pod;
        let ns = self.set.metadata.namespace.as_deref().unwrap_or("");
        for t in self.spec.volume_claim_templates.iter().flatten() {
            let Some(c) = self.ctx.s.claims.get_in(ns, &self.claim_name(t, n)) else {
                continue;
            };
            let refs = c.metadata.owner_references.clone().unwrap_or_default();
            let mine = |r: &OwnerReference| {
                (r.kind == "StatefulSet" && r.name == self.name)
                    || (r.kind == "Pod" && Some(&r.name) == p.metadata.name.as_ref())
            };
            let mut want: Vec<_> = refs.iter().filter(|r| !mine(r)).cloned().collect();
            if with_set {
                want.push(controller_ref(&*self.set));
            }
            if with_pod {
                want.push(controller_ref(p));
            }
            if want != refs {
                let mut c = (*c).clone();
                c.metadata.owner_references = (!want.is_empty()).then_some(want);
                self.ctx.replace(&self.ctx.s.claims, &c).await?;
            }
        }
        Ok(())
    }

    /// Replaces pods of the former version, the highest number first.
    async fn roll(&self, have: &BTreeMap<i32, Arc<Pod>>) -> Result {
        let down = have.values().filter(|p| !self.works(p)).count() as i32;
        let lowest = self.first + self.partition.unwrap_or(0);
        if self.unavailable > 1 {
            let mut room = self.unavailable - down;
            for (n, p) in have.iter().rev() {
                if room > 0 && *n >= lowest && self.is_old(p) && !is_going(p) {
                    self.ctx.delete_pod(&*self.set, p, FROM).await?;
                    room -= 1;
                }
            }
            return Ok(());
        }
        for (n, p) in have.iter().rev() {
            if *n < lowest {
                break;
            }
            if self.is_old(p) && !is_going(p) {
                return self.ctx.delete_pod(&*self.set, p, FROM).await;
            }
            if !self.works(p) {
                break;
            }
        }
        Ok(())
    }

    fn is_old(&self, p: &Pod) -> bool {
        revision_of(p) != history::name(&self.update)
    }

    fn pods_now(&self) -> Vec<Arc<Pod>> {
        let sel = selector(&self.set);
        let mut all = self.ctx.s.pods.owned_by(self.set.uid());
        all.retain(|p| ordinal(&self.name, p).is_some() && sel.matches_opt(&p.metadata.labels));
        all
    }

    async fn status(&self, q: &WorkQueue<String>) -> Result {
        let pods = self.pods_now();
        let count = |f: &dyn Fn(&Pod) -> bool| pods.iter().filter(|p| f(p)).count() as i32;
        let of = |r: &Revision| count(&|p| !is_going(p) && revision_of(p) == history::name(r));
        let ready = |p: &Pod| phase(p) == "Running" && is_ready(p);
        let some = |n: i32| (n != 0).then_some(n);
        let mut s = StatefulSetStatus {
            observed_generation: self.set.metadata.generation,
            replicas: count(&|p| !phase(p).is_empty()),
            ready_replicas: some(count(&ready)),
            available_replicas: Some(count(&|p| ready(p) && is_available(p, self.min_ready()))),
            current_replicas: some(of(&self.current)),
            updated_replicas: some(of(&self.update)),
            current_revision: Some(history::name(&self.current).into()),
            update_revision: Some(history::name(&self.update).into()),
            collision_count: Some(self.collision),
            conditions: self.set.status.as_ref().and_then(|s| s.conditions.clone()),
        };
        let all = |n: Option<i32>| n.unwrap_or(0) == self.count;
        if self.rolling
            && all(s.updated_replicas)
            && all(s.ready_replicas)
            && s.replicas == self.count
        {
            s.current_replicas = s.updated_replicas;
            s.current_revision = s.update_revision.clone();
        }
        if s.ready_replicas != s.available_replicas {
            if let Some(d) = next_available(pods.iter().map(|p| &**p), self.min_ready()) {
                q.add_after(self.set.key(), d);
            }
        }
        if self.set.status.as_ref() == Some(&s) {
            return Ok(());
        }
        let mut set = (*self.set).clone();
        set.status = Some(s);
        self.ctx
            .replace_status(&self.ctx.s.stateful_sets, &set)
            .await?;
        Ok(())
    }

    async fn trim(&self, revisions: &[Revision]) -> Result {
        let pods = self.pods_now();
        let used = |r: &Revision| {
            let n = history::name(r);
            n == history::name(&self.current)
                || n == history::name(&self.update)
                || pods.iter().any(|p| revision_of(p) == n)
        };
        let unused: Vec<Revision> = revisions.iter().filter(|r| !used(r)).cloned().collect();
        history::trim(self.ctx, &unused, self.spec.revision_history_limit).await
    }
}
