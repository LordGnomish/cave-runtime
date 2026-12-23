// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is known about a pod on this node, and what follows from it.
//!
//! [`decide`] is `computePodActions` of the kubelet
//! (`pkg/kubelet/kuberuntime/kuberuntime_manager.go`): from the pod as it is
//! wanted and the containers as they are to the next step. It does nothing
//! itself and has no clock, so every case can be tried.

use chrono::{DateTime, Duration, Utc};
use k8s_openapi::api::core::v1::{Container, Pod, PodSpec};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;
use uuid::Uuid;

/// The first pause before a container is started again, and the longest.
pub const FIRST_PAUSE: i64 = 10;
pub const LONGEST_PAUSE: i64 = 300;

/// A container that was made for a pod.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    pub id: Uuid,
    /// How many there were before it.
    pub attempt: u32,
    /// The sandbox it is in. One of an earlier sandbox has ended.
    pub sandbox: Uuid,
    pub image: String,
    pub image_id: String,
    pub state: InstanceState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InstanceState {
    Created,
    Running { since: DateTime<Utc> },
    Ended(End),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct End {
    pub exit_code: i32,
    pub signal: Option<i32>,
    /// `Completed`, `Error`, `OOMKilled` and so on.
    pub reason: String,
    pub message: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: DateTime<Utc>,
}

/// Why a container does not run yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub reason: String,
    pub message: String,
}

impl Waiting {
    pub fn new(reason: &str, message: &str) -> Self {
        Self {
            reason: reason.into(),
            message: message.into(),
        }
    }
}

/// A pause that doubles, as `client-go/util/flowcontrol/backoff.go` does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub seconds: i64,
    /// When it was used for the last time.
    pub used_at: DateTime<Utc>,
}

impl Pause {
    /// The pause after `before`. One that was not needed for ten minutes is
    /// forgotten.
    pub fn next(before: Option<Self>, now: DateTime<Utc>) -> Self {
        let before = before.filter(|b| now - b.used_at <= Duration::seconds(2 * LONGEST_PAUSE));
        Self {
            seconds: before.map_or(FIRST_PAUSE, |b| (b.seconds * 2).min(LONGEST_PAUSE)),
            used_at: now,
        }
    }
}

/// What is known about one container of the pod.
#[derive(Debug, Clone, Default)]
pub struct ContainerState {
    /// The last one and the one before it.
    pub instances: Vec<Instance>,
    /// Somebody is starting it: pulling, making, waiting for its hook.
    pub starting: bool,
    pub waiting: Option<Waiting>,
    /// Not before this time, which was so many seconds away.
    pub retry_at: Option<DateTime<Utc>>,
    pub retry_pause: i64,
    pub crash: Option<Pause>,
    pub pull: Option<Pause>,
    /// Its startup probe has succeeded, or it has none.
    pub started: bool,
    pub ready: bool,
}

impl ContainerState {
    pub fn current(&self) -> Option<&Instance> {
        self.instances.last()
    }

    pub fn end(&self) -> Option<&End> {
        match &self.current()?.state {
            InstanceState::Ended(end) => Some(end),
            _ => None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.current()
            .is_some_and(|i| matches!(i.state, InstanceState::Running { .. }))
    }

    /// The number of the next container.
    pub fn next_attempt(&self) -> u32 {
        self.current().map_or(0, |i| i.attempt + 1)
    }

    /// A new container takes the place of the last one. Returns the ones
    /// nobody needs any more.
    pub fn push(&mut self, instance: Instance) -> Vec<Instance> {
        self.instances.push(instance);
        let old = self.instances.len().saturating_sub(2);
        self.instances.drain(..old).collect()
    }

    /// Try again after `seconds`.
    pub fn retry_after(&mut self, seconds: i64, now: DateTime<Utc>) {
        self.retry_at = Some(now + Duration::seconds(seconds));
        self.retry_pause = seconds;
    }

    /// See [`PodState::put_right`].
    fn put_right(&mut self, now: DateTime<Utc>) {
        for instance in &mut self.instances {
            if let InstanceState::Ended(end) = &mut instance.state {
                end.finished_at = end.finished_at.min(now);
            }
        }
        for pause in [&mut self.crash, &mut self.pull].into_iter().flatten() {
            pause.used_at = pause.used_at.min(now);
        }
        let latest = now + Duration::seconds(self.retry_pause);
        self.retry_at = self.retry_at.map(|at| at.min(latest));
    }

    /// It is about to be started: the next pause is longer.
    pub fn note_start(&mut self, now: DateTime<Utc>) {
        if self.end().is_some() {
            self.crash = Some(Pause::next(self.crash, now));
        }
        self.waiting = None;
        self.retry_at = None;
    }

    /// The time before which it is not started again after its end.
    fn pause(&self) -> Option<(DateTime<Utc>, i64)> {
        let (end, pause) = (self.end()?, self.crash?);
        if end.finished_at - pause.used_at > Duration::seconds(2 * LONGEST_PAUSE) {
            return None;
        }
        let until = end.finished_at + Duration::seconds(pause.seconds);
        Some((until, pause.seconds))
    }
}

/// The pod was ended by somebody else than its containers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodEnd {
    pub reason: String,
    pub message: String,
}

