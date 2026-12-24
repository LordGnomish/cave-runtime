// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An engine and a network written for the tests: containers that do what
//! the test says, and a list of everything that was asked for.

#![allow(dead_code)]

use async_trait::async_trait;
use cave_cri::auth::AuthScheme;
use cave_cri::models::{ImageConfig, OciImage};
use cave_cri::pod_sandbox::SandboxRequest;
use cave_cri::runtime::ContainerRequest;
use cave_kubelet::node::clock::Clock;
use cave_kubelet::node::compute::Limits;
use cave_kubelet::node::images::{ImageLimits, ImageSource, KnownImage};
use cave_kubelet::node::runtime::{
    labels, CreateError, LookError, NetworkPod, Output, PodNetwork, Runtime, Sandbox, Seen,
    SeenPhase,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Default)]
struct Inner {
    containers: BTreeMap<Uuid, Seen>,
    sandboxes: BTreeMap<Uuid, Sandbox>,
    cgroups: BTreeSet<String>,
    log: Vec<String>,
    /// How the next containers of a name end: after seconds, with a code.
    lives: HashMap<String, Vec<(u64, i32)>>,
    /// What commands return; 0 if nothing is said.
    commands: HashMap<String, i32>,
    /// Containers that do not listen when they are asked to end.
    deaf: BTreeSet<String>,
    no_program: BTreeSet<String>,
    requests: Vec<ContainerRequest>,
    /// How long it takes to make a container.
    slow: Duration,
    /// Nobody can be asked about a container.
    mute: bool,
    /// Commands cannot be run at all.
    no_commands: bool,
    /// Commands that never end.
    endless: BTreeSet<String>,
}

pub struct Fake {
    inner: Mutex<Inner>,
    changed: Notify,
    pub clock: Clock,
}

