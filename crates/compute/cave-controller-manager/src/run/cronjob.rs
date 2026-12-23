// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CronJobs: a Job at every time of a schedule (`pkg/controller/cronjob`).

use super::common::*;
use super::job::{is_finished, outcome};
use super::schedule::{Schedule, zone};
use super::{Ctx, Work, key};
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Object, split_key};
use cave_scheduler::client::queue::WorkQueue;
use cave_scheduler::client::{is_already_exists, is_namespace_terminating, now};
use futures::FutureExt;
use k8s_openapi::api::batch::v1::{CronJob, CronJobSpec, CronJobStatus, Job};
use k8s_openapi::api::core::v1::ObjectReference;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use k8s_openapi::jiff::Timestamp;
use k8s_openapi::jiff::tz::TimeZone;
use kube::api::PropagationPolicy;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const FROM: &str = "cronjob-controller";
const SCHEDULED: &str = "batch.kubernetes.io/cronjob-scheduled-timestamp";
/// A little later than the time itself, so that it has surely come.
const DELTA: Duration = Duration::from_millis(100);

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let q: Arc<WorkQueue<String>> = Arc::default();
    let to = q.clone();
    ctx.s
        .cron_jobs
        .on_change(move |d| to.add(key(&**d.object())));
    let to = q.clone();
    ctx.s.jobs.on_change(move |d| {
        if let Some(k) = owner_key::<CronJob>(&d.object().metadata) {
            to.add(k);
        }
    });
    let (c, stop, again) = (ctx.clone(), ctx.stop.clone(), q.clone());
    q.work("cronjob", 5, stop, move |k| {
        let (c, q) = (c.clone(), again.clone());
        async move { sync(&c, &k, &q).await }
    })
    .boxed()
}

/// The last time that has passed without a start, the time from which the next
/// one is looked for, and whether more than a hundred were missed.
fn missed(
    c: &CronJob,
    spec: &CronJobSpec,
    s: &Schedule,
    tz: &TimeZone,
    now: Timestamp,
    deadline: bool,
) -> (Option<Timestamp>, Timestamp, bool) {
    let created = c.metadata.creation_timestamp.as_ref().map_or(now, |t| t.0);
    let last = c
        .status
        .as_ref()
        .and_then(|s| s.last_schedule_time.as_ref())
        .map(|t| t.0);
    let mut from = last.unwrap_or(created);
    if let (Some(d), true) = (spec.starting_deadline_seconds, deadline) {
        let earliest = Timestamp::from_second(now.as_second().saturating_sub(d)).unwrap_or(from);
        from = from.max(earliest);
    }
    let Some(t1) = s.next(from, tz).filter(|t| *t <= now) else {
        return (None, from, false);
    };
    let Some(t2) = s.next(t1, tz).filter(|t| *t <= now) else {
        return (Some(t1), from, false);
    };
    // Close to now without walking through years of minutes.
    let step = (t2.as_second() - t1.as_second()).max(1);
    let n = (now.as_second() - t1.as_second()) / step + 1;
    let near = t1.as_second() + (n - 2).max(0) * step;
    let mut t = Timestamp::from_second(near).unwrap_or(t1);
    let mut recent = None;
    while let Some(next) = s.next(t, tz).filter(|t| *t <= now) {
        recent = Some(next);
        t = next;
    }
    // Between the times can be long gaps, and now can be in one. Then the last
    // time is looked for in steps back that double.
    let mut back = step;
    while recent.is_none() {
        let from = now.as_second().saturating_sub(back);
        if from <= t1.as_second() {
            recent = Some(t2);
            t = t2;
        } else {
            t = Timestamp::from_second(from).unwrap_or(t1);
        }
        while let Some(next) = s.next(t, tz).filter(|t| *t <= now) {
            recent = Some(next);
            t = next;
        }
        back = back.saturating_mul(2);
    }
    (recent, now, n > 100)
}

fn active(c: &mut CronJob) -> &mut Vec<ObjectReference> {
    c.status
        .get_or_insert_with(Default::default)
        .active
        .get_or_insert_with(Vec::new)
}

async fn sync(ctx: &Ctx, k: &str, q: &WorkQueue<String>) -> Result {
    let Some(cron) = ctx.s.cron_jobs.get(k) else {
        return Ok(());
    };
    let mut c = (*cron).clone();
    let jobs: Vec<Arc<Job>> = ctx.s.jobs.owned_by(cron.uid());
    clean(ctx, &mut c, &jobs).await;
    let r = run(ctx, &mut c, &jobs, q).await;
    if active(&mut c).is_empty() {
        if let Some(s) = &mut c.status {
            s.active = None;
        }
    }
    let status = |c: &CronJob| -> CronJobStatus { c.status.clone().unwrap_or_default() };
    if status(&c) != status(&cron) {
        ctx.replace_status(&ctx.s.cron_jobs, &c).await?;
    }
    r
}

