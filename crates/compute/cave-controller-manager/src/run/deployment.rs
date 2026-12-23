// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Deployments: a ReplicaSet for each version, and the way from one to the
//! next (`pkg/controller/deployment`).

use super::common::*;
use super::replicaset::deployment_key;
use super::{Ctx, Work, key};
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::Selector;
use cave_scheduler::client::{is_already_exists, is_namespace_terminating, now};
use futures::FutureExt;
use k8s_openapi::api::apps::v1::{
    Deployment, DeploymentCondition, DeploymentStatus, ReplicaSet, ReplicaSetSpec,
};
use k8s_openapi::api::core::v1::PodTemplateSpec;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const FROM: &str = "deployment-controller";
const REVISION: &str = "deployment.kubernetes.io/revision";
const HISTORY: &str = "deployment.kubernetes.io/revision-history";
const DESIRED: &str = "deployment.kubernetes.io/desired-replicas";
const MOST: &str = "deployment.kubernetes.io/max-replicas";
const HASH: &str = "pod-template-hash";
/// Annotations of a Deployment that its sets do not get.
const OWN: [&str; 6] = [
    "kubectl.kubernetes.io/last-applied-configuration",
    REVISION,
    HISTORY,
    DESIRED,
    MOST,
    "deprecated.deployment.rollback.to",
];
/// The longest list of former revisions.
const HISTORY_LENGTH: usize = 2000;

const PROGRESSING: &str = "Progressing";
const AVAILABLE: &str = "Available";
const FAILURE: &str = "ReplicaFailure";
const PAUSED: &str = "DeploymentPaused";
const TIMED_OUT: &str = "ProgressDeadlineExceeded";
const COMPLETE: &str = "NewReplicaSetAvailable";

type Set = Arc<ReplicaSet>;

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s
        .deployments
        .on_change(move |d| to.add(key(&**d.object())));
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.replica_sets.on_change(move |d| {
        let rs = d.object();
        if let Delta::Updated(old, _) = d {
            if let Some(k) = deployment_key(old).filter(|k| Some(k) != deployment_key(rs).as_ref())
            {
                to.add(k);
            }
        }
        if let Some(k) = deployment_key(rs) {
            to.add(k);
        } else if let (Some(c), None) = (c.upgrade(), controller_of(&rs.metadata)) {
            for d in
                c.s.deployments
                    .in_namespace(rs.metadata.namespace.as_deref().unwrap_or(""))
            {
                if selector(&d).matches_opt(&rs.metadata.labels) {
                    to.add(key(&*d));
                }
            }
        }
    });
    // One that replaces all at once waits for the last old pod to be gone.
    let (to, c) = (q.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        let (Delta::Deleted(p), Some(c)) = (d, c.upgrade()) else {
            return;
        };
        let of = owner_in::<ReplicaSet>(&c.s.replica_sets, &p.metadata);
        if let Some(k) = of.and_then(|rs| deployment_key(&rs)) {
            to.add(k);
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("deployment", 5, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { sync(&c, &k, &q).await }
    })
    .boxed()
}

fn selector(d: &Deployment) -> Selector {
    Selector::of(d.spec.as_ref().map(|s| &s.selector))
}

fn size(rs: &ReplicaSet) -> i32 {
    rs.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1)
}

fn note<'a>(m: &'a ObjectMeta, k: &str) -> Option<&'a String> {
    m.annotations.as_ref()?.get(k)
}

fn revision(rs: &ReplicaSet) -> i64 {
    note(&rs.metadata, REVISION)
        .and_then(|r| r.parse().ok())
        .unwrap_or(0)
}

fn created(rs: &ReplicaSet) -> (i64, String) {
    let t = rs
        .metadata
        .creation_timestamp
        .as_ref()
        .map_or(0, |t| t.0.as_second());
    (t, rs.metadata.name.clone().unwrap_or_default())
}