impl Fake {
    pub fn new(clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::default(),
            changed: Notify::new(),
            clock,
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    fn note(&self, line: String) {
        self.inner().log.push(line);
    }

    /// Everything that was asked for so far, such as `start a`.
    pub fn log(&self) -> Vec<String> {
        self.inner().log.clone()
    }

    pub fn count(&self, line: &str) -> usize {
        self.log().iter().filter(|l| *l == line).count()
    }

    pub fn requests(&self) -> Vec<ContainerRequest> {
        self.inner().requests.clone()
    }

    pub fn lives(&self, name: &str, lives: &[(u64, i32)]) {
        self.inner().lives.insert(name.into(), lives.to_vec());
    }

    pub fn command(&self, command: &str, code: i32) {
        self.inner().commands.insert(command.into(), code);
    }

    pub fn deaf(&self, name: &str) {
        self.inner().deaf.insert(name.into());
    }

    pub fn no_program(&self, name: &str) {
        self.inner().no_program.insert(name.into());
    }

    pub fn slow(&self, time: Duration) {
        self.inner().slow = time;
    }

    pub fn mute(&self, mute: bool) {
        self.inner().mute = mute;
        self.changed.notify_waiters();
    }

    pub fn no_commands(&self, none: bool) {
        self.inner().no_commands = none;
    }

    pub fn endless(&self, command: &str) {
        self.inner().endless.insert(command.into());
    }

    /// The numbers of the containers `name` that are there.
    pub fn attempts(&self, name: &str) -> Vec<u32> {
        let inner = self.inner();
        let all = inner.containers.values();
        let all = all.filter(|seen| seen.labels[labels::CONTAINER] == name);
        let mut all: Vec<u32> = all
            .map(|seen| seen.labels[labels::ATTEMPT].parse().unwrap())
            .collect();
        all.sort();
        all
    }

    /// Somebody takes the running container `name` away.
    pub fn take(&self, name: &str) {
        let mut inner = self.inner();
        inner.containers.retain(|_, seen| {
            seen.labels[labels::CONTAINER] != name
                || !matches!(seen.phase, SeenPhase::Running { .. })
        });
        drop(inner);
        self.changed.notify_waiters();
    }

    /// Containers, sandboxes and cgroups that are there.
    pub fn there(&self) -> (usize, usize, usize) {
        let inner = self.inner();
        let cgroups = inner.cgroups.len();
        (inner.containers.len(), inner.sandboxes.len(), cgroups)
    }

    pub fn running(&self) -> Vec<String> {
        let inner = self.inner();
        let running = |seen: &&Seen| matches!(seen.phase, SeenPhase::Running { .. });
        let names = inner.containers.values().filter(running);
        let mut names: Vec<String> = names.map(|c| c.labels[labels::CONTAINER].clone()).collect();
        names.sort();
        names
    }

    /// The running container `name` ends.
    pub fn end(&self, name: &str, code: i32) {
        let id = {
            let inner = self.inner();
            let found = inner.containers.values().find(|seen| {
                seen.labels[labels::CONTAINER] == name
                    && matches!(seen.phase, SeenPhase::Running { .. })
            });
            found.unwrap_or_else(|| panic!("{name} does not run")).id
        };
        self.end_with(id, code, None);
    }

    fn end_with(&self, id: Uuid, code: i32, signal: Option<i32>) {
        let now = self.clock.now();
        if let Some(seen) = self.inner().containers.get_mut(&id) {
            let SeenPhase::Running { since } = seen.phase else {
                return;
            };
            seen.phase = SeenPhase::Ended {
                exit_code: Some(code),
                signal,
                oom_killed: false,
                started_at: Some(since),
                finished_at: Some(now),
            };
        }
        self.changed.notify_waiters();
    }

    fn look(&self, id: Uuid) -> Result<Seen, LookError> {
        let inner = self.inner();
        if inner.mute {
            return Err(LookError::Other("the engine does not answer".into()));
        }
        let found = inner.containers.get(&id).cloned();
        found.ok_or_else(|| LookError::NotFound("there is no such container".into()))
    }

    /// Wait until somebody ended the container, or removed it.
    async fn end_of(&self, id: Uuid) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let (seen, mute) = {
                let inner = self.inner();
                (inner.containers.get(&id).cloned(), inner.mute)
            };
            if mute || seen.is_none_or(|seen| matches!(seen.phase, SeenPhase::Ended { .. })) {
                return;
            }
            changed.await;
        }
    }

    /// Nothing can be started in the sandboxes any more. What runs goes on.
    pub fn lose_sandboxes(&self) {
        for sandbox in self.inner().sandboxes.values_mut() {
            sandbox.ready = false;
        }
    }

    /// The computer is started again: nothing runs and no sandbox is good.
    pub fn restart_computer(&self) {
        let ids: Vec<Uuid> = self.inner().containers.keys().copied().collect();
        ids.into_iter()
            .for_each(|id| self.end_with(id, 137, Some(9)));
        for sandbox in self.inner().sandboxes.values_mut() {
            sandbox.ready = false;
        }
    }
}

fn name_of(seen: &Seen) -> String {
    seen.labels[labels::CONTAINER].clone()
}

#[async_trait]
impl Runtime for Fake {
    async fn check(&self) -> Result<String, String> {
        Ok("fake://1".into())
    }

    async fn list(&self) -> Result<Vec<Seen>, String> {
        let mut all: Vec<Seen> = self.inner().containers.values().cloned().collect();
        all.sort_by_key(|seen| seen.created_at);
        Ok(all)
    }

