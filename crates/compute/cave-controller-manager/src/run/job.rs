// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Jobs: pods that run until enough of them have succeeded
//! (`pkg/controller/job`, `pkg/controller/ttlafterfinished`).
//!
//! Every pod is counted exactly once, also when this program ends in between:
//! it holds its pods with a finalizer, writes the uids of the pods that ended
//! into the status, takes the finalizers away, and only then turns the uids
//! into numbers.

use super::common::*;
use super::replicaset::old_owner;
use super::{Ctx, Work, key};
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Delta, Object};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::selector::Selector;
use cave_scheduler::client::{is_not_found, now};
use futures::FutureExt;
use k8s_openapi::api::batch::v1::{Job, JobCondition, JobSpec, JobStatus, UncountedTerminatedPods};
use k8s_openapi::api::core::v1::{Container, EnvVar, EnvVarSource, ObjectFieldSelector, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::api::PropagationPolicy;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FROM: &str = "job-controller";
const TRACKING: &str = "batch.kubernetes.io/job-tracking";
const INDEX: &str = "batch.kubernetes.io/job-completion-index";
const INDEX_FAILURES: &str = "batch.kubernetes.io/job-index-failure-count";
const INDEX_IGNORED: &str = "batch.kubernetes.io/job-index-ignored-failure-count";
const INDEX_ENV: &str = "JOB_COMPLETION_INDEX";
/// Pods created or deleted, and uids kept in the status, in one round.
const BURST: usize = 500;

const COMPLETE: &str = "Complete";
const FAILED: &str = "Failed";
const SUSPENDED: &str = "Suspended";
const FAILURE_TARGET: &str = "FailureTarget";
const SUCCESS_MET: &str = "SuccessCriteriaMet";

/// How often a Job failed since its last success, and when last.
type Records = Mutex<HashMap<String, (u32, Option<Time>)>>;

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let loose: Arc<WorkQueue<String>> = Arc::default();
    let (to, free, c) = (q.clone(), loose.clone(), Arc::downgrade(ctx));
    ctx.s.jobs.on_change(move |d| {
        let j = d.object();
        to.add(key(&**j));
        if matches!(d, Delta::Deleted(_)) || is_finished(j) {
            for p in c.upgrade().iter().flat_map(|c| c.s.pods.owned_by(j.uid())) {
                free.add(key(&*p));
            }
        }
    });
    let (to, free, c) = (q.clone(), loose.clone(), Arc::downgrade(ctx));
    ctx.s.pods.on_change(move |d| {
        if let Delta::Updated(old, _) = d {
            old_owner::<Job>(d, old, &to);
        }
        let p = d.object();
        let m = &p.metadata;
        if let Some(k) = owner_key::<Job>(m) {
            to.add(k);
        } else if let (Some(c), None) = (c.upgrade(), controller_of(m)) {
            for j in c.s.jobs.in_namespace(m.namespace.as_deref().unwrap_or("")) {
                if selector(&j).matches_opt(&m.labels) {
                    to.add(key(&*j));
                }
            }
        }
        if is_held(p) && !matches!(d, Delta::Deleted(_)) {
            free.add(key(&**p));
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    let records: Arc<Records> = Arc::default();
    let jobs = q.work("job", 5, stop, move |k| {
        let (c, q, r) = (c.clone(), again.clone(), records.clone());
        async move { sync(&c, &k, &q, &r).await }
    });
    let c = ctx.clone();
    let pods = loose.work("job-orphans", 5, ctx.stop.clone(), move |k| {
        let c = c.clone();
        async move { let_go(&c, &k).await }
    });
    async move {
        tokio::join!(jobs, pods);
    }
    .boxed()
}

/// A pod of a Job that is gone or has finished needs its finalizer no more.
async fn let_go(ctx: &Ctx, k: &str) -> Result {
    let Some(p) = ctx.s.pods.get(k).filter(|p| is_held(p)) else {
        return Ok(());
    };
    if let Some(j) = owner_in::<Job>(&ctx.s.jobs, &p.metadata) {
        if !is_finished(&j) {
            return Ok(());
        }
    } else if let Some(k) = owner_key::<Job>(&p.metadata) {
        // The store may be behind: a pod can be known before its Job.
        let (ns, name) = cave_scheduler::client::informer::split_key(&k);
        let live = ctx.api::<Job>(ns).get_opt(name).await?;
        let uid = controller_of(&p.metadata).map(|o| o.uid.clone());
        if live.is_some_and(|j| j.metadata.uid == uid && !is_finished(&j)) {
            return Ok(());
        }
    }
    drop_finalizer(ctx, &p).await.map(|_| ())
}

fn is_held(p: &Pod) -> bool {
    p.metadata
        .finalizers
        .iter()
        .flatten()
        .any(|f| f == TRACKING)
}

async fn drop_finalizer(ctx: &Ctx, p: &Pod) -> Result<bool> {
    let patch = json!({"metadata": {"$deleteFromPrimitiveList/finalizers": [TRACKING]}});
    match ctx.patch(&ctx.s.pods, p, patch).await {
        Ok(_) => Ok(true),
        Err(e) if is_not_found(&e) => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn selector(j: &Job) -> Selector {
    Selector::of(j.spec.as_ref().and_then(|s| s.selector.as_ref()))
}

fn condition<'a>(s: Option<&'a JobStatus>, kind: &str) -> Option<&'a JobCondition> {
    s?.conditions.as_ref()?.iter().find(|c| c.type_ == kind)
}

fn is_true(s: Option<&JobStatus>, kind: &str) -> bool {
    condition(s, kind).is_some_and(|c| c.status == "True")
}

pub fn is_finished(j: &Job) -> bool {
    is_true(j.status.as_ref(), COMPLETE) || is_true(j.status.as_ref(), FAILED)
}

/// `Some(true)` when it is complete, `Some(false)` when it failed.
pub fn outcome(j: &Job) -> Option<bool> {
    if is_true(j.status.as_ref(), COMPLETE) {
        Some(true)
    } else {
        is_true(j.status.as_ref(), FAILED).then_some(false)
    }
}

fn new_condition(kind: &str, status: &str, reason: &str, message: &str) -> JobCondition {
    JobCondition {
        type_: kind.into(),
        status: status.into(),
        reason: Some(reason.into()),
        message: Some(message.into()),
        last_probe_time: Some(now()),
        last_transition_time: Some(now()),
    }
}

/// Changes a condition; true when that is news.
fn set_condition(s: &mut JobStatus, c: JobCondition) -> bool {
    let all = s.conditions.get_or_insert_with(Vec::new);
    if let Some(old) = all.iter_mut().find(|o| o.type_ == c.type_) {
        if old.status == c.status && old.reason == c.reason && old.message == c.message {
            return false;
        }
        *old = c;
        return true;
    }
    if c.status == "False" {
        return false;
    }
    all.push(c);
    true
}

// ── Indexes ──

/// Numbers, written as "1,3-5,7" the way the status has them.
fn write_indexes(set: &BTreeSet<i32>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut it = set.iter().copied().peekable();
    while let Some(first) = it.next() {
        let mut last = first;
        while it.peek() == Some(&(last + 1)) {
            last += 1;
            it.next();
        }
        parts.push(match last - first {
            0 => first.to_string(),
            1 => format!("{first},{last}"),
            _ => format!("{first}-{last}"),
        });
    }
    parts.join(",")
}

/// The ranges in such a text, of the numbers below `all`.
fn ranges(s: &str, all: i32) -> impl Iterator<Item = (i32, i32)> + '_ {
    s.split(',').filter_map(move |part| {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b) = (a.parse().ok()?, b.parse::<i32>().ok()?.min(all - 1));
        (a <= b).then_some((a, b))
    })
}

fn read_indexes(s: Option<&String>, all: i32) -> BTreeSet<i32> {
    s.iter()
        .flat_map(|s| ranges(s, all))
        .flat_map(|(a, b)| a..=b)
        .collect()
}

/// How many of `done` the text names, and how many numbers it names at all.
fn count_in(s: &str, all: i32, done: &BTreeSet<i32>) -> (usize, usize) {
    ranges(s, all).fold((0, 0), |(have, size), (a, b)| {
        (
            have + done.range(a..=b).count(),
            size + (b as i64 - a as i64 + 1) as usize,
        )
    })
}

fn note_number(p: &Pod, k: &str) -> Option<i32> {
    p.metadata
        .annotations
        .as_ref()?
        .get(k)?
        .parse()
        .ok()
        .filter(|n| *n >= 0)
}

fn index_of(p: &Pod) -> Option<i32> {
    note_number(p, INDEX)
}

// ── Failures ──

/// What the failure policy says about a failed pod: whether the failure
/// counts, the action, and the message when the whole Job fails.
fn judge<'a>(spec: &'a JobSpec, p: &Pod) -> (bool, Option<&'a str>, Option<String>) {
    let Some(policy) = &spec.pod_failure_policy else {
        return (true, None, None);
    };
    let status = p.status.clone().unwrap_or_default();
    for (i, rule) in policy.rules.iter().enumerate() {
        let what = if let Some(codes) = &rule.on_exit_codes {
            let all = status
                .container_statuses
                .iter()
                .flatten()
                .chain(status.init_container_statuses.iter().flatten());
            all.into_iter()
                .filter(|c| codes.container_name.as_ref().is_none_or(|n| *n == c.name))
                .filter_map(|c| Some((c, c.state.as_ref()?.terminated.as_ref()?.exit_code)))
                .find(|(_, code)| {
                    let listed = codes.values.contains(code);
                    *code != 0
                        && if codes.operator == "In" {
                            listed
                        } else {
                            !listed
                        }
                })
                .map(|(c, code)| {
                    format!(
                        "Container {} for pod {} failed with exit code {code}",
                        c.name,
                        p.key()
                    )
                })
        } else {
            let wanted = rule.on_pod_conditions.iter().flatten();
            let has = status.conditions.iter().flatten();
            let has: Vec<_> = has.collect();
            wanted
                .into_iter()
                .find(|w| {
                    let status = w.status.as_deref().unwrap_or("True");
                    has.iter().any(|c| c.type_ == w.type_ && c.status == status)
                })
                .map(|w| format!("Pod {} has condition {}", p.key(), w.type_))
        };
        let Some(what) = what else { continue };
        let action = rule.action.as_str();
        return match action {
            "Ignore" => (false, Some(action), None),
            "FailJob" => (
                true,
                Some(action),
                Some(format!("{what} matching {action} rule at index {i}")),
            ),
            _ => (true, Some(action), None),
        };
    }
    (true, None, None)
}

