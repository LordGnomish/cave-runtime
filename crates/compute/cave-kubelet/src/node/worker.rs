// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The worker of a pod: one task that knows everything about it and decides
//! alone. What takes time is done by others (`steps.rs`), who tell it what
//! came of it, so it always hears of a deletion, of an end and of a probe.
//!
//! At any time there is at most one of: making the sandbox, starting a
//! container. So the containers of a pod start one after the other, and
//! nothing is started twice.

use super::logs::{self, Wanted};
use super::pods::{self, Shared};
use super::probing::Target;
use super::record::Record;
use super::runtime::{labels, LookError, Sandbox, Seen, SeenPhase};
use super::state::{
    crash_loop, deadline, decide, init_containers, is_sidecar, runs_again, End, Instance,
    InstanceState, Pause, PodEnd, PodState, Waiting,
};
use super::status::{self, About};
use super::steps::{self, find, probe_spec, Site, Start, Stop};
use super::writer::Writer;
use super::{record, request};
use crate::probe::{ProbeKind, ProbeOutcome, ProbeResult, ProbeSpec, ProbeWorkerState};
use chrono::{DateTime, Duration, Utc};
use k8s_openapi::api::core::v1::{Container, Pod, Probe};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// How often the sizes of volumes are looked at.
const HOUSEKEEPING: Duration = Duration::seconds(10);
/// So many sandboxes of a pod can wait to be given back before it gets another.
const MOST_LEFTOVER: usize = 3;
/// The longest pause before a sandbox or a configuration is tried again.
const LONGEST_RETRY: i64 = 60;
/// The most of a last word that is shown, and of a log that stands in for it.
const MAX_MESSAGE: usize = 4096;
const MAX_LOG_MESSAGE: usize = 2048;
const MAX_LOG_LINES: u64 = 80;

/// What a worker hears.
pub enum Message {
    /// The pod as it is wanted now.
    Pod(Box<Pod>),
    /// The object is gone from the apiserver.
    Gone(Option<i64>),
    SetUp(Result<(Sandbox, Vec<IpAddr>), ()>),
    Step(String, Step),
    Ended(Seen),
    /// The container is not there any more, and nobody saw its end.
    Vanished(Uuid),
    Probed {
        name: String,
        id: Uuid,
        kind: ProbeKind,
        result: ProbeResult,
        text: String,
    },
    AllStopped,
    GivenBack,
    /// Nothing can be started in this sandbox any more.
    SandboxLost(Option<Uuid>),
    /// One that is not used could not be given back.
    SandboxStays(Uuid),
    SandboxReleased(Uuid),
    /// The pod has to go, and why.
    Evict(String),
}

/// What came of the start of a container.
#[derive(Debug)]
pub enum Step {
    /// The reason and a sentence.
    NoImage(&'static str, String),
    BadConfig(String),
    NotCreated(String),
    /// The program of the container cannot be started.
    NoProgram(String),
    Created(Instance),
    NotStarted(Uuid, String),
    Started(Uuid, DateTime<Utc>),
    HookFailed(Uuid, String),
    /// It runs, and its hook is done.
    Complete(Uuid),
    /// Nothing more comes of this start.
    Over,
}

impl Step {
    /// The event for a step that failed.
    pub fn event(&self) -> Option<(&'static str, String)> {
        match self {
            Self::NoImage(_, why) => Some(("Failed", why.clone())),
            Self::BadConfig(why)
            | Self::NotCreated(why)
            | Self::NoProgram(why)
            | Self::NotStarted(_, why) => Some(("Failed", format!("Error: {why}"))),
            Self::HookFailed(_, why) => {
                let why = format!("PostStartHook failed: {why}");
                Some(("FailedPostStartHook", why))
            }
            _ => None,
        }
    }
}

/// How far the end of a pod is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// Containers are asked to stop.
    Stopping,
    Stopped,
    GivingBack,
    /// Nothing but dead containers is left.
    Done,
}

struct Watched {
    spec: ProbeSpec,
    state: ProbeWorkerState,
    task: JoinHandle<()>,
}

/// Work of which there is one at a time at most.
#[derive(Default)]
struct OneAtATime(Option<AbortHandle>);

impl OneAtATime {
    /// Begin it if the last one is done. Returns whether that is so.
    fn begin(&mut self, begin: impl FnOnce() -> AbortHandle) -> bool {
        let is_free = self.0.as_ref().is_none_or(AbortHandle::is_finished);
        if is_free {
            self.0 = Some(begin());
        }
        is_free
    }
}

pub struct Worker {
    site: Site,
    inbox: mpsc::UnboundedReceiver<Message>,
    writer: Writer,
    state: PodState,
    sandbox: Option<Sandbox>,
    /// Making the sandbox or starting a container goes on.
    busy: Option<CancellationToken>,
    set_up_after: Option<DateTime<Utc>>,
    set_up_pause: i64,
    ending: Option<Ending>,
    /// By when the containers have to be gone.
    until: Option<watch::Sender<Instant>>,
    /// The object of the pod is gone or marked for deletion.
    delete: bool,
    /// The object is gone.
    gone: bool,
    /// The dead containers are given back as well.
    gives_all: bool,
    probes: BTreeMap<(Uuid, ProbeKind), Watched>,
    /// Containers that are being stopped while the pod goes on.
    stopping: BTreeMap<Uuid, JoinHandle<()>>,
    /// Containers that were to be removed. Whether they are is made sure of
    /// at the end.
    old: Vec<Uuid>,
    /// Sandboxes that are being given back while the pod goes on.
    leftover: Vec<Uuid>,
    /// Everything else that was started for the pod.
    helpers: tokio::task::JoinSet<()>,
    /// What was written down last.
    written: Vec<u8>,
    refresh_at: DateTime<Utc>,
    refreshing: OneAtATime,
    look_at: DateTime<Utc>,
    looking: OneAtATime,
    /// The pod was over before this kubelet knew it, so there is nothing to
    /// say about it.
    silent: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        for watched in self.probes.values() {
            watched.task.abort();
        }
        for task in self.stopping.values() {
            task.abort();
        }
    }
}