    async fn create(&self, request: ContainerRequest, _: &OciImage) -> Result<Uuid, CreateError> {
        let id = Uuid::new_v4();
        let seen = Seen {
            id,
            sandbox: request.sandbox_id,
            labels: request.spec.labels.clone(),
            image: request.spec.image.clone(),
            env: request.spec.env.clone(),
            created_at: self.clock.now(),
            phase: SeenPhase::Created,
            message: None,
        };
        let name = name_of(&seen);
        self.note(format!("create {name}"));
        let slow = self.inner().slow;
        if !slow.is_zero() {
            tokio::time::sleep(slow).await;
        }
        if self.inner().no_program.contains(&name) {
            return Err(CreateError::Program("executable file not found".into()));
        }
        if let Some(log) = &request.log_path {
            // One that was full once.
            std::fs::create_dir_all(log.parent().unwrap()).unwrap();
            std::fs::write(log, "").unwrap();
            std::fs::write(format!("{}.1", log.display()), "").unwrap();
        }
        let mut inner = self.inner();
        inner.requests.push(request);
        inner.containers.insert(id, seen);
        Ok(id)
    }

    async fn start(&self, id: Uuid) -> Result<(), String> {
        let now = self.clock.now();
        let mut inner = self.inner();
        let seen = inner
            .containers
            .get_mut(&id)
            .ok_or("there is no such container")?;
        seen.phase = SeenPhase::Running { since: now };
        let name = name_of(seen);
        inner.log.push(format!("start {name}"));
        Ok(())
    }

    async fn state(&self, id: Uuid) -> Result<Seen, LookError> {
        self.look(id)
    }

    async fn wait(&self, id: Uuid) -> Result<Seen, LookError> {
        self.look(id)?;
        // The first who waits plays the life that was planned.
        let planned = {
            let mut inner = self.inner();
            let name = inner.containers.get(&id).map(name_of).unwrap_or_default();
            let lives = inner.lives.get_mut(&name);
            lives
                .filter(|lives| !lives.is_empty())
                .map(|lives| lives.remove(0))
        };
        if let Some((seconds, code)) = planned {
            let life = tokio::time::sleep(Duration::from_secs(seconds));
            tokio::select! {
                () = life => self.end_with(id, code, None),
                () = self.end_of(id) => {}
            }
        }
        self.end_of(id).await;
        self.look(id)
    }

    async fn stop(&self, id: Uuid, grace: Duration) -> Result<(), String> {
        let name = name_of(&self.look(id).map_err(|e| e.to_string())?);
        self.note(format!("stop {name} {}", grace.as_secs()));
        if self.inner().deaf.contains(&name) {
            tokio::time::sleep(grace).await;
            self.end_with(id, 137, Some(9));
        } else {
            self.end_with(id, 143, Some(15));
        }
        Ok(())
    }

    async fn remove(&self, id: Uuid) -> Result<(), String> {
        let gone = self.inner().containers.remove(&id);
        if let Some(gone) = gone {
            self.note(format!("remove {}", name_of(&gone)));
        }
        self.changed.notify_waiters();
        Ok(())
    }

    async fn exec(&self, _: Uuid, command: &[String]) -> Result<Output, String> {
        let command = command.join(" ");
        self.note(format!("exec {command}"));
        if self.inner().no_commands {
            return Err("there is no room for a new process".into());
        }
        if self.inner().endless.contains(&command) {
            std::future::pending::<()>().await;
        }
        Ok(Output {
            exit_code: self.inner().commands.get(&command).copied().unwrap_or(0),
            text: format!("{command} said so"),
        })
    }

    async fn end_leftovers(&self, _: Uuid) -> Result<(), String> {
        Ok(())
    }

    async fn sandboxes(&self) -> Result<Vec<Sandbox>, String> {
        Ok(self.inner().sandboxes.values().cloned().collect())
    }

    async fn create_sandbox(&self, request: SandboxRequest) -> Result<Sandbox, String> {
        let made = Sandbox {
            id: Uuid::new_v4(),
            ready: true,
            netns: (!request.host_network).then(|| "/run/nowhere".into()),
            namespaces: Default::default(),
            labels: request.labels,
        };
        self.note("sandbox".into());
        self.inner().sandboxes.insert(made.id, made.clone());
        Ok(made)
    }

    async fn remove_sandbox(&self, id: Uuid) -> Result<(), String> {
        if self.inner().sandboxes.remove(&id).is_some() {
            self.note("remove sandbox".into());
        }
        Ok(())
    }