/// The template without the label that tells the versions apart.
fn plain(t: Option<&PodTemplateSpec>) -> PodTemplateSpec {
    let mut t = t.cloned().unwrap_or_default();
    if let Some(m) = &mut t.metadata {
        if let Some(l) = &mut m.labels {
            l.remove(HASH);
            if l.is_empty() {
                m.labels = None;
            }
        }
        m.creation_timestamp = None;
        if *m == ObjectMeta::default() {
            t.metadata = None;
        }
    }
    t
}

fn condition<'a>(s: &'a DeploymentStatus, kind: &str) -> Option<&'a DeploymentCondition> {
    s.conditions.as_ref()?.iter().find(|c| c.type_ == kind)
}

fn drop_condition(s: &mut DeploymentStatus, kind: &str) {
    if let Some(c) = &mut s.conditions {
        c.retain(|c| c.type_ != kind);
    }
}

fn set_condition(
    s: &mut DeploymentStatus,
    kind: &str,
    status: &str,
    reason: &str,
    message: String,
) {
    let mut since = now();
    if let Some(old) = condition(s, kind) {
        if old.status == status && old.reason.as_deref() == Some(reason) {
            return;
        }
        if old.status == status {
            since = old.last_transition_time.clone().unwrap_or(since);
        }
    }
    drop_condition(s, kind);
    s.conditions
        .get_or_insert_with(Vec::new)
        .push(DeploymentCondition {
            type_: kind.into(),
            status: status.into(),
            reason: Some(reason.into()),
            message: Some(message),
            last_update_time: Some(now()),
            last_transition_time: Some(since),
        });
}

/// A Deployment that is being worked on.
struct Rollout<'a> {
    ctx: &'a Ctx,
    q: &'a WorkQueue<String>,
    d: Deployment,
    replicas: i32,
    /// How many more pods than asked for there may be, and how many fewer.
    surge: i32,
    unavailable: i32,
    rolling: bool,
    new: Option<Set>,
    /// All others, also those without pods.
    old: Vec<Set>,
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>) -> Result {
    let Some(d) = ctx.s.deployments.get(k) else {
        return Ok(());
    };
    let d = (*d).clone();
    let spec = d.spec.clone().unwrap_or_default();
    let sel = selector(&d);
    if sel.is_empty() {
        ctx.events.named(FROM).warning(
            reference(&d),
            "SelectingAll",
            "This deployment is selecting all pods. A non-empty selector is required.",
        );
        return Ok(());
    }
    let mut sets = ctx.claim(&d, &ctx.s.replica_sets, &sel, |_| true).await?;
    sets.sort_by_key(|r| created(r));

    let strategy = spec.strategy.clone().unwrap_or_default();
    let rolling = strategy.type_.as_deref() != Some("Recreate");
    let replicas = spec.replicas.unwrap_or(1);
    let (mut surge, mut unavailable) = (0, 0);
    if rolling {
        let r = strategy.rolling_update.unwrap_or_default();
        surge = scaled(r.max_surge.as_ref(), replicas, true);
        unavailable = scaled(r.max_unavailable.as_ref(), replicas, false);
        if surge == 0 && unavailable == 0 {
            unavailable = 1;
        }
        unavailable = unavailable.min(replicas);
    }
    let want = plain(Some(&spec.template));
    let of = |r: &Set| plain(r.spec.as_ref().and_then(|s| s.template.as_ref()));
    let at = sets.iter().position(|r| of(r) == want);
    let new = at.map(|i| sets.remove(i));
    let mut r = Rollout {
        ctx,
        q,
        d,
        replicas,
        surge,
        unavailable,
        rolling,
        new,
        old: sets,
    };
    if r.d.metadata.deletion_timestamp.is_some() {
        r.adjust_new().await?;
        return r.write_status(false).await;
    }
    r.note_pause().await?;
    if spec.paused == Some(true) {
        return r.scale_all(true).await;
    }
    r.adjust_new().await?;
    let changed = r.active().iter().any(|rs| {
        let desired: Option<i32> = note(&rs.metadata, DESIRED).and_then(|n| n.parse().ok());
        desired.is_some_and(|n| n != r.replicas)
    });
    if changed {
        return r.scale_all(false).await;
    }
    if rolling {
        r.roll().await
    } else {
        r.recreate().await
    }
}