async fn run(ctx: &Ctx, c: &mut CronJob, jobs: &[Arc<Job>], q: &WorkQueue<String>) -> Result {
    let ev = ctx.events.named(FROM);
    let spec = c.spec.clone();
    for j in jobs {
        let listed = active(c).iter().any(|r| r.uid == j.metadata.uid);
        let name = j.metadata.name.as_deref().unwrap_or("");
        match outcome(j) {
            None if !listed => {
                // Created by this program before it could note it.
                active(c).push(reference(&**j));
            }
            None => {}
            Some(good) => {
                if listed {
                    active(c).retain(|r| r.uid != j.metadata.uid);
                    let how = if good { "Complete" } else { "Failed" };
                    let m = format!("Saw completed job: {name}, condition: {how}");
                    ev.normal(reference(c), "SawCompletedJob", m);
                }
                let done = j.status.as_ref().and_then(|s| s.completion_time.clone());
                if let (true, Some(t)) = (good, done) {
                    let s = c.status.get_or_insert_with(Default::default);
                    if s.last_successful_time.as_ref().is_none_or(|l| l.0 < t.0) {
                        s.last_successful_time = Some(t);
                    }
                }
            }
        }
    }
    for r in active(c).clone() {
        if jobs.iter().any(|j| j.metadata.uid == r.uid) {
            continue;
        }
        let (ns, name) = (
            r.namespace.as_deref().unwrap_or(""),
            r.name.as_deref().unwrap_or(""),
        );
        if ctx
            .api::<Job>(ns)
            .get_opt(name)
            .await?
            .is_none_or(|j| j.metadata.uid != r.uid)
        {
            ev.normal(
                reference(c),
                "MissingJob",
                format!("Active job went missing: {name}"),
            );
            active(c).retain(|a| a.uid != r.uid);
        }
    }
    if c.metadata.deletion_timestamp.is_some() || spec.suspend == Some(true) {
        return Ok(());
    }
    let name = spec.time_zone.clone().unwrap_or_default();
    let Some(tz) = zone(&name) else {
        ev.warning(
            reference(c),
            "UnknownTimeZone",
            format!("invalid timeZone: \"{name}\""),
        );
        return Ok(());
    };
    let schedule = match Schedule::parse(&spec.schedule) {
        Ok(s) => s,
        Err(e) => {
            let m = format!("unparseable schedule: \"{}\" : {e}", spec.schedule);
            ev.warning(reference(c), "UnparseableSchedule", m);
            return Ok(());
        }
    };
    let time = Timestamp::now();
    let again = |c: &CronJob| {
        let (recent, from, _) = missed(c, &spec, &schedule, &tz, time, false);
        if let Some(next) = schedule.next(recent.unwrap_or(from), &tz) {
            let ms = (next.as_millisecond() - time.as_millisecond()).max(0) as u64;
            q.add_after(c.key(), Duration::from_millis(ms) + DELTA);
        }
    };
    let (due, _, many) = missed(c, &spec, &schedule, &tz, time, true);
    let Some(due) = due else {
        again(c);
        return Ok(());
    };
    if many {
        ev.warning(
            reference(c),
            "TooManyMissedTimes",
            "too many missed start times. Set or decrease .spec.startingDeadlineSeconds or check clock skew",
        );
    }
    if spec
        .starting_deadline_seconds
        .is_some_and(|d| due.as_second() + d < time.as_second())
    {
        ev.warning(
            reference(c),
            "MissSchedule",
            format!("Missed scheduled time to start a job: {due}"),
        );
        again(c);
        return Ok(());
    }
    let job = job_for(c, &spec, due, &tz);
    let name = job.metadata.name.clone();
    let last = c
        .status
        .as_ref()
        .and_then(|s| s.last_schedule_time.as_ref())
        .map(|t| t.0);
    if active(c).iter().any(|r| r.name == name) || last == Some(due) {
        again(c);
        return Ok(());
    }
    match spec.concurrency_policy.as_deref() {
        Some("Forbid") if !active(c).is_empty() => {
            ev.normal(
                reference(c),
                "JobAlreadyActive",
                "Not starting job because prior execution is running and concurrency policy is Forbid",
            );
            again(c);
            return Ok(());
        }
        Some("Replace") => {
            for r in active(c).clone() {
                if let Some(j) = jobs.iter().find(|j| j.metadata.uid == r.uid) {
                    if !delete(ctx, c, j).await {
                        return Err(Error::Other("the running job could not be replaced".into()));
                    }
                }
            }
        }
        _ => {}
    }
    let new = match ctx.create(&ctx.s.jobs, &job).await {
        Ok(j) => {
            let name = j.metadata.name.as_deref().unwrap_or("");
            ev.normal(
                reference(c),
                "SuccessfulCreate",
                format!("Created job {name}"),
            );
            j
        }
        Err(e) if is_already_exists(&e) => {
            let (ns, name) = (c.metadata.namespace.clone(), name.unwrap_or_default());
            let live = ctx
                .api::<Job>(ns.as_deref().unwrap_or(""))
                .get(&name)
                .await?;
            if controller_of(&live.metadata).map(|o| &o.uid) != c.metadata.uid.as_ref() {
                // Somebody else's Job has this name; there is none for this time.
                again(c);
                return Ok(());
            }
            ctx.s.jobs.wrote(live.clone());
            live
        }
        Err(e) => {
            if !is_namespace_terminating(&e) {
                let m = format!("Error creating job: {}", message(&e));
                ev.warning(reference(c), "FailedCreate", m);
            }
            return Err(e.into());
        }
    };
    if !is_finished(&new) && !active(c).iter().any(|r| r.uid == new.metadata.uid) {
        active(c).push(reference(&new));
    }
    c.status
        .get_or_insert_with(Default::default)
        .last_schedule_time = Some(Time(due));
    again(c);
    Ok(())
}