    async fn make_cgroup(&self, path: &str, _: &Limits) -> Result<(), String> {
        self.inner().cgroups.insert(path.into());
        Ok(())
    }

    async fn remove_cgroup(&self, path: &str) -> Result<(), String> {
        let mut inner = self.inner();
        // One that was made has a process already.
        let ended = |seen: &Seen| matches!(seen.phase, SeenPhase::Ended { .. });
        if !inner.containers.values().all(ended) {
            return Err("there are processes in it".into());
        }
        inner.cgroups.remove(path);
        Ok(())
    }

    async fn keep_only(&self, _: &[OciImage]) -> Result<(), String> {
        Ok(())
    }
}

/// Images that are there or not.
#[derive(Default)]
pub struct FakeImages {
    /// Pulls of these fail.
    pub broken: Mutex<BTreeSet<String>>,
    /// Pulls of these never end.
    pub endless: Mutex<BTreeSet<String>>,
    pub pulled: Mutex<Vec<String>>,
    pub credentials: Mutex<Vec<AuthScheme>>,
    /// How many times images were to be removed.
    pub cleaned: Mutex<u32>,
}

pub fn image(name: &str) -> OciImage {
    OciImage {
        reference: name.into(),
        digest: format!("sha256:{}", "1".repeat(64)),
        manifest_digest: Some(format!("sha256:{}", "2".repeat(64))),
        layers: vec![],
        config: ImageConfig::default(),
        size_bytes: 1,
        pulled_at: chrono::Utc::now(),
    }
}

#[async_trait]
impl ImageSource for FakeImages {
    fn find(&self, name: &str) -> Option<OciImage> {
        let pulled = self.pulled.lock().unwrap();
        pulled
            .iter()
            .any(|pulled| pulled == name)
            .then(|| image(name))
    }

    async fn pull(&self, name: &str, credentials: &[AuthScheme]) -> Result<OciImage, String> {
        self.credentials
            .lock()
            .unwrap()
            .extend(credentials.to_vec());
        if self.endless.lock().unwrap().contains(name) {
            std::future::pending::<()>().await;
        }
        if self.broken.lock().unwrap().contains(name) {
            return Err("there is no such image".into());
        }
        self.pulled.lock().unwrap().push(name.into());
        Ok(image(name))
    }

    fn list(&self) -> Vec<KnownImage> {
        vec![]
    }

    fn forget(
        &self,
        _: &BTreeSet<String>,
        _: &ImageLimits,
        _: u64,
        _: chrono::DateTime<chrono::Utc>,
    ) -> std::io::Result<Vec<OciImage>> {
        *self.cleaned.lock().unwrap() += 1;
        Ok(vec![])
    }
}

/// A network that counts.
#[derive(Default)]
pub struct FakeNetwork {
    pub attached: Mutex<Vec<NetworkPod>>,
    /// How many times attaching still fails.
    pub failures: Mutex<u32>,
    /// How many times detaching still fails.
    pub stuck: Mutex<u32>,
}

#[async_trait]
impl PodNetwork for FakeNetwork {
    async fn check(&self) -> Result<(), String> {
        Ok(())
    }

    async fn attach(&self, pod: &NetworkPod, _: &Path) -> Result<Vec<IpAddr>, String> {
        {
            let mut failures = self.failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err("the range is used up".into());
            }
        }
        let mut attached = self.attached.lock().unwrap();
        if !attached.contains(pod) {
            attached.push(pod.clone());
        }
        Ok(vec!["10.42.0.2".parse().unwrap()])
    }

    async fn detach(&self, pod: &NetworkPod) -> Result<(), String> {
        {
            let mut stuck = self.stuck.lock().unwrap();
            if *stuck > 0 {
                *stuck -= 1;
                return Err("the network does not answer".into());
            }
        }
        let mut attached = self.attached.lock().unwrap();
        attached.retain(|there| there.sandbox != pod.sandbox);
        Ok(())
    }
}