/// When a pod ended.
fn ended_at(p: &Pod) -> Time {
    let states = p
        .status
        .iter()
        .flat_map(|s| s.container_statuses.iter().flatten());
    let times: Option<Vec<Time>> = states
        .map(|c| c.state.as_ref()?.terminated.as_ref()?.finished_at.clone())
        .collect();
    let last = times.and_then(|t| t.into_iter().max_by_key(|t| t.0));
    let not_ready = || {
        let c = pod_condition(p, "Ready").filter(|c| c.status == "False")?;
        c.last_transition_time.clone()
    };
    last.or_else(not_ready)
        .or(p.metadata.deletion_timestamp.clone())
        .or(p.metadata.creation_timestamp.clone())
        .unwrap_or_else(now)
}

/// What is left of the pause after `failures` failures, the last one at `at`.
fn pause_left(ctx: &Ctx, failures: u32, at: Option<&Time>) -> Duration {
    let (Some(at), true) = (at, failures > 0) else {
        return Duration::ZERO;
    };
    let doubled = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
    let whole = ctx
        .config
        .job_backoff
        .saturating_mul(doubled)
        .min(ctx.config.job_backoff_limit);
    whole.saturating_sub(since(at))
}

// ── One round ──

struct Round<'a> {
    ctx: &'a Ctx,
    q: &'a WorkQueue<String>,
    job: Job,
    spec: JobSpec,
    pods: Vec<Arc<Pod>>,
    active: Vec<Arc<Pod>>,
    /// Uids that are in the status and not in its numbers yet.
    uncounted: (HashSet<String>, HashSet<String>),
    succeeded: i32,
    failed: i32,
    ready: i32,
    terminating: i32,
    /// For indexed Jobs.
    done: BTreeSet<i32>,
    done_before: BTreeSet<i32>,
    lost: Option<BTreeSet<i32>>,
    /// The last failed pod of an index that will be tried again; it is kept
    /// until its successor is there, because it knows how often that was.
    kept: HashMap<i32, Arc<Pod>>,
    record: (u32, Option<Time>),
    end: Option<JobCondition>,
}