/// The Job for one time. Its name is made of the time, so that there is never
/// a second one for it.
fn job_for(c: &CronJob, spec: &CronJobSpec, at: Timestamp, tz: &TimeZone) -> Job {
    let t = spec.job_template.metadata.clone().unwrap_or_default();
    let mut notes: BTreeMap<String, String> = t.annotations.unwrap_or_default();
    let local = at.to_zoned(tz.clone());
    let offset = if local.offset().is_zero() {
        "%Y-%m-%dT%H:%M:%SZ"
    } else {
        "%Y-%m-%dT%H:%M:%S%:z"
    };
    notes.insert(SCHEDULED.into(), local.strftime(offset).to_string());
    let name = c.metadata.name.as_deref().unwrap_or("");
    Job {
        metadata: ObjectMeta {
            name: Some(format!("{name}-{}", at.as_second().div_euclid(60))),
            namespace: c.metadata.namespace.clone(),
            labels: t.labels,
            annotations: Some(notes),
            owner_references: Some(vec![controller_ref(c)]),
            ..Default::default()
        },
        spec: spec.job_template.spec.clone(),
        status: None,
    }
}

async fn delete(ctx: &Ctx, c: &mut CronJob, j: &Job) -> bool {
    let ev = ctx.events.named(FROM);
    let name = split_key(&j.key()).1.to_string();
    match ctx
        .delete(&ctx.s.jobs, j, Some(PropagationPolicy::Background))
        .await
    {
        Ok(_) => {
            active(c).retain(|r| r.uid != j.metadata.uid);
            ev.normal(
                reference(c),
                "SuccessfulDelete",
                format!("Deleted job {name}"),
            );
            true
        }
        Err(e) => {
            ev.warning(
                reference(c),
                "FailedDelete",
                format!("Deleted job: {}", message(&e)),
            );
            false
        }
    }
}

/// Deletes the oldest finished Jobs above the limits of the history.
async fn clean(ctx: &Ctx, c: &mut CronJob, jobs: &[Arc<Job>]) {
    let spec = c.spec.clone();
    for (good, limit) in [
        (true, spec.successful_jobs_history_limit),
        (false, spec.failed_jobs_history_limit),
    ] {
        let Some(limit) = limit else { continue };
        let going = |j: &Job| j.metadata.deletion_timestamp.is_some();
        let mut of: Vec<_> = jobs
            .iter()
            .filter(|j| outcome(j) == Some(good) && !going(j))
            .cloned()
            .collect();
        of.sort_by_key(|j| {
            let start = j.status.as_ref().and_then(|s| s.start_time.as_ref());
            (start.map_or(now().0, |t| t.0), j.metadata.name.clone())
        });
        let over = of.len().saturating_sub(limit.max(0) as usize);
        for j in &of[..over] {
            delete(ctx, c, j).await;
        }
    }
}