/// What was found of a pod when the kubelet was started.
#[derive(Default)]
pub struct Found {
    pub record: Option<Record>,
    pub containers: Vec<Seen>,
    pub sandboxes: Vec<Sandbox>,
}

impl Worker {
    pub fn new(
        shared: Arc<Shared>,
        pod: Pod,
        messages: mpsc::UnboundedSender<Message>,
        inbox: mpsc::UnboundedReceiver<Message>,
    ) -> Self {
        let now = shared.parts.clock.now();
        let writer = Writer::new(shared.parts.cluster.clone(), &pod);
        let sync = Duration::from_std(shared.parts.config.sync_period).unwrap_or_default();
        Self {
            site: Site {
                uid: pod.metadata.uid.clone().unwrap_or_default(),
                pod: Arc::new(pod),
                shared,
                messages,
            },
            inbox,
            writer,
            state: PodState::default(),
            sandbox: None,
            busy: None,
            set_up_after: None,
            set_up_pause: 0,
            ending: None,
            until: None,
            delete: false,
            gone: false,
            gives_all: false,
            probes: BTreeMap::new(),
            stopping: BTreeMap::new(),
            old: Vec::new(),
            leftover: Vec::new(),
            helpers: Default::default(),
            written: Vec::new(),
            refresh_at: now + sync,
            refreshing: OneAtATime::default(),
            look_at: now + HOUSEKEEPING,
            looking: OneAtATime::default(),
            silent: false,
        }
    }

    fn now(&self) -> DateTime<Utc> {
        self.site.shared.parts.clock.now()
    }

    /// The life of the pod from here to its end. Returns when nothing of it
    /// is left.
    pub async fn run(mut self, found: Found, refused: Option<PodEnd>) {
        self.take_over(found).await;
        self.state.started_at.get_or_insert(self.now());
        if self.state.end.is_none() {
            self.state.end = refused;
        }
        self.note_deletion();
        loop {
            self.act();
            self.write_down();
            self.speak();
            if self.ending == Some(Ending::Done) && self.delete {
                break;
            }
            let wake = self.wake();
            tokio::select! {
                message = self.inbox.recv() => match message {
                    Some(message) => self.hear(message),
                    None => return,
                },
                () = self.site.shared.parts.clock.until(wake) => {}
                Some(_) = self.helpers.join_next() => {}
            }
        }
        while !self.gone {
            tokio::select! {
                () = self.writer.finish() => break,
                message = self.inbox.recv() => match message {
                    Some(Message::Gone(_)) => self.gone = true,
                    Some(_) => {}
                    None => return,
                },
            }
        }
        self.forget().await;
    }