impl PodEnd {
    pub fn new(reason: &str, message: &str) -> Self {
        Self {
            reason: reason.into(),
            message: message.into(),
        }
    }
}

/// What is known about a pod.
#[derive(Debug, Clone, Default)]
pub struct PodState {
    /// The sandbox containers can be started in.
    pub sandbox: Option<Uuid>,
    pub ips: Vec<IpAddr>,
    /// When this node took the pod.
    pub started_at: Option<DateTime<Utc>>,
    pub containers: BTreeMap<String, ContainerState>,
    pub end: Option<PodEnd>,
    /// Somebody deleted the pod.
    pub deleted: bool,
    /// Its object says that it has failed or succeeded.
    pub over: bool,
    /// All containers are done, and the sandbox was given back.
    pub released: bool,
}

impl PodState {
    pub fn container(&mut self, name: &str) -> &mut ContainerState {
        self.containers.entry(name.into()).or_default()
    }

    pub fn get(&self, name: &str) -> Option<&ContainerState> {
        self.containers.get(name)
    }

    /// Nothing is started any more.
    pub fn is_ending(&self) -> bool {
        self.end.is_some() || self.deleted || self.over
    }

    /// The clock was set back if something that has happened is still to
    /// come. It happened just now then, so that no pause is longer than it
    /// was to be.
    pub fn put_right(&mut self, now: DateTime<Utc>) {
        self.started_at = self.started_at.map(|at| at.min(now));
        for container in self.containers.values_mut() {
            container.put_right(now);
        }
    }

    /// Somebody is making a container of it.
    pub fn any_starting(&self) -> bool {
        self.containers.values().any(|c| c.starting)
    }

    pub fn any_running(&self) -> bool {
        self.containers.values().any(ContainerState::is_running)
    }

    /// The container of the sandbox there is now.
    pub fn in_sandbox(&self, name: &str) -> Option<&Instance> {
        let current = self.get(name)?.current()?;
        (Some(current.sandbox) == self.sandbox).then_some(current)
    }
}

/// The next step for a pod.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decision {
    /// The container to start now.
    pub start: Option<String>,
    /// All containers are done for good, and this is the phase of the pod.
    /// Sidecars may still run.
    pub finished: Option<&'static str>,
    /// When to look again if nothing happens before.
    pub wake: Option<DateTime<Utc>>,
}

pub fn is_sidecar(container: &Container) -> bool {
    container.restart_policy.as_deref() == Some("Always")
}

pub fn init_containers(spec: &PodSpec) -> impl Iterator<Item = &Container> {
    spec.init_containers.iter().flatten()
}

/// Whether a container that ended with `code` is started again.
pub fn is_restarted(spec: &PodSpec, container: &Container, code: i32) -> bool {
    for rule in container.restart_policy_rules.iter().flatten() {
        let Some(codes) = &rule.exit_codes else {
            continue;
        };
        let named = codes.values.iter().flatten().any(|value| *value == code);
        if rule.action == "Restart" && named == (codes.operator == "In") {
            return true;
        }
    }
    let policy = container.restart_policy.as_ref();
    match policy.or(spec.restart_policy.as_ref()).map(String::as_str) {
        Some("Never") => false,
        Some("OnFailure") => code != 0,
        _ => true,
    }
}

/// The same for an init container, for which success is the end.
fn init_is_restarted(spec: &PodSpec, container: &Container, code: i32) -> bool {
    is_sidecar(container) || (code != 0 && is_restarted(spec, container, code))
}

/// Whether the pod is past its init containers. Once a container of the pod
/// was made in this sandbox, it stays that way.
pub fn is_initialized(spec: &PodSpec, state: &PodState) -> bool {
    spec.containers
        .iter()
        .any(|c| state.in_sandbox(&c.name).is_some())
        || incomplete_init_containers(spec, state).is_empty()
}