impl Rollout<'_> {
    fn sets(&self) -> impl Iterator<Item = &Set> {
        self.old.iter().chain(&self.new)
    }

    /// The sets that are to have pods.
    fn active(&self) -> Vec<Set> {
        self.sets().filter(|r| size(r) > 0).cloned().collect()
    }

    fn deadline(&self) -> Option<i32> {
        let n = self.d.spec.as_ref()?.progress_deadline_seconds?;
        (n != i32::MAX).then_some(n)
    }

    fn status(&mut self) -> &mut DeploymentStatus {
        self.d.status.get_or_insert_with(Default::default)
    }

    fn progress(&self) -> Option<&DeploymentCondition> {
        condition(self.d.status.as_ref()?, PROGRESSING)
    }

    async fn save(&mut self) -> Result {
        self.d = self
            .ctx
            .replace_status(&self.ctx.s.deployments, &self.d)
            .await?;
        Ok(())
    }

    fn say(&self, reason: &str, message: String) {
        self.ctx
            .events
            .named(FROM)
            .normal(reference(&self.d), reason, message);
    }

    /// A pause stops the clock of the deadline.
    async fn note_pause(&mut self) -> Result {
        if self.deadline().is_none() {
            return Ok(());
        }
        let reason = self
            .progress()
            .and_then(|c| c.reason.clone())
            .unwrap_or_default();
        if reason == TIMED_OUT {
            return Ok(());
        }
        let paused = self.d.spec.as_ref().and_then(|s| s.paused) == Some(true);
        let (reason, message) = match (paused, reason == PAUSED) {
            (true, false) => (PAUSED, "Deployment is paused"),
            (false, true) => ("DeploymentResumed", "Deployment is resumed"),
            _ => return Ok(()),
        };
        set_condition(
            self.status(),
            PROGRESSING,
            "Unknown",
            reason,
            message.into(),
        );
        self.save().await
    }

    /// The annotations of the new set: those of the Deployment, and the number
    /// of the revision, which is always the highest.
    fn annotate(&self, notes: &mut BTreeMap<String, String>) -> String {
        for (k, v) in self.d.metadata.annotations.iter().flatten() {
            if !OWN.contains(&k.as_str()) {
                notes.insert(k.clone(), v.clone());
            }
        }
        let next = self.old.iter().map(|r| revision(r)).max().unwrap_or(0) + 1;
        let had = notes.get(REVISION).cloned();
        let was: i64 = had.as_ref().and_then(|r| r.parse().ok()).unwrap_or(0);
        if was < next {
            notes.insert(REVISION.into(), next.to_string());
            if let Some(had) = had {
                let mut past: Vec<String> = notes
                    .get(HISTORY)
                    .filter(|h| !h.is_empty())
                    .map(|h| h.split(',').map(str::to_string).collect())
                    .unwrap_or_default();
                past.push(had);
                while past.len() > 1
                    && past.iter().map(|p| p.len() + 1).sum::<usize>() > HISTORY_LENGTH
                {
                    past.remove(0);
                }
                notes.insert(HISTORY.into(), past.join(","));
            }
        }
        notes.get(REVISION).cloned().unwrap_or_default()
    }

    fn mark_size(&self, notes: &mut BTreeMap<String, String>) {
        notes.insert(DESIRED.into(), self.replicas.to_string());
        notes.insert(MOST.into(), (self.replicas + self.surge).to_string());
    }

    /// Brings the annotations of the new set, if there is one, and the
    /// revision of the Deployment up to date.
    async fn adjust_new(&mut self) -> Result {
        let Some(new) = self.new.clone() else {
            return Ok(());
        };
        let mut rs = (*new).clone();
        let revision = self.annotate(rs.metadata.annotations.get_or_insert_with(BTreeMap::new));
        let min_ready = self.d.spec.as_ref().and_then(|s| s.min_ready_seconds);
        if let Some(s) = &mut rs.spec {
            if s.min_ready_seconds.unwrap_or(0) != min_ready.unwrap_or(0) {
                s.min_ready_seconds = min_ready;
            }
        }
        if rs != *new {
            let rs = self.ctx.replace(&self.ctx.s.replica_sets, &rs).await?;
            self.new = Some(Arc::new(rs));
        }
        let mut changed = self.set_revision(&revision);
        if self.deadline().is_some() && self.progress().is_none() {
            let name = new.metadata.name.clone().unwrap_or_default();
            let message = format!("Found new replica set \"{name}\"");
            set_condition(
                self.status(),
                PROGRESSING,
                "True",
                "FoundNewReplicaSet",
                message,
            );
            changed = true;
        }
        if changed { self.save().await } else { Ok(()) }
    }

    fn set_revision(&mut self, revision: &str) -> bool {
        let notes = self
            .d
            .metadata
            .annotations
            .get_or_insert_with(BTreeMap::new);
        notes.insert(REVISION.into(), revision.into()).as_deref() != Some(revision)
    }

    /// The set for the template as it is now; it is created when there is none.
    async fn need_new(&mut self) -> Result<Set> {
        if let Some(n) = &self.new {
            return Ok(n.clone());
        }
        let spec = self.d.spec.clone().unwrap_or_default();
        let collision = self.d.status.as_ref().and_then(|s| s.collision_count);
        let hash = template_hash(&spec.template, collision);
        let mut template = spec.template.clone();
        let labels = template
            .metadata
            .get_or_insert_with(Default::default)
            .labels
            .get_or_insert_with(BTreeMap::new);
        labels.insert(HASH.into(), hash.clone());
        let labels = labels.clone();
        let mut sel = spec.selector.clone();
        sel.match_labels
            .get_or_insert_with(BTreeMap::new)
            .insert(HASH.into(), hash.clone());
        let have: i32 = self.old.iter().map(|r| size(r)).sum();
        let count = if self.rolling {
            (self.replicas + self.surge - have).clamp(0, self.replicas)
        } else {
            self.replicas
        };
        let mut notes = BTreeMap::new();
        let revision = self.annotate(&mut notes);
        self.mark_size(&mut notes);
        let mut name = self.d.metadata.name.clone().unwrap_or_default();
        name.truncate(253 - 1 - hash.len());
        let rs = ReplicaSet {
            metadata: ObjectMeta {
                name: Some(format!("{name}-{hash}")),
                namespace: self.d.metadata.namespace.clone(),
                labels: Some(labels),
                annotations: Some(notes),
                owner_references: Some(vec![controller_ref(&self.d)]),
                ..Default::default()
            },
            spec: Some(ReplicaSetSpec {
                replicas: Some(count),
                min_ready_seconds: spec.min_ready_seconds,
                selector: sel,
                template: Some(template),
            }),
            status: None,
        };
        let new = match self.ctx.create(&self.ctx.s.replica_sets, &rs).await {
            Ok(n) => n,
            Err(e) if is_already_exists(&e) => return self.collided(&rs, e).await,
            Err(e) => {
                if !is_namespace_terminating(&e) {
                    let m = format!(
                        "Failed to create new replica set \"{}\": {}",
                        rs.metadata.name.unwrap_or_default(),
                        message(&e)
                    );
                    if self.deadline().is_some() {
                        let s = self.status();
                        set_condition(s, PROGRESSING, "False", "ReplicaSetCreateError", m.clone());
                        let _ = self.save().await;
                    }
                    self.ctx.events.named(FROM).warning(
                        reference(&self.d),
                        "ReplicaSetCreateError",
                        m,
                    );
                }
                return Err(e.into());
            }
        };
        let name = new.metadata.name.clone().unwrap_or_default();
        if count > 0 {
            self.say(
                "ScalingReplicaSet",
                format!("Scaled up replica set {name} from 0 to {count}"),
            );
        }
        let new = Arc::new(new);
        self.new = Some(new.clone());
        let mut changed = self.set_revision(&revision);
        if self.deadline().is_some() {
            let m = format!("Created new replica set \"{name}\"");
            set_condition(
                self.status(),
                PROGRESSING,
                "True",
                "NewReplicaSetCreated",
                m,
            );
            changed = true;
        }
        if changed {
            self.save().await?;
        }
        Ok(new)
    }

    /// Somebody has the name. If it is ours after all, the store was behind;
    /// if not, the next name is another one.
    async fn collided(&mut self, rs: &ReplicaSet, e: kube::Error) -> Result<Set> {
        let ns = self.d.metadata.namespace.clone().unwrap_or_default();
        let api = self.ctx.api::<ReplicaSet>(&ns);
        let live = api.get(rs.metadata.name.as_deref().unwrap_or("")).await?;
        let template = |r: &ReplicaSet| plain(r.spec.as_ref().and_then(|s| s.template.as_ref()));
        let ours = controller_of(&live.metadata)
            .is_some_and(|o| Some(&o.uid) == self.d.metadata.uid.as_ref());
        if ours && template(&live) == template(rs) {
            self.ctx.s.replica_sets.wrote(live.clone());
            let live = Arc::new(live);
            self.new = Some(live.clone());
            return Ok(live);
        }
        let s = self.status();
        s.collision_count = Some(s.collision_count.unwrap_or(0) + 1);
        self.save().await?;
        Err(e.into())
    }

    /// Gives a set another size and puts what came of it in its place.
    async fn resize(&mut self, rs: &Set, to: i32, mark: bool) -> Result<bool> {
        let from = size(rs);
        if from == to && !mark {
            return Ok(false);
        }
        let mut new = (**rs).clone();
        self.mark_size(new.metadata.annotations.get_or_insert_with(BTreeMap::new));
        if let Some(s) = &mut new.spec {
            s.replicas = Some(to);
        }
        if new == **rs {
            return Ok(false);
        }
        let new = Arc::new(self.ctx.replace(&self.ctx.s.replica_sets, &new).await?);
        if from != to {
            let name = new.metadata.name.as_deref().unwrap_or("");
            let how = if to > from { "up" } else { "down" };
            self.say(
                "ScalingReplicaSet",
                format!("Scaled {how} replica set {name} from {from} to {to}"),
            );
        }
        for slot in self.old.iter_mut().chain(&mut self.new) {
            if slot.uid() == new.uid() {
                *slot = new.clone();
            }
        }
        Ok(from != to)
    }

    /// The size of the Deployment changed, or it is paused: the sets that have
    /// pods share the new size in proportion to what they have.
    async fn scale_all(&mut self, paused: bool) -> Result {
        if paused {
            self.adjust_new().await?;
        }
        let active = self.active();
        let saturated = self.new.as_ref().is_some_and(|n| {
            let desired: Option<i32> = note(&n.metadata, DESIRED).and_then(|n| n.parse().ok());
            size(n) == self.replicas
                && desired == Some(self.replicas)
                && available(n) == self.replicas
        });
        if active.len() <= 1 {
            let newest = self.old.iter().max_by_key(|r| created(r)).cloned();
            let one = active.first().cloned().or(self.new.clone()).or(newest);
            if let Some(rs) = one {
                self.resize(&rs, self.replicas, false).await?;
            }
        } else if saturated {
            for rs in self.old.clone().iter().filter(|r| size(r) > 0) {
                self.resize(rs, 0, false).await?;
            }
        } else if self.rolling {
            self.share(active).await?;
        }
        if paused {
            self.clean().await?;
        }
        self.write_status(false).await
    }

    async fn share(&mut self, mut active: Vec<Set>) -> Result {
        let have: i32 = active.iter().map(|r| size(r)).sum();
        let most = if self.replicas > 0 {
            self.replicas + self.surge
        } else {
            0
        };
        let add = most - have;
        // The largest first; among equals the newest gets more and the oldest
        // loses more.
        active.sort_by(|a, b| {
            let by_age = if add > 0 {
                created(b).cmp(&created(a))
            } else {
                created(a).cmp(&created(b))
            };
            size(b).cmp(&size(a)).then(by_age)
        });
        let was = self.d.status.as_ref().and_then(|s| s.replicas).unwrap_or(0);
        let mut added = 0;
        let mut sizes: Vec<i32> = Vec::new();
        for rs in &active {
            let n = size(rs);
            let mut part = 0;
            if add != 0 && add != added {
                let fraction = if self.replicas == 0 {
                    -n
                } else {
                    let before: Option<i32> = note(&rs.metadata, MOST).and_then(|m| m.parse().ok());
                    let before = before.filter(|b| *b > 0).unwrap_or(was);
                    if before == 0 {
                        0
                    } else {
                        let whole = f64::from(n) * f64::from(self.replicas + self.surge);
                        (whole / f64::from(before)).round() as i32 - n
                    }
                };
                part = if add > 0 {
                    fraction.min(add - added)
                } else {
                    fraction.max(add - added)
                };
            }
            added += part;
            sizes.push(n + part);
        }
        if add != 0 {
            sizes[0] = (sizes[0] + add - added).max(0);
        }
        for (rs, n) in active.iter().zip(sizes) {
            self.resize(rs, n, true).await?;
        }
        Ok(())
    }

    /// Replaces the pods a few at a time.
    async fn roll(&mut self) -> Result {
        let new = self.need_new().await?;
        let have: i32 = self.sets().map(|r| size(r)).sum();
        let to = if size(&new) > self.replicas {
            self.replicas
        } else {
            let room = (self.replicas + self.surge - have).max(0);
            size(&new) + room.min(self.replicas - size(&new))
        };
        if self.resize(&new, to, false).await? {
            return self.write_status(true).await;
        }
        if self.shrink_old().await? {
            return self.write_status(true).await;
        }
        if self.is_complete() {
            self.clean().await?;
        }
        self.write_status(true).await
    }

    /// Takes pods from the old sets, first those that do not work anyway, as
    /// long as enough pods are available.
    async fn shrink_old(&mut self) -> Result<bool> {
        let Some(new) = self.new.clone() else {
            return Ok(false);
        };
        let have: i32 = self.sets().map(|r| size(r)).sum();
        if have == size(&new) {
            return Ok(false);
        }
        let least = self.replicas - self.unavailable;
        let waiting = size(&new) - available(&new);
        let mut room = have - least - waiting;
        if room <= 0 {
            return Ok(false);
        }
        let mut done = false;
        for rs in self.old.clone().iter().filter(|r| size(r) > 0) {
            let n = room.min(size(rs) - available(rs));
            if n > 0 {
                done |= self.resize(rs, size(rs) - n, false).await?;
                room -= n;
            }
        }
        let working: i32 = self.sets().map(|r| available(r)).sum();
        let mut room = working - least;
        for rs in self.old.clone().iter().filter(|r| size(r) > 0) {
            let n = room.min(size(rs));
            if n > 0 {
                done |= self.resize(rs, size(rs) - n, false).await?;
                room -= n;
            }
        }
        Ok(done)
    }

    /// Ends all old pods before the first new one starts.
    async fn recreate(&mut self) -> Result {
        let mut done = false;
        for rs in self.old.clone().iter().filter(|r| size(r) > 0) {
            done |= self.resize(rs, 0, false).await?;
        }
        if done {
            return self.write_status(true).await;
        }
        let runs = self.old.iter().any(|rs| {
            rs.status.as_ref().is_some_and(|s| s.replicas > 0)
                || self
                    .ctx
                    .s
                    .pods
                    .owned_by(rs.uid())
                    .iter()
                    .any(|p| !has_ended(p))
        });
        if runs {
            return self.write_status(true).await;
        }
        let new = self.need_new().await?;
        self.resize(&new, self.replicas, false).await?;
        if self.is_complete() {
            self.clean().await?;
        }
        self.write_status(true).await
    }

    fn is_complete(&self) -> bool {
        self.d
            .status
            .as_ref()
            .is_some_and(|s| complete(&self.d, s, self.replicas))
    }

    /// Deletes the oldest sets without pods that are more than the history
    /// is to have.
    async fn clean(&mut self) -> Result {
        let Some(keep) = self.d.spec.as_ref().and_then(|s| s.revision_history_limit) else {
            return Ok(());
        };
        let mut old: Vec<Set> = self
            .old
            .iter()
            .filter(|r| r.metadata.deletion_timestamp.is_none())
            .cloned()
            .collect();
        let over = old.len().saturating_sub(keep.max(0) as usize);
        old.sort_by_key(|r| (revision(r), created(r)));
        for rs in old.iter().take(over) {
            let s = rs.status.clone().unwrap_or_default();
            if s.replicas != 0 || size(rs) != 0 || rs.metadata.generation > s.observed_generation {
                continue;
            }
            self.ctx
                .delete(&self.ctx.s.replica_sets, &**rs, None)
                .await?;
        }
        Ok(())
    }

    fn count(&self) -> DeploymentStatus {
        let old = self.d.status.clone().unwrap_or_default();
        let of = |f: fn(&ReplicaSet) -> i32| self.sets().map(|r| f(r)).sum::<i32>();
        let working = of(available);
        let some = |n: i32| (n != 0).then_some(n);
        let mut s = DeploymentStatus {
            observed_generation: self.d.metadata.generation,
            replicas: some(of(|r| r.status.as_ref().map_or(0, |s| s.replicas))),
            updated_replicas: some(
                self.new
                    .as_ref()
                    .and_then(|r| r.status.as_ref())
                    .map_or(0, |s| s.replicas),
            ),
            ready_replicas: some(of(|r| {
                r.status
                    .as_ref()
                    .and_then(|s| s.ready_replicas)
                    .unwrap_or(0)
            })),
            available_replicas: some(working),
            unavailable_replicas: some((of(size) - working).max(0)),
            terminating_replicas: Some(of(|r| {
                r.status
                    .as_ref()
                    .and_then(|s| s.terminating_replicas)
                    .unwrap_or(0)
            })),
            collision_count: old.collision_count,
            conditions: old.conditions,
        };
        if working >= self.replicas - self.unavailable {
            let m = "Deployment has minimum availability.";
            set_condition(
                &mut s,
                AVAILABLE,
                "True",
                "MinimumReplicasAvailable",
                m.into(),
            );
        } else {
            let m = "Deployment does not have minimum availability.";
            set_condition(
                &mut s,
                AVAILABLE,
                "False",
                "MinimumReplicasUnavailable",
                m.into(),
            );
        }
        s
    }

    async fn write_status(&mut self, rollout: bool) -> Result {
        let mut s = self.count();
        if rollout {
            self.judge(&mut s);
        }
        if self.d.status.as_ref() == Some(&s) {
            if rollout {
                self.look_again(&s);
            }
            return Ok(());
        }
        self.d.status = Some(s);
        self.save().await
    }

    /// Whether the rollout is complete, goes on, or takes too long.
    fn judge(&self, s: &mut DeploymentStatus) {
        let old = self.d.status.clone().unwrap_or_default();
        let Some(deadline) = self.deadline() else {
            drop_condition(s, PROGRESSING);
            return self.failures(s);
        };
        let was = condition(&old, PROGRESSING).cloned();
        let reason = was.as_ref().and_then(|c| c.reason.as_deref()).unwrap_or("");
        let n = |v: Option<i32>| v.unwrap_or(0);
        if !(n(s.replicas) == n(s.updated_replicas) && reason == COMPLETE) {
            let what = match &self.new {
                Some(r) => format!(
                    "ReplicaSet \"{}\"",
                    r.metadata.name.as_deref().unwrap_or("")
                ),
                None => format!(
                    "Deployment \"{}\"",
                    self.d.metadata.name.as_deref().unwrap_or("")
                ),
            };
            let moves = n(s.updated_replicas) > n(old.updated_replicas)
                || n(s.replicas) - n(s.updated_replicas)
                    < n(old.replicas) - n(old.updated_replicas)
                || n(s.ready_replicas) > n(old.ready_replicas)
                || n(s.available_replicas) > n(old.available_replicas);
            let late = was.as_ref().is_some_and(|c| {
                let updated = c.last_update_time.as_ref().map_or(Duration::ZERO, since);
                reason == TIMED_OUT || updated > Duration::from_secs(deadline.max(0) as u64)
            });
            if complete(&self.d, s, self.replicas) {
                let m = format!("{what} has successfully progressed.");
                set_condition(s, PROGRESSING, "True", COMPLETE, m);
            } else if moves {
                // Every step counts anew.
                let since = was
                    .filter(|c| c.status == "True")
                    .and_then(|c| c.last_transition_time);
                drop_condition(s, PROGRESSING);
                let m = format!("{what} is progressing.");
                set_condition(s, PROGRESSING, "True", "ReplicaSetUpdated", m);
                if let (Some(t), Some(c)) =
                    (since, s.conditions.as_mut().and_then(|c| c.last_mut()))
                {
                    c.last_transition_time = Some(t);
                }
            } else if late && reason != COMPLETE {
                let m = format!("{what} has timed out progressing.");
                set_condition(s, PROGRESSING, "False", TIMED_OUT, m);
            }
        }
        self.failures(s)
    }

    /// What keeps a set from creating its pods is told here as well.
    fn failures(&self, s: &mut DeploymentStatus) {
        let of = |r: &Set| {
            let c = r.status.as_ref()?.conditions.as_ref()?;
            c.iter().find(|c| c.type_ == FAILURE).cloned()
        };
        match self.new.iter().chain(&self.old).find_map(of) {
            Some(c) => {
                let (reason, message) =
                    (c.reason.unwrap_or_default(), c.message.unwrap_or_default());
                set_condition(s, FAILURE, &c.status, &reason, message);
            }
            None => drop_condition(s, FAILURE),
        }
    }

    /// Nothing changes any more: the deadline has to be looked at in time.
    fn look_again(&self, s: &DeploymentStatus) {
        let (Some(deadline), Some(c)) = (self.deadline(), condition(s, PROGRESSING)) else {
            return;
        };
        if c.reason.as_deref() == Some(TIMED_OUT) || complete(&self.d, s, self.replicas) {
            return;
        }
        let gone = c.last_update_time.as_ref().map_or(Duration::ZERO, since);
        let left = Duration::from_secs(deadline.max(0) as u64).saturating_sub(gone);
        self.q
            .add_after(self.d.key(), left + Duration::from_secs(1));
    }
}

fn available(rs: &ReplicaSet) -> i32 {
    rs.status
        .as_ref()
        .and_then(|s| s.available_replicas)
        .unwrap_or(0)
}

fn complete(d: &Deployment, s: &DeploymentStatus, replicas: i32) -> bool {
    [s.updated_replicas, s.replicas, s.available_replicas]
        .iter()
        .all(|n| n.unwrap_or(0) == replicas)
        && s.observed_generation >= d.metadata.generation
}
