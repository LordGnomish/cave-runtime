// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What makes the containers and the network of a pod, as the worker of a
//! pod sees it, and the real one: the engine of `cave-cri`.

use super::compute::Limits;
use super::podcgroup;
use async_trait::async_trait;
use cave_cri::models::{Container, ContainerStatus, ExecRequest, OciImage};
use cave_cri::pod_sandbox::{PodNamespaces, PodSandboxes, SandboxRequest};
use cave_cri::runtime::{ContainerEngine, ContainerRequest, EngineOptions};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// The labels that say whose a container or sandbox is.
pub mod labels {
    pub const POD_UID: &str = "io.kubernetes.pod.uid";
    pub const POD_NAME: &str = "io.kubernetes.pod.name";
    pub const POD_NAMESPACE: &str = "io.kubernetes.pod.namespace";
    pub const CONTAINER: &str = "io.kubernetes.container.name";
    pub const ATTEMPT: &str = "io.kubernetes.container.restartCount";
    pub const IMAGE_ID: &str = "cave.kubelet/image-id";
}

/// The sandbox of a pod.
#[derive(Debug, Clone)]
pub struct Sandbox {
    pub id: Uuid,
    /// Whether containers can be started in it.
    pub ready: bool,
    /// The file of its network; `None` if it uses that of the computer.
    pub netns: Option<PathBuf>,
    pub namespaces: PodNamespaces,
    pub labels: HashMap<String, String>,
}

/// A container the way it is now.
#[derive(Debug, Clone)]
pub struct Seen {
    pub id: Uuid,
    pub sandbox: Option<Uuid>,
    pub labels: HashMap<String, String>,
    pub image: String,
    pub env: HashMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub phase: SeenPhase,
    /// What there is to say about it.
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeenPhase {
    Created,
    Running {
        since: DateTime<Utc>,
    },
    Ended {
        /// `None` if nobody saw how.
        exit_code: Option<i32>,
        signal: Option<i32>,
        oom_killed: bool,
        started_at: Option<DateTime<Utc>>,
        finished_at: Option<DateTime<Utc>>,
    },
}

/// What a command in a container came to.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub exit_code: i32,
    /// Both outputs, the start of them.
    pub text: String,
}

/// Why a container was not created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    /// Its program cannot be started. Kubernetes counts that as a container
    /// that ended with 128.
    Program(String),
    Other(String),
}

/// Why nothing can be said about a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookError {
    /// There is none with this id.
    NotFound(String),
    /// Nobody knows just now.
    Other(String),
}

impl std::fmt::Display for LookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::NotFound(why) | Self::Other(why)) = self;
        f.write_str(why)
    }
}

impl From<cave_cri::error::CriError> for LookError {
    fn from(e: cave_cri::error::CriError) -> Self {
        match e {
            cave_cri::error::CriError::NotFound(_) => Self::NotFound(e.to_string()),
            e => Self::Other(e.to_string()),
        }
    }
}

/// What makes containers. Errors are sentences for a status.
#[async_trait]
pub trait Runtime: Send + Sync + 'static {
    /// Whether containers can run here, and with what.
    async fn check(&self) -> Result<String, String>;
    async fn list(&self) -> Result<Vec<Seen>, String>;
    async fn create(
        &self,
        request: ContainerRequest,
        image: &OciImage,
    ) -> Result<Uuid, CreateError>;
    async fn start(&self, id: Uuid) -> Result<(), String>;
    async fn state(&self, id: Uuid) -> Result<Seen, LookError>;
    /// Wait for the end, however long that takes.
    async fn wait(&self, id: Uuid) -> Result<Seen, LookError>;
    /// Ask it to end, and end it after `grace`.
    async fn stop(&self, id: Uuid, grace: Duration) -> Result<(), String>;
    /// Remove it, also while it runs. One that is gone is no error.
    async fn remove(&self, id: Uuid) -> Result<(), String>;
    async fn exec(&self, id: Uuid, command: &[String]) -> Result<Output, String>;
    /// End what an ended container left running.
    async fn end_leftovers(&self, id: Uuid) -> Result<(), String>;

    async fn sandboxes(&self) -> Result<Vec<Sandbox>, String>;
    async fn create_sandbox(&self, request: SandboxRequest) -> Result<Sandbox, String>;
    async fn remove_sandbox(&self, id: Uuid) -> Result<(), String>;

    /// Make the cgroup `path` of a pod with its limits.
    async fn make_cgroup(&self, path: &str, limits: &Limits) -> Result<(), String>;
    async fn remove_cgroup(&self, path: &str) -> Result<(), String>;
    /// Remove the unpacked layers no image here and no container needs.
    async fn keep_only(&self, images: &[OciImage]) -> Result<(), String>;
}