/// The init containers the others wait for.
pub fn incomplete_init_containers(spec: &PodSpec, state: &PodState) -> Vec<String> {
    let done = |container: &Container| match state.in_sandbox(&container.name) {
        None => false,
        Some(_) if is_sidecar(container) => state.get(&container.name).is_some_and(|c| c.started),
        Some(Instance { state, .. }) => {
            matches!(state, InstanceState::Ended(end) if end.exit_code == 0)
        }
    };
    init_containers(spec)
        .filter(|container| !done(container))
        .map(|container| container.name.clone())
        .collect()
}

/// When the pod has had its time (`activeDeadlineSeconds`).
pub fn deadline(pod: &Pod, state: &PodState) -> Option<DateTime<Utc>> {
    let seconds = pod.spec.as_ref()?.active_deadline_seconds?;
    state
        .started_at?
        .checked_add_signed(Duration::try_seconds(seconds)?)
}

/// The next step for `pod`.
pub fn decide(pod: &Pod, state: &PodState, now: DateTime<Utc>) -> Decision {
    let mut next = Decision::default();
    let Some(spec) = pod.spec.as_ref() else {
        return next;
    };
    if state.is_ending() {
        return next;
    }
    let mut candidates: Vec<&Container> = Vec::new();
    let initialized = is_initialized(spec, state);
    for container in init_containers(spec) {
        let instance = state.in_sandbox(&container.name);
        let ended = match instance.map(|i| &i.state) {
            None => {
                if !initialized || is_sidecar(container) {
                    candidates.push(container);
                }
                if initialized {
                    continue;
                }
                break;
            }
            Some(InstanceState::Ended(end)) => Some(end),
            Some(_) => None,
        };
        if is_sidecar(container) {
            if ended.is_some() {
                candidates.push(container);
            }
            if initialized || state.get(&container.name).is_some_and(|c| c.started) {
                continue;
            }
            break;
        }
        if initialized {
            continue;
        }
        match ended {
            Some(end) if end.exit_code == 0 => continue,
            Some(end) if init_is_restarted(spec, container, end.exit_code) => {
                candidates.push(container);
            }
            Some(_) => next.finished = Some("Failed"),
            None => {}
        }
        break;
    }
    if initialized {
        let mut codes = Vec::new();
        for container in &spec.containers {
            match state.in_sandbox(&container.name).map(|i| &i.state) {
                None => candidates.push(container),
                Some(InstanceState::Ended(end)) => {
                    match is_restarted(spec, container, end.exit_code) {
                        true => candidates.push(container),
                        false => codes.push(end.exit_code),
                    }
                }
                Some(_) => {}
            }
        }
        if codes.len() == spec.containers.len() {
            next.finished = Some(match codes.iter().all(|code| *code == 0) {
                true => "Succeeded",
                false => "Failed",
            });
        }
    }
    if next.finished.is_some() || state.sandbox.is_none() || state.released {
        return next;
    }
    let busy = state.any_starting();
    for container in candidates {
        let known = state.get(&container.name);
        let times = known.map(|known| [known.pause().map(|(until, _)| until), known.retry_at]);
        let until = times.into_iter().flatten().flatten().max();
        match until.filter(|until| *until > now) {
            Some(until) => next.wake = Some(next.wake.map_or(until, |w| w.min(until))),
            None if busy || next.start.is_some() => {}
            None => next.start = Some(container.name.clone()),
        }
    }
    next
}

/// Why a container that ended does not run again yet, if it will.
pub(super) fn crash_loop(
    pod: &Pod,
    container: &Container,
    known: &ContainerState,
    now: DateTime<Utc>,
) -> Option<Waiting> {
    let (until, seconds) = known.pause()?;
    if until <= now {
        return None;
    }
    let pause = match seconds {
        ..60 => format!("{seconds}s"),
        _ => format!("{}m{}s", seconds / 60, seconds % 60),
    };
    let meta = &pod.metadata;
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    Some(Waiting {
        reason: "CrashLoopBackOff".into(),
        message: format!(
            "back-off {pause} restarting failed container={} pod={}_{}({})",
            container.name,
            text(&meta.name),
            text(&meta.namespace),
            text(&meta.uid)
        ),
    })
}

/// Whether `container` runs again after it ended with `code`.
pub(super) fn runs_again(
    spec: &PodSpec,
    state: &PodState,
    container: &Container,
    code: i32,
) -> bool {
    let is_init = init_containers(spec).any(|c| c.name == container.name);
    !state.is_ending()
        && match is_init {
            true => init_is_restarted(spec, container, code),
            false => is_restarted(spec, container, code),
        }
}