impl Round<'_> {
    fn indexed(&self) -> bool {
        self.spec.completion_mode.as_deref() == Some("Indexed")
    }

    fn completions(&self) -> i32 {
        self.spec.completions.unwrap_or(1)
    }

    fn suspended(&self) -> bool {
        self.spec.suspend == Some(true)
    }

    /// Whether a pod that is only asked to go is not replaced yet.
    fn waits_for_end(&self) -> bool {
        self.spec.pod_replacement_policy.as_deref() == Some("Failed")
            || self.spec.pod_failure_policy.is_some()
    }

    fn has_failed(&self, p: &Pod) -> bool {
        phase(p) == "Failed" || (!self.waits_for_end() && is_going(p) && phase(p) != "Succeeded")
    }

    fn index_in(&self, p: &Pod) -> Option<i32> {
        index_of(p).filter(|i| *i < self.completions())
    }

    /// Pods that are held and have not been counted, of those that `f` wants.
    fn fresh(&self, counted: &HashSet<String>, f: impl Fn(&Pod) -> bool) -> Vec<Arc<Pod>> {
        let all = self
            .pods
            .iter()
            .filter(|p| is_held(p) && !counted.contains(p.uid()));
        all.filter(|p| !self.indexed() || self.index_in(p).is_some())
            .filter(|p| f(p))
            .cloned()
            .collect()
    }

    fn status(&mut self) -> &mut JobStatus {
        self.job.status.get_or_insert_with(Default::default)
    }

    fn limit_for_index(&self) -> Option<i32> {
        self.spec.backoff_limit_per_index
    }
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>, records: &Records) -> Result {
    let Some(job) = ctx.s.jobs.get(k) else {
        records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|uid, _| ctx.s.jobs.by_uid(uid).is_some());
        return Ok(());
    };
    let spec = job.spec.clone().unwrap_or_default();
    let others = spec
        .managed_by
        .as_deref()
        .is_some_and(|m| m != "kubernetes.io/job-controller");
    if others || is_finished(&job) {
        return Ok(());
    }
    let sel = selector(&job);
    let mut pods = ctx
        .claim_and_hold(&*job, &ctx.s.pods, &sel, |_| true, Some(TRACKING))
        .await?;
    pods.sort_by_key(|p| (index_of(p), p.metadata.name.clone()));
    let active: Vec<_> = pods.iter().filter(|p| is_active(p)).cloned().collect();
    let status = job.status.clone().unwrap_or_default();
    let u = status.uncounted_terminated_pods.clone().unwrap_or_default();
    let uids = |l: Option<Vec<String>>| l.into_iter().flatten().collect::<HashSet<_>>();
    let mut r = Round {
        ctx,
        q,
        ready: active.iter().filter(|p| is_ready(p)).count() as i32,
        terminating: pods.iter().filter(|p| is_going(p) && !has_ended(p)).count() as i32,
        job: (*job).clone(),
        spec,
        pods,
        active,
        uncounted: (uids(u.succeeded), uids(u.failed)),
        succeeded: 0,
        failed: 0,
        done: BTreeSet::new(),
        done_before: BTreeSet::new(),
        lost: None,
        kept: HashMap::new(),
        record: (0, None),
        end: None,
    };
    r.status()
        .uncounted_terminated_pods
        .get_or_insert_with(Default::default);
    let good = r.fresh(&r.uncounted.0, |p| phase(p) == "Succeeded");
    let bad = r.fresh(&r.uncounted.1, |p| r.has_failed(p));
    let counts = bad.iter().filter(|p| judge(&r.spec, p).0).count();
    r.succeeded = status.succeeded.unwrap_or(0) + (good.len() + r.uncounted.0.len()) as i32;
    r.failed = status.failed.unwrap_or(0) + (counts + r.uncounted.1.len()) as i32;
    if status.start_time.is_none() && !r.suspended() {
        r.status().start_time = Some(now());
    }
    r.record = {
        let all = records.lock().unwrap_or_else(|e| e.into_inner());
        after(all.get(job.uid()).cloned().unwrap_or_default(), &good, &bad)
    };
    r.decide_end();
    let failed = r.act().await;
    r.write(records).await?;
    failed.map_or(Ok(()), Err)
}