/// A pod as its network knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPod {
    /// The key: a sandbox that is made again has another one.
    pub sandbox: Uuid,
    pub namespace: String,
    pub name: String,
    pub uid: String,
    pub ports: Vec<HostPort>,
}

/// A port of the node that leads to a port of the pod.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HostPort {
    pub host_ip: Option<IpAddr>,
    pub host_port: u16,
    pub container_port: u16,
    /// `TCP`, `UDP` or `SCTP`.
    pub protocol: String,
}

/// What gives a pod its addresses.
#[async_trait]
pub trait PodNetwork: Send + Sync + 'static {
    /// Whether pods get a network, and if not, why.
    async fn check(&self) -> Result<(), String>;
    /// Connect the network namespace `netns` and return its addresses, the
    /// first one is the `podIP`. For a pod that is attached it answers the
    /// same again.
    async fn attach(&self, pod: &NetworkPod, netns: &Path) -> Result<Vec<IpAddr>, String>;
    /// Take the network away. A pod that has none is no error.
    async fn detach(&self, pod: &NetworkPod) -> Result<(), String>;
}

/// No network: a pod has a loopback interface and nothing else.
pub struct LoopbackOnly;

#[async_trait]
impl PodNetwork for LoopbackOnly {
    async fn check(&self) -> Result<(), String> {
        Err("no network for pods is set up: they have a loopback interface only".into())
    }

    async fn attach(&self, _pod: &NetworkPod, _netns: &Path) -> Result<Vec<IpAddr>, String> {
        Ok(vec![])
    }

    async fn detach(&self, _pod: &NetworkPod) -> Result<(), String> {
        Ok(())
    }
}

/// The engine of `cave-cri`.
pub struct CriRuntime {
    engine: ContainerEngine,
    sandboxes: PodSandboxes,
    version: tokio::sync::OnceCell<String>,
}

impl CriRuntime {
    pub fn new(options: EngineOptions) -> Self {
        Self::with_engine(ContainerEngine::new(options.clone()), options)
    }

    /// The same with an engine that was made with `options` already. There
    /// can be only one for a folder.
    pub fn with_engine(engine: ContainerEngine, options: EngineOptions) -> Self {
        Self {
            engine,
            sandboxes: PodSandboxes::new(options),
            version: tokio::sync::OnceCell::new(),
        }
    }

    pub fn engine(&self) -> &ContainerEngine {
        &self.engine
    }
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Work with files that can take a while, away from where all others are.
async fn blocking(
    work: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> Result<(), String> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(text)?.map_err(text)
}

impl From<Container> for Seen {
    fn from(c: Container) -> Self {
        let phase = match &c.status {
            ContainerStatus::Created => SeenPhase::Created,
            ContainerStatus::Stopped => SeenPhase::Ended {
                exit_code: c.exit_code,
                signal: c.signal,
                oom_killed: c.oom_killed,
                started_at: c.started_at,
                finished_at: c.finished_at,
            },
            // As long as there is a process it runs, whatever else is wrong.
            ContainerStatus::Running | ContainerStatus::Paused | ContainerStatus::Failed(_) => {
                SeenPhase::Running {
                    since: c.started_at.unwrap_or(c.created_at),
                }
            }
        };
        Self {
            id: c.id,
            sandbox: c.sandbox_id,
            image: c.spec.image,
            env: c.spec.env,
            labels: c.spec.labels,
            created_at: c.created_at,
            phase,
            message: c.message,
        }
    }
}

#[async_trait]
impl Runtime for CriRuntime {
    async fn check(&self) -> Result<String, String> {
        self.engine.check().await.map_err(text)?;
        let version = self.version.get_or_try_init(|| async {
            let program = cave_cri::oci_runtime::find().map_err(text)?;
            let mut call = tokio::process::Command::new(&program);
            let output = call.arg("--version").output().await.map_err(text)?;
            let output = String::from_utf8_lossy(&output.stdout).into_owned();
            // `runc version 1.5.3`
            let words: Vec<&str> = output.lines().next().unwrap_or("").split(' ').collect();
            match words[..] {
                [name, "version", version] => Ok(format!("{name}://{version}")),
                _ => Err(format!("{} does not say its version", program.display())),
            }
        });
        version.await.cloned()
    }