    /// The last of the pod: its logs and what was written down about it.
    async fn forget(&mut self) {
        let parts = &self.site.shared.parts;
        let logs = request::log_folder(&parts.config, &self.site.pod);
        loop {
            let logs = logs.clone();
            let done = tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(logs) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            });
            let done = done.await.unwrap_or_else(|e| Err(e.to_string()));
            let done = match done {
                Ok(()) => self.site.shared.volumes.remove(&self.site.uid).await,
                failed => failed,
            };
            let Err(why) = done else { return };
            tracing::warn!(pod = %self.site.uid, "its folders are still there: {why}");
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }

    // ── taking over ─────────────────────────────────────────────────────────

    /// Go on where an earlier kubelet was.
    async fn take_over(&mut self, found: Found) {
        let was_done = found.record.as_ref().is_some_and(|record| record.done);
        if let Some(record) = &found.record {
            self.state = record.state();
        }
        let status = self.site.pod.status.as_ref();
        let phase = status.and_then(|status| status.phase.as_deref());
        self.state.over = was_done || matches!(phase, Some("Failed" | "Succeeded"));
        if self.state.over {
            self.silent = self
                .state
                .containers
                .values()
                .all(|c| c.instances.is_empty())
                && self.state.end.is_none();
            self.ending = Some(Ending::Stopped);
        }
        let mut found_containers = found.containers;
        let known: BTreeSet<Uuid> = found_containers.iter().map(|seen| seen.id).collect();
        found_containers.sort_by_key(attempt_of);
        for seen in found_containers {
            self.take_container(seen).await;
        }
        let sandbox = self.state.sandbox;
        for one in found.sandboxes {
            if Some(one.id) == sandbox && one.ready {
                self.sandbox = Some(one);
            } else if self.ending.is_none() {
                self.end_those_in(one.id).await;
                self.release(one.id).await;
            } else {
                self.leftover.push(one.id);
            }
        }
        if self.sandbox.is_none() && self.ending.is_none() {
            if let Some(id) = sandbox {
                // It went with a restart of the computer, but the network
                // may still have an address for it.
                self.release(id).await;
            }
            self.state.sandbox = None;
            self.state.ips.clear();
        }
        // The engine has forgotten those that do not run any more.
        for container in self.state.containers.values_mut() {
            for instance in &mut container.instances {
                if !matches!(instance.state, InstanceState::Ended(_))
                    && !known.contains(&instance.id)
                {
                    let since = match instance.state {
                        InstanceState::Running { since } => Some(since),
                        _ => None,
                    };
                    let now = self.site.shared.parts.clock.now();
                    instance.state = InstanceState::Ended(unknown_end(since, now, None));
                }
            }
        }
        if self.state.any_running() {
            // Whatever was said about the pod, it has to end first.
            self.ending = None;
        }
        self.trust_the_last_status();
        let running: Vec<(String, Uuid, DateTime<Utc>)> = self.running();
        for (name, id, since) in running {
            self.await_end(id);
            self.begin_probes(&name, id, since);
        }
    }

    /// What still runs in a sandbox that is lost does not run beside what is
    /// started in the next one.
    async fn end_those_in(&mut self, sandbox: Uuid) {
        let runtime = self.site.shared.parts.runtime.clone();
        for (name, id, _) in self.running() {
            let current = self.state.get(&name).and_then(|c| c.current());
            if current.is_none_or(|instance| instance.sandbox != sandbox) {
                continue;
            }
            if let Err(why) = runtime.stop(id, steps::LEAST_GRACE).await {
                tracing::warn!(container = %name, "in a sandbox that is lost: {why}");
            }
            match runtime.state(id).await {
                Ok(seen) if matches!(seen.phase, SeenPhase::Ended { .. }) => {
                    self.note_end(&name, &seen);
                }
                _ => {}
            }
        }
    }

    async fn release(&mut self, sandbox: Uuid) {
        if steps::release_sandbox(&self.site, sandbox).await.is_err() {
            self.release_in_the_end(sandbox);
        }
    }

    /// Give a sandbox back that is not used any more, however long it takes.
    fn release_in_the_end(&mut self, sandbox: Uuid) {
        self.leftover.push(sandbox);
        self.helpers
            .spawn(steps::release_in_the_end(self.site.clone(), sandbox));
    }

    async fn take_container(&mut self, seen: Seen) {
        let site = self.site.clone();
        let name = seen
            .labels
            .get(labels::CONTAINER)
            .cloned()
            .unwrap_or_default();
        let container = self.state.container(&name);
        let place = container.instances.iter().position(|i| i.id == seen.id);
        if seen.phase == SeenPhase::Created {
            // It was not started yet, or nobody wrote it down. Another one
            // with the same number takes its place, and its files.
            container.instances.retain(|i| i.id != seen.id);
            if let Err(why) = site.shared.parts.runtime.remove(seen.id).await {
                tracing::warn!(container = %name, "one that never ran stays: {why}");
            }
            return;
        }
        let instance = Instance {
            id: seen.id,
            attempt: attempt_of(&seen),
            sandbox: seen.sandbox.unwrap_or_default(),
            image: seen.image.clone(),
            image_id: seen
                .labels
                .get(labels::IMAGE_ID)
                .cloned()
                .unwrap_or_default(),
            state: InstanceState::Created,
        };
        match place {
            Some(place) if matches!(container.instances[place].state, InstanceState::Ended(_)) => {
                return;
            }
            Some(_) => {}
            None if container
                .current()
                .is_some_and(|c| c.attempt >= instance.attempt) =>
            {
                // Older than what is known: it was to be removed.
                let attempt = instance.attempt;
                let done = match container.instances.iter().any(|i| i.attempt == attempt) {
                    // The files are those of the other one.
                    true => site.shared.parts.runtime.remove(seen.id).await,
                    false => steps::remove_container(&site, &name, attempt, seen.id).await,
                };
                if let Err(why) = done {
                    tracing::warn!(container = %name, "an old one stays: {why}");
                }
                return;
            }
            None => {
                let old = container.push(instance);
                self.remove(&name, old);
            }
        }
        match seen.phase {
            SeenPhase::Running { since } => {
                self.set_state(&name, seen.id, InstanceState::Running { since });
            }
            _ => self.note_end(&name, &seen),
        }
    }

    /// A container that runs was ready if it was before.
    fn trust_the_last_status(&mut self) {
        let status = self.site.pod.status.clone().unwrap_or_default();
        let init = status.init_container_statuses.unwrap_or_default();
        let all = init
            .into_iter()
            .chain(status.container_statuses.unwrap_or_default());
        for told in all {
            let container = self.state.container(&told.name);
            let id = container
                .current()
                .map(|i| format!("{}{}", status::ID_PREFIX, i.id));
            if container.is_running() && told.container_id == id {
                container.started = told.started == Some(true);
                container.ready = told.ready;
            }
        }
        // An address the apiserver has not heard of yet is no reason either.
        for (name, container) in &mut self.state.containers {
            let spec = find(&self.site.pod, name);
            if container.is_running() && spec.is_some_and(|spec| spec.startup_probe.is_none()) {
                container.started = true;
                container.ready |= spec.is_some_and(|spec| spec.readiness_probe.is_none());
            }
        }
    }

    // ── hearing ─────────────────────────────────────────────────────────────

    fn hear(&mut self, message: Message) {
        match message {
            Message::Pod(pod) => {
                let mut pod = *pod;
                if let Some(problem) = pods::invalid(&pod) {
                    // Whether it is to go and what others say still counts.
                    let why = &problem.message;
                    tracing::error!(pod = %self.site.uid, "a change is left out: {why}");
                    pod.spec = self.site.pod.spec.clone();
                }
                let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
                self.state.over |= matches!(phase, Some("Failed" | "Succeeded"));
                self.site.pod = Arc::new(pod);
                self.note_deletion();
                self.writer.look_again();
                // Labels can be mounted.
                self.refresh_at = self.refresh_at.min(self.now() + Duration::seconds(1));
                self.look_for_new_images();
            }
            Message::Gone(grace) => {
                let pod = Arc::make_mut(&mut self.site.pod);
                if grace.is_some() {
                    pod.metadata.deletion_grace_period_seconds = grace;
                }
                self.delete = true;
                // There is nobody any more to say something about, and the
                // apiserver would not even say that.
                self.gone = true;
                self.writer.stop();
                self.begin_deletion();
            }
            Message::SetUp(done) => {
                self.busy = None;
                match done {
                    Ok((sandbox, ips)) => {
                        self.state.sandbox = Some(sandbox.id);
                        self.state.ips = ips;
                        self.sandbox = Some(sandbox);
                        self.set_up_pause = 0;
                    }
                    Err(()) => {
                        self.set_up_pause = (self.set_up_pause * 2).clamp(1, LONGEST_RETRY);
                        let pause = Duration::seconds(self.set_up_pause);
                        self.set_up_after = Some(self.now() + pause);
                    }
                }
            }
            Message::Step(name, step) => self.hear_step(&name, step),
            Message::Ended(seen) => {
                if let Some(name) = seen.labels.get(labels::CONTAINER).cloned() {
                    self.note_end(&name, &seen);
                }
            }
            Message::Vanished(id) => self.note_loss(id),
            Message::Probed {
                name,
                id,
                kind,
                result,
                text,
            } => self.hear_probe(&name, id, kind, result, text),
            Message::AllStopped => {
                if self.ending == Some(Ending::Stopping) {
                    self.ending = Some(Ending::Stopped);
                }
            }
            Message::SandboxLost(id) => {
                if self.ending.is_some() || self.state.sandbox != id {
                    return;
                }
                if let Some(sandbox) = self.sandbox.take() {
                    self.release_in_the_end(sandbox.id);
                }
                self.state.sandbox = None;
                self.state.ips.clear();
            }
            Message::SandboxStays(id) => self.release_in_the_end(id),
            Message::SandboxReleased(id) => self.leftover.retain(|one| *one != id),
            Message::GivenBack => {
                // Its containers have to go too if it was deleted meanwhile.
                self.ending = Some(match self.delete && !self.gives_all {
                    true => Ending::Stopped,
                    false => Ending::Done,
                });
                self.state.released = true;
                self.sandbox = None;
                self.site.shared.release(&self.site.uid);
            }
            Message::Evict(why) => {
                if self.ending.is_none() && self.state.end.is_none() {
                    self.state.end = Some(PodEnd::new("Evicted", &why));
                    self.warn("Evicted", why);
                }
            }
        }
    }

    fn hear_step(&mut self, name: &str, step: Step) {
        let now = self.now();
        let sandbox = self.state.sandbox.unwrap_or_default();
        let pod = self.site.pod.clone();
        let container = self.state.container(name);
        // What did not work is tried again after a pause that grows.
        let mut try_later = |reason: &str, why: String, is_pull: bool| {
            let pause = if is_pull {
                &mut container.pull
            } else {
                &mut container.crash
            };
            let next = Pause::next(*pause, now);
            *pause = Some(next);
            container.waiting = Some(Waiting::new(reason, &why));
            container.retry_after(next.seconds, now);
        };
        match step {
            Step::NoImage(reason, why) => try_later(reason, why, true),
            Step::NotCreated(why) => try_later("CreateContainerError", why, false),
            Step::BadConfig(why) => {
                container.waiting = Some(Waiting::new("CreateContainerConfigError", &why));
                container.retry_after(10, now);
            }
            Step::NoProgram(why) => {
                let spec = find(&pod, name);
                let image = spec.and_then(|c| c.image.clone()).unwrap_or_default();
                let old = container.push(Instance {
                    id: Uuid::new_v4(),
                    attempt: container.next_attempt(),
                    sandbox,
                    image,
                    image_id: String::new(),
                    state: InstanceState::Ended(End {
                        exit_code: 128,
                        signal: None,
                        reason: "StartError".into(),
                        message: Some(why),
                        started_at: None,
                        finished_at: now,
                    }),
                });
                self.remove(name, old);
                self.after_end(name);
            }
            Step::Created(instance) => {
                container.pull = None;
                let old = container.push(instance);
                self.remove(name, old);
            }
            Step::NotStarted(id, why) => {
                let end = End {
                    exit_code: 128,
                    signal: None,
                    reason: "StartError".into(),
                    message: Some(why),
                    started_at: None,
                    finished_at: now,
                };
                self.set_state(name, id, InstanceState::Ended(end));
                // It waits to be started, and nobody will.
                self.old.push(id);
                let site = self.site.clone();
                self.helpers.spawn(async move {
                    let runtime = &site.shared.parts.runtime;
                    runtime.remove(id).await.ok();
                });
                self.after_end(name);
            }
            Step::Started(id, since) => {
                self.set_state(name, id, InstanceState::Running { since });
                self.await_end(id);
            }
            Step::HookFailed(id, _) => {
                self.stop_one(name, id, None, "FailedPostStartHook".into());
            }
            Step::Complete(id) => {
                let current = container.current().filter(|i| i.id == id);
                if let Some(InstanceState::Running { since }) = current.map(|i| i.state.clone()) {
                    self.begin_probes(name, id, since);
                }
            }
            Step::Over => {
                container.starting = false;
                self.busy = None;
            }
        }
    }

    fn set_state(&mut self, name: &str, id: Uuid, state: InstanceState) {
        let container = self.state.container(name);
        if let Some(instance) = container.instances.iter_mut().find(|i| i.id == id) {
            // An end is the last that happens.
            if !matches!(instance.state, InstanceState::Ended(_)) {
                instance.state = state;
            }
        }
    }

    // ── ends ────────────────────────────────────────────────────────────────

    /// The container `seen` has ended.
    fn note_end(&mut self, name: &str, seen: &Seen) {
        let now = self.now();
        let container = self.state.container(name);
        let Some(instance) = container.instances.iter().find(|i| i.id == seen.id) else {
            return;
        };
        let since = match instance.state {
            InstanceState::Running { since } => Some(since),
            InstanceState::Created => None,
            InstanceState::Ended(_) => return,
        };
        let is_current = container.current().map(|i| i.id) == Some(seen.id);
        let attempt = instance.attempt;
        let end = match seen.phase {
            SeenPhase::Ended {
                exit_code: Some(exit_code),
                signal,
                oom_killed,
                started_at,
                finished_at,
            } => End {
                exit_code,
                signal,
                reason: match (oom_killed, exit_code) {
                    (true, _) => "OOMKilled",
                    (false, 0) => "Completed",
                    _ => "Error",
                }
                .into(),
                message: self.last_words(name, attempt, exit_code),
                started_at: started_at.or(since),
                finished_at: finished_at.unwrap_or(now),
            },
            _ => unknown_end(since, now, seen.message.clone()),
        };
        self.set_state(name, seen.id, InstanceState::Ended(end));
        self.end_probes(seen.id);
        self.stopping.remove(&seen.id);
        if self.shares_processes() {
            let (site, id, sandbox) = (self.site.clone(), seen.id, self.state.sandbox);
            self.helpers.spawn(async move {
                let runtime = &site.shared.parts.runtime;
                if let Err(why) = runtime.end_leftovers(id).await {
                    tracing::warn!("what a container left goes on: {why}");
                }
                // If the first process of their namespace ended, all did.
                let all = runtime.sandboxes().await.unwrap_or_default();
                if all.iter().any(|one| Some(one.id) == sandbox && !one.ready) {
                    site.say(Message::SandboxLost(sandbox));
                }
            });
        }
        if is_current {
            self.after_end(name);
        }
    }

    /// A container that ran is not there any more. How it ended nobody knows.
    fn note_loss(&mut self, id: Uuid) {
        let now = self.now();
        let lost = self.running().into_iter().find(|(_, one, _)| *one == id);
        let Some((name, _, since)) = lost else {
            return;
        };
        let end = unknown_end(Some(since), now, None);
        self.set_state(&name, id, InstanceState::Ended(end));
        self.end_probes(id);
        self.stopping.remove(&id);
        self.after_end(&name);
    }

    fn after_end(&mut self, name: &str) {
        let now = self.now();
        let container = self.state.container(name);
        container.started = false;
        container.ready = false;
        let pod = self.site.pod.clone();
        let (Some(spec), Some(container)) = (pod.spec.as_ref(), find(&pod, name)) else {
            return;
        };
        let Some(known) = self.state.get(name) else {
            return;
        };
        let code = known.end().map(|end| end.exit_code).unwrap_or(0);
        if !runs_again(spec, &self.state, container, code) {
            return;
        }
        if crash_loop(&pod, container, known, now).is_some() {
            let meta = &pod.metadata;
            let text = |value: &Option<String>| value.clone().unwrap_or_default();
            let (pod, namespace, uid) = (text(&meta.name), text(&meta.namespace), text(&meta.uid));
            self.warn(
                "BackOff",
                format!(
                    "Back-off restarting failed container {name} in pod {pod}_{namespace}({uid})"
                ),
            );
        }
    }

    /// What a container wrote about its end, or the end of its log.
    fn last_words(&self, name: &str, attempt: u32, code: i32) -> Option<String> {
        let config = &self.site.shared.parts.config;
        let file = request::message_file(&self.site.folder(), name, attempt);
        let start = |bytes: Vec<u8>, most: usize| {
            let bytes = &bytes[..bytes.len().min(most)];
            String::from_utf8_lossy(bytes).into_owned()
        };
        let said = read_start(&file, MAX_MESSAGE).unwrap_or_default();
        if !said.is_empty() {
            return Some(start(said, MAX_MESSAGE));
        }
        let container = find(&self.site.pod, name)?;
        let policy = container.termination_message_policy.as_deref();
        if code == 0 || policy != Some("FallbackToLogsOnError") {
            return None;
        }
        let log = request::log_file(config, &self.site.pod, name, attempt);
        let wanted = Wanted {
            tail: Some(MAX_LOG_LINES),
            ..Default::default()
        };
        // Only the end is shown, so only so much is kept.
        let mut text = Vec::new();
        let mut keep = |piece: Vec<u8>| {
            text.extend(piece);
            let old = text.len().saturating_sub(MAX_LOG_MESSAGE);
            text.drain(..old);
            true
        };
        logs::read(&log, &wanted, &|| true, &mut keep).ok()?;
        let text = String::from_utf8_lossy(&text).into_owned();
        let skip = text.len().saturating_sub(MAX_LOG_MESSAGE);
        let skip = (skip..text.len()).find(|at| text.is_char_boundary(*at));
        Some(text[skip.unwrap_or(0)..].to_string())
    }

    fn shares_processes(&self) -> bool {
        let spec = self.site.pod.spec.as_ref();
        spec.is_some_and(|spec| {
            spec.share_process_namespace == Some(true) || spec.host_pid == Some(true)
        })
    }

    fn await_end(&mut self, id: Uuid) {
        let site = self.site.clone();
        self.helpers.spawn(async move {
            let runtime = &site.shared.parts.runtime;
            loop {
                match runtime.wait(id).await {
                    Ok(seen) => return site.say(Message::Ended(seen)),
                    Err(LookError::NotFound(_)) => return site.say(Message::Vanished(id)),
                    Err(LookError::Other(why)) => {
                        tracing::warn!(container = %id, "cannot be waited for: {why}");
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        });
    }

    /// Containers nobody needs any more go, and what they wrote.
    fn remove(&mut self, name: &str, old: Vec<Instance>) {
        for instance in old {
            self.old.push(instance.id);
            let (site, name) = (self.site.clone(), name.to_string());
            self.helpers.spawn(async move {
                let Instance { id, attempt, .. } = instance;
                if let Err(why) = steps::remove_container(&site, &name, attempt, id).await {
                    tracing::warn!(container = %instance.id, "stays: {why}");
                }
            });
        }
    }

    // ── probes ──────────────────────────────────────────────────────────────

    fn target(&self) -> Target {
        let sandbox = self.sandbox.as_ref();
        sandbox.map_or_else(Target::default, |sandbox| {
            self.site.target(sandbox, &self.state.ips)
        })
    }

    /// A container runs: ask it how it is, first of all whether it has
    /// started.
    fn begin_probes(&mut self, name: &str, id: Uuid, since: DateTime<Utc>) {
        let pod = self.site.pod.clone();
        let Some(container) = find(&pod, name) else {
            return;
        };
        let has_started = self.state.get(name).is_some_and(|c| c.started);
        if let Some(probe) = container.startup_probe.as_ref().filter(|_| !has_started) {
            self.begin_probe(container, id, since, ProbeKind::Startup, probe);
            return;
        }
        let known = self.state.container(name);
        known.started = true;
        known.ready |= container.readiness_probe.is_none();
        if let Some(probe) = &container.liveness_probe {
            self.begin_probe(container, id, since, ProbeKind::Liveness, probe);
        }
        if let Some(probe) = &container.readiness_probe {
            self.begin_probe(container, id, since, ProbeKind::Readiness, probe);
        }
    }

    fn begin_probe(
        &mut self,
        container: &Container,
        id: Uuid,
        since: DateTime<Utc>,
        kind: ProbeKind,
        probe: &Probe,
    ) {
        let Some(spec) = probe_spec(container, kind, probe) else {
            let why = format!("the probe of {} cannot be made", container.name);
            return self.warn("Unhealthy", why);
        };
        let (site, name) = (self.site.clone(), container.name.clone());
        let work = steps::probe(site, name, id, spec.clone(), self.target(), since);
        let watched = Watched {
            spec,
            state: ProbeWorkerState::new(since),
            task: tokio::spawn(work),
        };
        if let Some(old) = self.probes.insert((id, kind), watched) {
            old.task.abort();
        }
    }

    fn end_probes(&mut self, id: Uuid) {
        self.probes.retain(|(of, _), watched| {
            if *of == id {
                watched.task.abort();
            }
            *of != id
        });
    }

    fn hear_probe(
        &mut self,
        name: &str,
        id: Uuid,
        kind: ProbeKind,
        result: ProbeResult,
        text: String,
    ) {
        let now = self.now();
        let Some(watched) = self.probes.get_mut(&(id, kind)) else {
            return;
        };
        if result == ProbeResult::Unknown {
            // Nobody was asked, so nothing is known about the container
            // (`pkg/kubelet/prober/worker.go`).
            return self.warn("Unhealthy", format!("{kind:?} probe errored: {text}"));
        }
        watched.state.record(&watched.spec, result, now);
        let outcome = watched.state.last_outcome;
        let grace = watched.spec.termination_grace_period_seconds;
        let current = self.state.get(name).and_then(|c| c.current());
        let since = match current.filter(|i| i.id == id).map(|i| &i.state) {
            Some(InstanceState::Running { since }) => *since,
            _ => return,
        };
        if result != ProbeResult::Success {
            let text = text.trim();
            self.warn("Unhealthy", format!("{kind:?} probe failed: {text}"));
        }
        match (kind, outcome) {
            (ProbeKind::Readiness, ProbeOutcome::Unknown) => {}
            (ProbeKind::Readiness, outcome) => {
                self.state.container(name).ready = outcome == ProbeOutcome::Success;
            }
            (ProbeKind::Startup, ProbeOutcome::Success) => {
                self.end_probes(id);
                self.state.container(name).started = true;
                self.begin_probes(name, id, since);
            }
            (ProbeKind::Startup | ProbeKind::Liveness, ProbeOutcome::Failure)
                if self.ending.is_none() =>
            {
                let what = format!("{kind:?}").to_lowercase();
                let why = format!("Container {name} failed {what} probe, will be restarted");
                self.stop_one(name, id, grace, why);
            }
            _ => {}
        }
    }

    // ── stopping ────────────────────────────────────────────────────────────

    fn grace(&self) -> std::time::Duration {
        let spec = self.site.pod.spec.as_ref();
        let deletion = self.site.pod.metadata.deletion_grace_period_seconds;
        let own = spec.and_then(|spec| spec.termination_grace_period_seconds);
        let seconds = deletion.or(own).unwrap_or(30).clamp(0, 1 << 31);
        std::time::Duration::from_secs(seconds as u64)
    }

    /// Stop one container while the pod goes on.
    fn stop_one(&mut self, name: &str, id: Uuid, grace: Option<u32>, why: String) {
        if self.stopping.contains_key(&id) || self.ending.is_some() {
            return;
        }
        // It is asked once and not again until it has ended.
        self.probes.retain(|(of, kind), watched| {
            let stays = *of != id || *kind == ProbeKind::Readiness;
            if !stays {
                watched.task.abort();
            }
            stays
        });
        let grace = grace.map_or(self.grace(), |grace| {
            std::time::Duration::from_secs(grace.into())
        });
        let (_, until) = watch::channel(Instant::now() + grace);
        let (site, target) = (self.site.clone(), self.target());
        let stop = Stop {
            name: name.into(),
            id,
        };
        let work = async move { steps::stop(&site, &stop, &why, until, &target).await };
        self.stopping.insert(id, tokio::spawn(work));
    }

    /// An image can be changed while the pod runs.
    fn look_for_new_images(&mut self) {
        for (name, id, _) in self.running() {
            let wanted = find(&self.site.pod, &name).and_then(|c| c.image.clone());
            let current = self.state.get(&name).and_then(|c| c.current());
            if current.is_some_and(|i| Some(&i.image) != wanted.as_ref()) && wanted.is_some() {
                let why = format!("Container {name} definition changed, will be restarted");
                self.stop_one(&name, id, None, why);
            }
        }
    }

    fn running(&self) -> Vec<(String, Uuid, DateTime<Utc>)> {
        let all = self.state.containers.iter();
        let running = all.filter_map(|(name, c)| match c.current()? {
            Instance {
                id,
                state: InstanceState::Running { since },
                ..
            } => Some((name.clone(), *id, *since)),
            _ => None,
        });
        running.collect()
    }

    fn note_deletion(&mut self) {
        if self.site.pod.metadata.deletion_timestamp.is_some() {
            self.delete = true;
            self.begin_deletion();
        }
    }

    /// The pod is to go. If its end began already it may come sooner now.
    fn begin_deletion(&mut self) {
        self.state.deleted = true;
        let wanted = Instant::now() + self.grace();
        if let Some(until) = &self.until {
            until.send_if_modified(|until| {
                let sooner = wanted < *until;
                *until = wanted.min(*until);
                sooner
            });
        }
        if self.ending == Some(Ending::Done) {
            // Its dead containers go now as well.
            self.ending = Some(Ending::Stopped);
        }
    }

    // ── acting ──────────────────────────────────────────────────────────────

    /// Do what is to be done now, as far as nothing else goes on.
    fn act(&mut self) {
        let now = self.now();
        self.put_right(now);
        let is_late = deadline(&self.site.pod, &self.state).is_some_and(|at| at <= now);
        if is_late && self.ending.is_none() && !self.state.is_ending() {
            let why = "Pod was active on the node longer than the specified deadline";
            self.state.end = Some(PodEnd::new("DeadlineExceeded", why));
            self.warn("DeadlineExceeded", why.into());
        }
        if self.ending.is_none() {
            self.go_on(now);
        }
        if let Some(ending) = self.ending {
            self.go_to_the_end(ending);
        }
    }

    /// The clock may have been set back. Nothing waits longer for that.
    fn put_right(&mut self, now: DateTime<Utc>) {
        self.state.put_right(now);
        let pause = Duration::seconds(self.set_up_pause);
        self.set_up_after = self.set_up_after.map(|at| at.min(now + pause));
        self.refresh_at = self.refresh_at.min(now + self.sync_period());
        self.look_at = self.look_at.min(now + HOUSEKEEPING);
    }

    fn sync_period(&self) -> Duration {
        let period = self.site.shared.parts.config.sync_period;
        Duration::from_std(period).unwrap_or_default()
    }

    fn go_on(&mut self, now: DateTime<Utc>) {
        let decision = decide(&self.site.pod, &self.state, now);
        if self.state.is_ending() || decision.finished.is_some() {
            self.begin_to_end();
            return;
        }
        if self.busy.is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        let Some(sandbox) = self.sandbox.clone() else {
            if self.leftover.len() >= MOST_LEFTOVER {
                // It goes on when one of them is given back.
                self.set_up_after = None;
                return;
            }
            if self.set_up_after.is_none_or(|after| after <= now) {
                self.set_up_after = None;
                self.helpers
                    .spawn(steps::set_up(self.site.clone(), cancel.clone()));
                self.busy = Some(cancel);
            }
            return;
        };
        let Some(name) = decision.start else { return };
        let container = self.state.container(&name);
        container.note_start(now);
        container.starting = true;
        let start = Start {
            attempt: container.next_attempt(),
            last: container.current().map(|instance| instance.id),
            name,
            sandbox,
            ips: self.state.ips.clone(),
        };
        self.helpers
            .spawn(steps::start(self.site.clone(), start, cancel.clone()));
        self.busy = Some(cancel);
    }

    /// Nothing is started any more, and what runs is stopped.
    fn begin_to_end(&mut self) {
        if let Some(busy) = &self.busy {
            // What it is doing now it does to its end, and then says so.
            busy.cancel();
            return;
        }
        for (_, task) in std::mem::take(&mut self.stopping) {
            task.abort();
        }
        self.probes.retain(|(_, kind), watched| {
            let stays = *kind == ProbeKind::Readiness;
            if !stays {
                watched.task.abort();
            }
            stays
        });
        self.ending = Some(Ending::Stopping);
        let running = self.running();
        let spec = self.site.pod.spec.clone().unwrap_or_default();
        let sidecars = init_containers(&spec).filter(|c| is_sidecar(c));
        let sidecars: Vec<&str> = sidecars.map(|c| c.name.as_str()).collect();
        let stop = |(name, id, _): &(String, Uuid, DateTime<Utc>)| Stop {
            name: name.clone(),
            id: *id,
        };
        let is_other = |(name, _, _): &&(String, Uuid, _)| !sidecars.contains(&name.as_str());
        let mut groups = vec![running.iter().filter(is_other).map(stop).collect()];
        // The one that was started last goes first.
        for sidecar in sidecars.iter().rev() {
            let one = running.iter().filter(|(name, _, _)| name == sidecar);
            groups.push(one.map(stop).collect());
        }
        groups.retain(|group: &Vec<Stop>| !group.is_empty());
        let (sender, until) = watch::channel(Instant::now() + self.grace());
        self.until = Some(sender);
        let work = steps::stop_all(self.site.clone(), groups, until, self.target());
        self.helpers.spawn(work);
    }

    fn go_to_the_end(&mut self, ending: Ending) {
        // The end of each container is heard first.
        if ending != Ending::Stopped || self.state.any_running() {
            return;
        }
        self.ending = Some(Ending::GivingBack);
        for watched in std::mem::take(&mut self.probes).into_values() {
            watched.task.abort();
        }
        let all = self.state.containers.values().flat_map(|c| &c.instances);
        let mut containers: Vec<Uuid> = all.map(|instance| instance.id).collect();
        // A pod can live for years, and long ago is long done.
        containers.extend(self.old.iter().rev().take(20));
        self.gives_all = self.delete;
        let mut sandboxes = self.leftover.clone();
        sandboxes.extend(self.state.sandbox);
        let work = steps::give_back(self.site.clone(), sandboxes, containers, self.delete);
        self.helpers.spawn(work);
    }

    /// When there is something to do if nothing is heard before.
    fn wake(&mut self) -> Option<DateTime<Utc>> {
        if self.ending.is_some() {
            return None;
        }
        let now = self.now();
        if self.sandbox.is_some() && self.refresh_at <= now {
            let (site, around) = (self.site.clone(), self.site.surroundings(&self.state.ips));
            let refresh = async move {
                let volumes = &site.shared.volumes;
                if let Err(why) = volumes.refresh(&site.pod, &around).await {
                    site.warning("FailedMount", &why);
                }
            };
            let begun = self.refreshing.begin(|| self.helpers.spawn(refresh));
            self.refresh_at = now
                + match begun {
                    true => self.sync_period(),
                    false => Duration::seconds(1),
                };
        }
        if self.look_at <= now {
            self.look_at = now + HOUSEKEEPING;
            let site = self.site.clone();
            let look = move || {
                if let Some(why) = site.shared.volumes.over_limit(&site.pod) {
                    site.say(Message::Evict(why));
                }
            };
            self.looking.begin(|| self.helpers.spawn_blocking(look));
        }
        // It has done its work once the pod is ending.
        let deadline = deadline(&self.site.pod, &self.state);
        let times = [
            decide(&self.site.pod, &self.state, now).wake,
            deadline.filter(|_| !self.state.is_ending()),
            self.set_up_after,
            self.sandbox.as_ref().map(|_| self.refresh_at),
            self.pull_failed_at().map(|at| at + Duration::seconds(1)),
            Some(self.look_at),
        ];
        times.into_iter().flatten().min()
    }

    /// When a pull failed that is still shown as failed.
    fn pull_failed_at(&self) -> Option<DateTime<Utc>> {
        let failed = self.state.containers.values().filter(|container| {
            let waiting = container.waiting.as_ref();
            waiting.is_some_and(|waiting| waiting.reason == "ErrImagePull")
        });
        failed
            .filter_map(|container| Some(container.pull?.used_at))
            .min()
    }

    // ── telling ─────────────────────────────────────────────────────────────

    fn warn(&self, reason: &'static str, why: String) {
        self.site.warning(reason, &why);
    }

    fn speak(&mut self) {
        if self.silent {
            return;
        }
        let now = self.now();
        // A pull that failed is shown as that for a moment, and then as the
        // pause that follows.
        for container in self.state.containers.values_mut() {
            let Some(waiting) = &mut container.waiting else {
                continue;
            };
            let begin = container.pull.map(|pull| pull.used_at);
            let is_later = begin.is_some_and(|begin| now - begin >= Duration::seconds(1));
            if waiting.reason == "ErrImagePull" && is_later {
                waiting.reason = "ImagePullBackOff".into();
                waiting.message = format!("Back-off pulling image: {}", waiting.message);
            }
        }
        let about = About {
            host_ips: self.site.shared.addresses.get(),
            now,
        };
        let status = status::of_pod(&self.site.pod, &self.state, &about);
        self.site
            .shared
            .show(&self.site.uid, &self.site.pod, &self.state, &status);
        self.writer.say(status);
    }

    fn write_down(&mut self) {
        let done = matches!(self.ending, Some(Ending::GivingBack | Ending::Done));
        let content = Record::of(&self.site.pod, &self.state, done).to_bytes();
        if content == self.written {
            return;
        }
        match record::write(&self.site.folder(), &content) {
            Ok(()) => self.written = content,
            Err(e) => tracing::warn!(pod = %self.site.uid, "nothing is written down: {e}"),
        }
    }
}

fn attempt_of(seen: &Seen) -> u32 {
    let attempt = seen.labels.get(labels::ATTEMPT);
    attempt
        .and_then(|attempt| attempt.parse().ok())
        .unwrap_or(0)
}

/// The end of a container that nobody saw.
fn unknown_end(since: Option<DateTime<Utc>>, now: DateTime<Utc>, message: Option<String>) -> End {
    End {
        exit_code: 137,
        signal: None,
        reason: "ContainerStatusUnknown".into(),
        message: message.or(Some("nobody saw how the container ended".into())),
        started_at: since,
        finished_at: now,
    }
}

fn read_start(file: &std::path::Path, most: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    // The container could have put a link or a pipe there.
    let mut options = std::fs::OpenOptions::new();
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    let file = options.read(true).custom_flags(flags.bits()).open(file)?;
    let mut content = Vec::new();
    file.take(most as u64).read_to_end(&mut content)?;
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn work_that_goes_on_is_not_begun_again() {
        let mut helpers = tokio::task::JoinSet::new();
        let (go, waits) = std::sync::mpsc::channel::<()>();
        let mut one = OneAtATime::default();
        assert!(one.begin(|| helpers.spawn_blocking(move || waits.recv().unwrap_or(()))));
        for _ in 0..3 {
            assert!(!one.begin(|| helpers.spawn(async {})));
        }
        go.send(()).unwrap();
        helpers.join_next().await;
        assert!(one.begin(|| helpers.spawn(async {})));
        assert_eq!(helpers.len(), 1);
    }
}