/// The record after these pods ended: a success starts it anew.
fn after(old: (u32, Option<Time>), good: &[Arc<Pod>], bad: &[Arc<Pod>]) -> (u32, Option<Time>) {
    let success = good.iter().map(|p| ended_at(p)).max_by_key(|t| t.0);
    let mut times: Vec<Time> = bad.iter().map(|p| ended_at(p)).collect();
    times.sort_by_key(|t| t.0);
    if let Some(s) = &success {
        times.retain(|t| t.0 > s.0);
    }
    let last = times.last().cloned();
    match (success, last) {
        (None, None) => old,
        (None, last) => (old.0 + times.len() as u32, last),
        (Some(_), last) => (times.len() as u32, last),
    }
}

impl Round<'_> {
    fn fail(&mut self, reason: &str, message: &str) {
        self.end = Some(new_condition(FAILURE_TARGET, "True", reason, message));
    }

    /// Whether the Job is over, and how.
    fn decide_end(&mut self) {
        let status = self.job.status.clone().unwrap_or_default();
        let limit = self.spec.backoff_limit.unwrap_or(6);
        if let Some(c) = condition(Some(&status), SUCCESS_MET).filter(|c| c.status == "True") {
            self.end = Some(c.clone());
        } else if let Some(c) =
            condition(Some(&status), FAILURE_TARGET).filter(|c| c.status == "True")
        {
            let (r, m) = (
                c.reason.clone().unwrap_or_default(),
                c.message.clone().unwrap_or_default(),
            );
            self.end = Some(new_condition(FAILED, "True", &r, &m));
        } else if let Some(m) = self
            .pods
            .iter()
            .filter(|p| self.has_failed(p))
            .find_map(|p| judge(&self.spec, p).2)
        {
            self.fail("PodFailurePolicy", &m);
        } else if self.failed > limit || self.restarted_too_often(limit) {
            self.fail(
                "BackoffLimitExceeded",
                "Job has reached the specified backoff limit",
            );
        } else if let (Some(d), Some(start), false) = (
            self.spec.active_deadline_seconds,
            &status.start_time,
            self.suspended(),
        ) {
            let left = Duration::from_secs(d.max(0) as u64).saturating_sub(since(start));
            if left.is_zero() {
                self.fail(
                    "DeadlineExceeded",
                    "Job was active longer than specified deadline",
                );
            } else {
                self.q.add_after(self.job.key(), left);
            }
        }
        if !self.indexed() {
            return;
        }
        let all = self.completions();
        self.done_before = read_indexes(status.completed_indexes.as_ref(), all);
        self.done = self.done_before.clone();
        let good = self
            .pods
            .iter()
            .filter(|p| is_held(p) && phase(p) == "Succeeded");
        let good: Vec<i32> = good.filter_map(|p| self.index_in(p)).collect();
        self.done.extend(good);
        self.succeeded = self.done.len() as i32;
        if let Some(per_index) = self.limit_for_index() {
            let mut lost = read_indexes(status.failed_indexes.as_ref(), all);
            for p in self
                .pods
                .iter()
                .filter(|p| is_held(p) && self.has_failed(p))
            {
                let (counts, action, _) = judge(&self.spec, p);
                let over = counts && note_number(p, INDEX_FAILURES).unwrap_or(0) >= per_index;
                if action == Some("FailIndex") || over {
                    lost.extend(self.index_in(p));
                }
            }
            if self.end.is_none() {
                let n = lost.len() as i32;
                if self.spec.max_failed_indexes.is_some_and(|m| n > m) {
                    self.fail(
                        "MaxFailedIndexesExceeded",
                        "Job has exceeded the specified maximal number of failed indexes",
                    );
                } else if n > 0 && n + self.done.len() as i32 >= all {
                    self.fail("FailedIndexes", "Job has failed indexes");
                }
            }
            self.keep_last_failures(&lost);
            self.lost = Some(lost);
        }
        if self.end.is_none() {
            if let Some(i) = self.met_success_policy() {
                let m = format!("Matched rules at index {i}");
                self.end = Some(new_condition(SUCCESS_MET, "True", "SuccessPolicy", &m));
            }
        }
    }

    /// Containers that are started again in their pod count too.
    fn restarted_too_often(&self, limit: i32) -> bool {
        let t = self.spec.template.spec.as_ref();
        if t.and_then(|s| s.restart_policy.as_deref()) != Some("OnFailure") {
            return false;
        }
        let live = self
            .pods
            .iter()
            .filter(|p| matches!(phase(p), "Running" | "Pending"));
        let n: i32 = live
            .filter_map(|p| p.status.as_ref())
            .flat_map(|s| {
                s.container_statuses
                    .iter()
                    .flatten()
                    .chain(s.init_container_statuses.iter().flatten())
            })
            .map(|c| c.restart_count)
            .sum();
        if limit == 0 { n > 0 } else { n >= limit }
    }

    fn met_success_policy(&self) -> Option<usize> {
        let policy = self.spec.success_policy.as_ref()?;
        if self.done.is_empty() {
            return None;
        }
        policy.rules.iter().position(|r| {
            let Some(s) = &r.succeeded_indexes else {
                return r
                    .succeeded_count
                    .is_some_and(|n| self.done.len() as i32 >= n);
            };
            let (have, want) = count_in(s, self.completions(), &self.done);
            want > 0 && (have == want || r.succeeded_count.is_some_and(|n| have as i32 >= n))
        })
    }

    fn keep_last_failures(&mut self, lost: &BTreeSet<i32>) {
        let busy: HashSet<i32> = self.active.iter().filter_map(|p| index_of(p)).collect();
        let tries = |p: &Pod| {
            note_number(p, INDEX_FAILURES).unwrap_or(0) + note_number(p, INDEX_IGNORED).unwrap_or(0)
        };
        let failed: Vec<_> = self
            .pods
            .iter()
            .filter(|p| is_held(p) && self.has_failed(p))
            .cloned()
            .collect();
        for p in &failed {
            let Some(i) = self.index_in(p) else { continue };
            if self.done.contains(&i) || lost.contains(&i) || busy.contains(&i) {
                continue;
            }
            let newer = self
                .kept
                .get(&i)
                .is_none_or(|k| tries(k) <= tries(p) && ended_at(k).0 <= ended_at(p).0);
            if newer {
                self.kept.insert(i, p.clone());
            }
        }
    }

    async fn delete(&mut self, pods: Vec<Arc<Pod>>, free: bool) -> (i32, Option<Error>) {
        let me = &*self;
        let each = futures::future::join_all(pods.iter().map(|p| async move {
            if free && is_held(p) {
                drop_finalizer(me.ctx, p).await?;
            }
            me.ctx.delete_pod(&me.job, p, FROM).await
        }))
        .await;
        let mut failed = None;
        let mut n = 0;
        for (p, r) in pods.iter().zip(each) {
            match r {
                Ok(()) => {
                    n += 1;
                    self.ready -= i32::from(is_ready(p));
                    self.active.retain(|a| a.uid() != p.uid());
                }
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        self.terminating += n;
        (n, failed)
    }

    /// Creates and deletes pods, or ends the Job.
    async fn act(&mut self) -> Option<Error> {
        let before = self.active.len() as i32;
        let mut active = before;
        let mut failed = None;
        if self.end.is_some() {
            let (n, e) = self.delete(self.active.clone(), false).await;
            active -= n;
            failed = e;
            if n != before {
                self.end = None;
            }
        } else {
            let managed = self.job.metadata.deletion_timestamp.is_none();
            if managed {
                (active, failed) = self.manage().await;
            }
            let over = match self.spec.completions {
                None => self.succeeded > 0 && active == 0,
                Some(n) => self.succeeded >= n && active == 0,
            };
            if over {
                let m = "Reached expected number of succeeded pods";
                self.end = Some(new_condition(SUCCESS_MET, "True", "CompletionsReached", m));
            } else if managed {
                self.note_suspension();
            }
        }
        let (ready, terminating) = (self.ready, self.terminating);
        let s = self.status();
        s.active = (active != 0).then_some(active);
        s.ready = Some(ready);
        s.terminating = Some(terminating);
        failed
    }

    fn note_suspension(&mut self) {
        let held = self.suspended();
        let c = if held {
            new_condition(SUSPENDED, "True", "JobSuspended", "Job suspended")
        } else {
            new_condition(SUSPENDED, "False", "JobResumed", "Job resumed")
        };
        let m = c.message.clone().unwrap_or_default();
        if !set_condition(self.status(), c) {
            return;
        }
        self.status().start_time = if held { None } else { Some(now()) };
        let reason = if held { "Suspended" } else { "Resumed" };
        self.ctx
            .events
            .named(FROM)
            .normal(reference(&self.job), reason, m);
    }

    async fn manage(&mut self) -> (i32, Option<Error>) {
        let active = self.active.len() as i32;
        let parallel = self.spec.parallelism.unwrap_or(1);
        let want = if self.suspended() {
            0
        } else {
            match self.spec.completions {
                None if self.succeeded > 0 => active,
                None => parallel,
                Some(n) => (n - self.succeeded).clamp(0, parallel),
            }
        };
        let mut gone = self.too_many((active - want).max(0) as usize);
        if !gone.is_empty() {
            if !self.suspended() {
                gone.truncate(BURST);
            }
            let (n, e) = self.delete(gone, true).await;
            return (active - n, e);
        }
        let going = if self.waits_for_end() {
            self.terminating
        } else {
            0
        };
        let missing = (want - going - active).max(0) as usize;
        if missing == 0 {
            return (active, None);
        }
        if self.limit_for_index().is_none() {
            let left = pause_left(self.ctx, self.record.0, self.record.1.as_ref());
            if !left.is_zero() {
                self.q.add_after(self.job.key(), left);
                return (active, None);
            }
        }
        let mut n = missing.min(BURST);
        let mut indexes = Vec::new();
        if self.indexed() {
            indexes = self.next_indexes(n);
            if self.limit_for_index().is_some() {
                let left = |i: &i32| match self.kept.get(i) {
                    None => Duration::ZERO,
                    Some(p) => {
                        let tries = note_number(p, INDEX_FAILURES).unwrap_or(0)
                            + note_number(p, INDEX_IGNORED).unwrap_or(0)
                            + 1;
                        pause_left(self.ctx, tries as u32, Some(&ended_at(p)))
                    }
                };
                let next = indexes.iter().map(left).filter(|d| !d.is_zero()).min();
                indexes.retain(|i| left(i).is_zero());
                if let Some(d) = next {
                    self.q.add_after(self.job.key(), d);
                }
            }
            n = indexes.len();
        }
        let me = &*self;
        let (ok, e) = slow_start(n, |i| {
            let pod = me.pod(indexes.get(i).copied());
            async move { me.ctx.create_pod(&me.job, &pod, FROM).await }
        })
        .await;
        let e = e.filter(|e| {
            !e.kube()
                .is_some_and(cave_scheduler::client::is_namespace_terminating)
        });
        (active + ok as i32, e)
    }

    /// The pods that are to go: those with an index that is there twice or not
    /// asked for, and then as many as are over.
    fn too_many(&self, over: usize) -> Vec<Arc<Pod>> {
        let mut gone = Vec::new();
        let mut stay = self.active.clone();
        if self.indexed() {
            let mut seen: BTreeMap<i32, Vec<Arc<Pod>>> = BTreeMap::new();
            for p in &self.active {
                match self.index_in(p) {
                    Some(i) => seen.entry(i).or_default().push(p.clone()),
                    None => gone.push(p.clone()),
                }
            }
            stay.clear();
            for (_, mut twins) in seen {
                sort_for_deletion(&mut twins, |_| 0);
                stay.extend(twins.pop());
                gone.extend(twins);
            }
        }
        if gone.len() < over {
            sort_for_deletion(&mut stay, |_| 0);
            let more = over - gone.len();
            gone.extend(stay.into_iter().take(more));
        }
        gone
    }

    fn next_indexes(&self, n: usize) -> Vec<i32> {
        let mut busy = self.done.clone();
        busy.extend(self.active.iter().filter_map(|p| index_of(p)));
        busy.extend(self.lost.iter().flatten());
        if self.waits_for_end() {
            let going = self.pods.iter().filter(|p| is_going(p) && !has_ended(p));
            busy.extend(going.filter_map(|p| index_of(p)));
        }
        (0..self.completions())
            .filter(|i| !busy.contains(i))
            .take(n)
            .collect()
    }

    fn pod(&self, index: Option<i32>) -> Pod {
        let mut pod = pod_from(&self.job, &self.spec.template);
        let held = pod.metadata.finalizers.get_or_insert_with(Vec::new);
        if !held.iter().any(|f| f == TRACKING) {
            held.push(TRACKING.into());
        }
        let Some(i) = index else { return pod };
        let name = self.job.metadata.name.clone().unwrap_or_default();
        let tail = format!("-{i}-");
        let mut prefix = name.clone();
        prefix.truncate(58 - tail.len());
        pod.metadata.generate_name = Some(prefix + &tail);
        let notes = pod.metadata.annotations.get_or_insert_with(BTreeMap::new);
        notes.insert(INDEX.into(), i.to_string());
        if self.limit_for_index().is_some() {
            let (mut fails, mut ignored) = (0, 0);
            if let Some(p) = self.kept.get(&i) {
                let counts = judge(&self.spec, p).0;
                fails = note_number(p, INDEX_FAILURES).unwrap_or(0) + i32::from(counts);
                ignored = note_number(p, INDEX_IGNORED).unwrap_or(0) + i32::from(!counts);
            }
            notes.insert(INDEX_FAILURES.into(), fails.to_string());
            if ignored > 0 {
                notes.insert(INDEX_IGNORED.into(), ignored.to_string());
            }
        }
        let labels = pod.metadata.labels.get_or_insert_with(BTreeMap::new);
        labels.insert(INDEX.into(), i.to_string());
        let spec = pod.spec.get_or_insert_with(Default::default);
        spec.hostname = Some(format!("{name}-{i}"));
        let tell = |c: &mut Container| {
            let env = c.env.get_or_insert_with(Vec::new);
            if env.iter().any(|e| e.name == INDEX_ENV) {
                return;
            }
            env.push(EnvVar {
                name: INDEX_ENV.into(),
                value: None,
                value_from: Some(EnvVarSource {
                    field_ref: Some(ObjectFieldSelector {
                        field_path: format!("metadata.labels['{INDEX}']"),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            });
        };
        spec.init_containers.iter_mut().flatten().for_each(tell);
        spec.containers.iter_mut().for_each(tell);
        pod
    }

    // ── Counting ──

    async fn save(&mut self) -> Result {
        self.job = self.ctx.replace_status(&self.ctx.s.jobs, &self.job).await?;
        Ok(())
    }

    /// Turns uids whose pods are not held any more into numbers.
    fn settle(&mut self, held: &HashSet<String>) {
        let s = self.status();
        let u = s
            .uncounted_terminated_pods
            .get_or_insert_with(Default::default);
        let settle = |list: &mut Option<Vec<String>>| {
            let before = list.as_ref().map_or(0, Vec::len);
            if let Some(l) = list {
                l.retain(|uid| held.contains(uid));
            }
            let now = list.as_ref().map_or(0, Vec::len);
            if now == 0 {
                *list = None;
            }
            (before - now) as i32
        };
        let (good, bad) = (settle(&mut u.succeeded), settle(&mut u.failed));
        let add = |n: &mut Option<i32>, m: i32| {
            if m > 0 {
                *n = Some(n.unwrap_or(0) + m);
            }
        };
        add(&mut s.succeeded, good);
        add(&mut s.failed, bad);
    }

    async fn write(&mut self, records: &Records) -> Result {
        let mut held: HashSet<String> = self
            .pods
            .iter()
            .filter(|p| is_held(p))
            .map(|p| p.uid().to_string())
            .collect();
        self.settle(&held);
        let success = |c: &Option<JobCondition>| c.as_ref().is_some_and(|c| c.type_ == SUCCESS_MET);
        let mut free = Vec::new();
        let (mut good, mut bad, mut new_done) = (Vec::new(), Vec::new(), BTreeSet::new());
        let known = {
            let u = self
                .status()
                .uncounted_terminated_pods
                .clone()
                .unwrap_or_default();
            u.succeeded.map_or(0, |l| l.len()) + u.failed.map_or(0, |l| l.len())
        };
        let mut more = false;
        for p in self.pods.iter().filter(|p| is_held(p)) {
            let fails = self.has_failed(p);
            let over = self.job.metadata.deletion_timestamp.is_some() || self.end.is_some();
            let waits = self
                .index_in(p)
                .and_then(|i| self.kept.get(&i))
                .is_some_and(|k| k.uid() == p.uid());
            if !(over || phase(p) == "Succeeded" || (fails && !waits)) {
                continue;
            }
            free.push(p.clone());
            let uid = p.uid().to_string();
            let counts_index = !self.indexed() || self.index_in(p).is_some();
            if phase(p) == "Succeeded" && !self.uncounted.1.contains(&uid) {
                if self.indexed() {
                    new_done.extend(self.index_in(p).filter(|i| !self.done_before.contains(i)));
                } else if !self.uncounted.0.contains(&uid) {
                    good.push(uid);
                }
            } else if (fails || (self.end.is_some() && !success(&self.end)))
                && !self.uncounted.1.contains(&uid)
                && counts_index
                && judge(&self.spec, p).0
            {
                bad.push(uid);
            }
            if known + new_done.len() + good.len() + bad.len() >= BURST {
                more = true;
                break;
            }
        }
        if self.indexed() {
            self.done.extend(&new_done);
            let text = write_indexes(&self.done);
            let lost = self.lost.as_ref().map(write_indexes);
            let n = self.done.len() as i32;
            let s = self.status();
            s.succeeded = (n != 0).then_some(n);
            s.completed_indexes = (!text.is_empty()).then_some(text);
            s.failed_indexes = lost;
        }
        {
            let u: &mut UncountedTerminatedPods = self
                .status()
                .uncounted_terminated_pods
                .get_or_insert_with(Default::default);
            if !good.is_empty() {
                u.succeeded.get_or_insert_with(Vec::new).extend(good);
            }
            if !bad.is_empty() {
                u.failed.get_or_insert_with(Vec::new).extend(bad);
            }
        }
        // First it is written why the Job ends, then that it has ended.
        let mut last = None;
        if let Some(c) = self.end.take() {
            let (r, m) = (
                c.reason.clone().unwrap_or_default(),
                c.message.clone().unwrap_or_default(),
            );
            last = Some(match c.type_.as_str() {
                FAILURE_TARGET => new_condition(FAILED, "True", &r, &m),
                SUCCESS_MET => new_condition(COMPLETE, "True", &r, &m),
                _ => c.clone(),
            });
            if c.type_ != FAILED && !is_true(self.job.status.as_ref(), &c.type_) {
                set_condition(self.status(), c);
            }
        }
        let was = self
            .ctx
            .s
            .jobs
            .get(&self.job.key())
            .and_then(|j| j.status.clone());
        if self.differs(was.as_ref()) {
            self.save().await?;
        }
        records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.job.uid().to_string(), self.record.clone());

        let ctx = self.ctx;
        let went = futures::future::join_all(
            free.iter()
                .map(|p| async move { (p, drop_finalizer(ctx, p).await) }),
        )
        .await;
        let mut failed = None;
        for (p, r) in went {
            match r {
                Ok(_) => {
                    held.remove(p.uid());
                }
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        self.settle(&held);
        let ends = last.filter(|_| {
            let u = self
                .job
                .status
                .as_ref()
                .and_then(|s| s.uncounted_terminated_pods.clone());
            let open = u.is_some_and(|u| u.succeeded.is_some() || u.failed.is_some());
            !more && failed.is_none() && !open && self.terminating == 0
        });
        if let Some(c) = &ends {
            let at = c.last_transition_time.clone();
            set_condition(self.status(), c.clone());
            if c.type_ == COMPLETE {
                self.status().completion_time = at;
            }
        }
        let was = self
            .ctx
            .s
            .jobs
            .get(&self.job.key())
            .and_then(|j| j.status.clone());
        if self.differs(was.as_ref()) {
            self.save().await?;
        }
        if let Some(c) = ends {
            let ev = self.ctx.events.named(FROM);
            if c.type_ == COMPLETE {
                ev.normal(reference(&self.job), "Completed", "Job completed");
            } else {
                let r = c.reason.unwrap_or_default();
                ev.warning(reference(&self.job), &r, c.message.unwrap_or_default());
            }
        } else if more {
            self.q.add(self.job.key());
        }
        failed.map_or(Ok(()), Err)
    }

    fn differs(&self, was: Option<&JobStatus>) -> bool {
        let plain = |s: &JobStatus| {
            let mut s = s.clone();
            let empty = UncountedTerminatedPods::default();
            s.uncounted_terminated_pods.get_or_insert(empty);
            s
        };
        was.map(plain) != self.job.status.as_ref().map(plain)
    }
}

// ── Time to live ──

/// Deletes Jobs some time after they have finished.
pub fn start_ttl(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s.jobs.on_change(move |d| {
        let j = d.object();
        if is_finished(j)
            && j.spec
                .as_ref()
                .is_some_and(|s| s.ttl_seconds_after_finished.is_some())
        {
            to.add(key(&**j));
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("ttl", 2, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { expire(&c, &k, &q).await }
    })
    .boxed()
}

/// What is left of the time to live. `None`: it has none.
fn left(j: &Job) -> Option<Duration> {
    let ttl = j.spec.as_ref()?.ttl_seconds_after_finished?.max(0) as u64;
    let ended = [COMPLETE, FAILED]
        .iter()
        .filter_map(|k| condition(j.status.as_ref(), k).filter(|c| c.status == "True"))
        .find_map(|c| c.last_transition_time.as_ref())?;
    Some(Duration::from_secs(ttl).saturating_sub(since(ended)))
}

async fn expire(ctx: &Ctx, k: &str, q: &WorkQueue<String>) -> Result {
    let Some(j) = ctx.s.jobs.get(k) else {
        return Ok(());
    };
    if j.metadata.deletion_timestamp.is_some() {
        return Ok(());
    }
    match left(&j) {
        None => return Ok(()),
        Some(d) if !d.is_zero() => {
            q.add_after(k.to_string(), d);
            return Ok(());
        }
        _ => {}
    }
    // The time may have been extended a moment ago.
    let (ns, name) = cave_scheduler::client::informer::split_key(k);
    let Some(live) = ctx.api::<Job>(ns).get_opt(name).await? else {
        return Ok(());
    };
    if live.uid() != j.uid() || !left(&live).is_some_and(|d| d.is_zero()) {
        ctx.s.jobs.wrote(live);
        q.add(k.to_string());
        return Ok(());
    }
    ctx.delete(&ctx.s.jobs, &live, Some(PropagationPolicy::Foreground))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_are_written_short() {
        let set: BTreeSet<i32> = [0, 2, 3, 5, 6, 7, 9].into();
        let text = write_indexes(&set);
        assert_eq!(text, "0,2,3,5-7,9");
        assert_eq!(read_indexes(Some(&text), 100), set);
        assert_eq!(read_indexes(Some(&"1-5".to_string()), 3), [1, 2].into());

        // Ranges are not written out.
        let all = 2_000_000_000;
        assert_eq!(
            count_in("0-1999999999", all, &set),
            (set.len(), 2_000_000_000)
        );
        assert_eq!(count_in("0,2-4,9", 4, &[0, 1, 3, 4].into()), (2, 3));
        assert_eq!(write_indexes(&BTreeSet::new()), "");
    }
}