    async fn list(&self) -> Result<Vec<Seen>, String> {
        let all = self.engine.list().await.map_err(text)?;
        Ok(all.into_iter().map(Seen::from).collect())
    }

    async fn create(
        &self,
        request: ContainerRequest,
        image: &OciImage,
    ) -> Result<Uuid, CreateError> {
        match self.engine.create(request, image).await {
            Ok(made) => Ok(made.id),
            Err(e) => {
                let why = e.to_string();
                // The words of runc and of crun.
                let words = ["unable to start container process", "executable file"];
                match words.iter().any(|words| why.contains(words)) {
                    true => Err(CreateError::Program(why)),
                    false => Err(CreateError::Other(why)),
                }
            }
        }
    }

    async fn start(&self, id: Uuid) -> Result<(), String> {
        self.engine.start(id).await.map_err(text)
    }

    async fn state(&self, id: Uuid) -> Result<Seen, LookError> {
        Ok(self.engine.state(id).await?.into())
    }

    async fn wait(&self, id: Uuid) -> Result<Seen, LookError> {
        Ok(self.engine.wait(id).await?.into())
    }

    async fn stop(&self, id: Uuid, grace: Duration) -> Result<(), String> {
        self.engine.stop(id, grace).await.map_err(text)
    }

    async fn remove(&self, id: Uuid) -> Result<(), String> {
        match self.engine.remove(id, true).await {
            Err(cave_cri::error::CriError::NotFound(_)) => Ok(()),
            done => done.map_err(text),
        }
    }

    async fn exec(&self, id: Uuid, command: &[String]) -> Result<Output, String> {
        let request = ExecRequest {
            command: command.to_vec(),
            env: HashMap::new(),
            working_dir: None,
            user: None,
            tty: false,
        };
        let done = self.engine.exec(id, &request).await.map_err(text)?;
        let text = format!("{}{}", done.stdout, done.stderr);
        Ok(Output {
            exit_code: done.exit_code,
            text: text.chars().take(4096).collect(),
        })
    }

    async fn end_leftovers(&self, id: Uuid) -> Result<(), String> {
        self.engine.end_leftovers(id).await.map_err(text)
    }

    async fn sandboxes(&self) -> Result<Vec<Sandbox>, String> {
        let all = self.sandboxes.list().await.map_err(text)?;
        Ok(all.into_iter().map(Sandbox::from).collect())
    }

    async fn create_sandbox(&self, request: SandboxRequest) -> Result<Sandbox, String> {
        // Somebody else may look after this folder.
        self.engine.check().await.map_err(text)?;
        let made = self.sandboxes.create(request).await.map_err(text)?;
        Ok(made.into())
    }

    async fn remove_sandbox(&self, id: Uuid) -> Result<(), String> {
        self.sandboxes.remove(id).await.map_err(text)
    }

    async fn make_cgroup(&self, path: &str, limits: &Limits) -> Result<(), String> {
        let (path, limits) = (path.to_string(), limits.clone());
        blocking(move || podcgroup::make(&path, &limits)).await
    }

    async fn remove_cgroup(&self, path: &str) -> Result<(), String> {
        // It waits for processes that are just ending.
        let path = path.to_string();
        blocking(move || podcgroup::remove(&path)).await
    }

    async fn keep_only(&self, images: &[OciImage]) -> Result<(), String> {
        self.engine.keep_only(images).await.map_err(text)
    }
}

impl From<cave_cri::pod_sandbox::PodSandbox> for Sandbox {
    fn from(sandbox: cave_cri::pod_sandbox::PodSandbox) -> Self {
        Self {
            id: sandbox.id,
            ready: sandbox.ready,
            netns: sandbox.network_namespace(),
            namespaces: sandbox.namespaces(),
            labels: sandbox.request.labels,
        }
    }
}
