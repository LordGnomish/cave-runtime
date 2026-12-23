// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The life of containers: create, start, stop, kill, remove, and what can
//! be asked about them in between.
//!
//! [`ContainerEngine`] is what a kubelet needs. It puts the pieces of this
//! crate together: the root file system from the layers of the image
//! (`rootfs.rs`), the specification (`bundle.rs`), the monitor that stays
//! with the container (`monitor.rs`) and the OCI runtime that makes it
//! (`oci_runtime.rs`).
//!
//! The truth about a container is on the disk and in the OCI runtime, never
//! only in the memory of this process, so nothing is lost with it:
//!
//! ```text
//! <root>/containers/<id>/       for root only
//!   container.json              what it was made from; written last, so a
//!                               folder without it is a half-made container
//!   bundle/config.json          the specification for the OCI runtime
//!   etc/                        hosts, hostname and resolv.conf
//!   upper/ work/ merged/        the root file system
//!   monitor.json …              see `monitor::files`
//! <root>/containers.lock        held by the one engine for this folder
//! <root>/layers/ <root>/l/      unpacked layers, shared by all containers
//! <root>/log/containers/        logs nobody asked for elsewhere
//! <run_dir>/oci/                what the OCI runtime knows; gone with a
//!                               restart of the computer
//! ```
//!
//! Every call for one container that changes something takes its turn, and
//! goes on to its end if the caller stops waiting for it.

pub use crate::bundle::ContainerRequest;

use crate::bundle::{self, Place};
use crate::cgroup::CgroupPaths;
use crate::error::{CriError, CriResult};
use crate::image_user;
use crate::layers::LayerStore;
use crate::log_v2::{self, CriLogEntry, LogOptions, LogReader};
use crate::models::*;
use crate::monitor::{
    self, files, read_json, write_json, write_json_synced, ExecConfig, ExitRecord, MonitorConfig,
    Started,
};
use crate::names;
use crate::oci_runtime::{self, OciRuntime, State};
use crate::oci_spec::{self, OciProcess, OciSpec};
use crate::paths::{self, private_dir};
use crate::rootfs;
use crate::state_machine as sm;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OnceCell, OwnedMutexGuard, RwLock};
use uuid::Uuid;

/// The file that makes a folder a container.
const RECORD: &str = "container.json";
/// The start of the name of a folder that is being deleted.
const REMOVING: &str = ".removing-";
/// The cgroup for containers that are not given another one.
const DEFAULT_CGROUP_PARENT: &str = "/cave/default";
/// How long a monitor may take to have a container created.
const CREATION: Duration = Duration::from_secs(120);
/// How long the end of a container may take after it was killed. Only the
/// kernel can hold it up, for example while a disk does not answer.
const DEATH: Duration = Duration::from_secs(60);
/// How long the monitor of a container that has ended may take to write down
/// everything about it before somebody who asks gets an answer without that.
/// How long whoever waits for a container waits for its monitor to say how it
/// ended, once it has.
const LATE_MONITOR: Duration = Duration::from_secs(15);
/// Processes that are left behind and could still write something are given
/// up earlier.
const LAST_OUTPUT: Duration = Duration::from_secs(5);
/// How much of each output of a command is kept, the limit of the other
/// implementations of the CRI.
const MAX_EXEC_OUTPUT: usize = 16 * 1024 * 1024;

/// Where an engine keeps its containers, and with what it runs them.
#[derive(Debug, Clone)]
pub struct EngineOptions {
    /// Images, layers and containers. It has to be on a file system that
    /// overlayfs can use, which is not another overlayfs.
    pub root: PathBuf,
    /// What does not outlive a restart of the computer.
    pub run_dir: PathBuf,
    /// The program to start as the monitor of a container. It has to call
    /// [`monitor::run_if_requested`].
    pub monitor: PathBuf,
}

impl EngineOptions {
    /// `/var/lib/cave` or `CAVE_ROOT_DIR`; `/run/cave`, or `run` in the
    /// folder that `CAVE_ROOT_DIR` names; and this very program as the
    /// monitor, even if its file has been replaced since it was started.
    pub fn from_env() -> Self {
        let root = paths::root();
        let run_dir = if paths::is_default_root() {
            "/run/cave".into()
        } else {
            root.join("run")
        };
        Self {
            root,
            run_dir,
            monitor: "/proc/self/exe".into(),
        }
    }
}

/// Runs containers. It can be cloned; all clones are the same engine.
#[derive(Clone)]
pub struct ContainerEngine(Arc<Engine>);

struct Engine {
    options: EngineOptions,
    /// Everything that is needed to run containers, once it was all there.
    ready: OnceCell<Ready>,
    turns: DashMap<Uuid, Arc<Mutex<()>>>,
    /// Held for reading while a container is made from its layers, and for
    /// writing while layers are removed.
    layers_used: RwLock<()>,
}

struct Ready {
    runtime: OciRuntime,
    layers: Arc<LayerStore>,
    /// Tells this run of the computer from others.
    boot: String,
    _lock: Flock<File>,
}

/// What is written down about a container when it is created.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    id: Uuid,
    request: ContainerRequest,
    created_at: DateTime<Utc>,
    log_path: PathBuf,
    /// What asks it to end, as its image wants it.
    stop_signal: i32,
    boot: String,
}

/// A log that is being read ([`ContainerEngine::log_stream`]). Whoever does
/// not want more of it drops it.
pub struct LogStream {
    reader: Option<LogReader>,
    ended: bool,
}

impl LogStream {
    /// The next entries, at least one, or `None` at the end.
    pub async fn next(&mut self) -> CriResult<Option<Vec<CriLogEntry>>> {
        while !self.ended {
            let Some(mut reader) = self.reader.take() else {
                let why = "the log cannot be read on: the last reading was broken off";
                return Err(CriError::Runtime(why.into()));
            };
            let (reader, part) = blocking(move || {
                let part = reader.next().transpose()?;
                Ok((reader, part))
            })
            .await?;
            self.reader = Some(reader);
            match part {
                Some(entries) if entries.is_empty() => {}
                Some(entries) => return Ok(Some(entries)),
                None => self.ended = true,
            }
        }
        Ok(None)
    }
}

/// Run `work`, which waits for files or the kernel, where that holds up
/// nobody.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CriResult<T> + Send + 'static,
) -> CriResult<T> {
    finished(tokio::task::spawn_blocking(work).await)
}

/// Run `work` to its end, even if the caller goes away in the middle.
async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = CriResult<T>> + Send + 'static,
) -> CriResult<T> {
    finished(tokio::spawn(work).await)
}

fn finished<T>(result: Result<CriResult<T>, tokio::task::JoinError>) -> CriResult<T> {
    result.unwrap_or_else(|e| Err(CriError::Runtime(format!("the operation was cut off: {e}"))))
}

// ── what can be called ──────────────────────────────────────────────────────

impl ContainerEngine {
    /// An engine for the containers in `options.root`. Nothing is touched
    /// before the first call.
    pub fn new(options: EngineOptions) -> Self {
        Self(Arc::new(Engine {
            options,
            ready: OnceCell::new(),
            turns: DashMap::new(),
            layers_used: RwLock::new(()),
        }))
    }

    /// Whether containers can run here, and if not, why. The first call that
    /// succeeds also cleans up what an earlier run left half-made; every
    /// other operation begins with this too.
    pub async fn check(&self) -> CriResult<()> {
        self.0.ready().await.map(drop)
    }

    /// Make a container that waits for [`start`](Self::start). Its processes
    /// have their namespaces and cgroup already, but the program of the
    /// image does not run yet.
    pub async fn create(
        &self,
        request: ContainerRequest,
        image: &OciImage,
    ) -> CriResult<Container> {
        let (engine, image) = (self.0.clone(), image.clone());
        to_the_end(async move { engine.create(request, image).await }).await
    }

    /// Let the program of a created container begin.
    pub async fn start(&self, id: Uuid) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move { engine.start(id).await }).await
    }

    /// The container the way it is now, from the OCI runtime and, once it
    /// has ended, from its monitor.
    pub async fn state(&self, id: Uuid) -> CriResult<Container> {
        let ready = self.0.ready().await?;
        self.0.look(ready, &self.0.record(id)?, None).await
    }

    /// Wait for the end of a container, however long that takes.
    pub async fn wait(&self, id: Uuid) -> CriResult<Container> {
        let ready = self.0.ready().await?;
        self.0.wait(ready, id).await
    }

    /// Ask a container to end with the stop signal of its image, and end it
    /// after `grace`. This returns as soon as the container has ended.
    pub async fn stop(&self, id: Uuid, grace: Duration) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move { engine.stop(id, grace).await }).await
    }

    /// Send a signal to the first process of a container.
    pub async fn kill(&self, id: Uuid, signal: i32) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move { engine.kill(id, signal).await }).await
    }

    /// Have the processes of a container stand still.
    pub async fn pause(&self, id: Uuid) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move {
            let (ready, _turn, container) = engine.turn(id).await?;
            sm::check_pause(&container.status)?;
            ready.runtime.pause(&id.to_string()).await?;
            engine.until(ready, id, ContainerStatus::Paused).await
        })
        .await
    }

    /// Have them go on.
    pub async fn resume(&self, id: Uuid) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move {
            let (ready, _turn, container) = engine.turn(id).await?;
            sm::check_unpause(&container.status)?;
            ready.runtime.resume(&id.to_string()).await?;
            engine.until(ready, id, ContainerStatus::Running).await
        })
        .await
    }

    /// Remove a container with everything it wrote, except for a log in a
    /// place the caller chose. A running one is removed only by `force`.
    pub async fn remove(&self, id: Uuid, force: bool) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move {
            let (ready, _turn, container) = engine.turn(id).await?;
            if !force {
                sm::check_delete(&container.status)?;
            }
            engine.clean(ready, id).await?;
            engine.turns.remove(&id);
            tracing::info!(container_id = %id, "container removed");
            Ok(())
        })
        .await
    }

    /// Run a command in a running container and return what it printed. It
    /// has the user, environment, folder and rights of the container unless
    /// `request` says otherwise. It is ended if the caller stops waiting.
    pub async fn exec(&self, id: Uuid, request: &ExecRequest) -> CriResult<ExecResult> {
        self.0.exec(id, request).await
    }

    /// All containers, oldest first, the way they are now.
    pub async fn list(&self) -> CriResult<Vec<Container>> {
        self.0.clone().list().await
    }

    /// What the processes of a running container use.
    pub async fn stats(&self, id: Uuid) -> CriResult<ContainerStats> {
        let container = self.state(id).await?;
        let usage = self.usage(&container)?;
        let limit = container.spec.resources.memory_limit.filter(|v| *v > 0);
        Ok(ContainerStats {
            container_id: id,
            timestamp: Utc::now(),
            cgroup: CgroupStats {
                cpu_usage_usec: usage.cpu_usec,
                memory_current: usage.memory,
                memory_peak: usage.memory_peak,
                pids_current: usage.pids,
            },
            cpu_percent: None,
            memory_percent: limit.map(|limit| usage.memory as f64 / limit as f64 * 100.0),
        })
    }

    /// The same as [`stats`](Self::stats) with more detail, for a container
    /// that was just looked at.
    pub(crate) fn usage(&self, container: &Container) -> CriResult<crate::cgroup::Usage> {
        sm::check_stats(&container.status)?;
        self.0.cgroups(container.id)?.usage()
    }

    /// The bytes and files a container added to its image or changed.
    pub(crate) async fn written(&self, id: Uuid) -> CriResult<(u64, u64)> {
        let upper = self.0.dir(id).join("upper");
        blocking(move || rootfs::usage(&upper)).await
    }

    /// The processes in a running container.
    pub async fn processes(&self, id: Uuid) -> CriResult<Vec<ContainerProcess>> {
        let container = self.state(id).await?;
        sm::check_processes(&container.status)?;
        let pids = self.0.cgroups(id)?.processes()?;
        // One that ended since is left out.
        Ok(pids.into_iter().filter_map(process).collect())
    }

    /// What a container wrote, also after its end. This is for as much as
    /// one has in memory at once; more is an error.
    pub async fn logs(&self, id: Uuid, options: &LogOptions) -> CriResult<Vec<CriLogEntry>> {
        self.0.ready().await?;
        let (path, options) = (self.0.record(id)?.log_path, options.clone());
        blocking(move || log_v2::read_logs(&path, &options)).await
    }

    /// The same a part at a time, for logs of any size.
    pub async fn log_stream(&self, id: Uuid, options: &LogOptions) -> CriResult<LogStream> {
        self.0.ready().await?;
        let (path, options) = (self.0.record(id)?.log_path, options.clone());
        let reader = blocking(move || LogReader::open(&path, &options)).await?;
        Ok(LogStream {
            reader: Some(reader),
            ended: false,
        })
    }

    /// Change the limits and labels of a container. A limit that is not
    /// given stays as it is, labels are replaced.
    pub async fn update(&self, id: Uuid, update: &ContainerUpdate) -> CriResult<Container> {
        let (engine, update) = (self.0.clone(), update.clone());
        to_the_end(async move { engine.update(id, update).await }).await
    }

    /// End what a container that has ended left running. That can only be
    /// if it had no namespace for processes of its own.
    pub async fn end_leftovers(&self, id: Uuid) -> CriResult<()> {
        let engine = self.0.clone();
        to_the_end(async move {
            let (_, _turn, container) = engine.turn(id).await?;
            if container.status != ContainerStatus::Stopped {
                let why = format!("the container {id} has not ended");
                return Err(CriError::InvalidState(why));
            }
            let begin = Instant::now();
            loop {
                // A cgroup that is gone has no processes.
                let left = engine.cgroups(id)?.processes().unwrap_or_default();
                if left.is_empty() {
                    return Ok(());
                }
                if begin.elapsed() > DEATH {
                    let why = format!("processes of the container {id} do not end");
                    return Err(CriError::Runtime(why));
                }
                left.into_iter().for_each(kill_with_others);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    }

    /// Remove the unpacked layers that neither `images` nor a container
    /// needs.
    pub async fn keep_only(&self, images: &[OciImage]) -> CriResult<()> {
        let (engine, images) = (self.0.clone(), images.to_vec());
        to_the_end(async move {
            let ready = engine.ready().await?;
            let _nobody_makes_one = engine.layers_used.write().await;
            let (layers, root) = (ready.layers.clone(), engine.options.root.clone());
            blocking(move || {
                let used = rootfs::layers_in_use(&root.join("containers"))?;
                layers.remove_except(&images, &used)
            })
            .await
        })
        .await
    }

    /// Checkpoints need CRIU, and nothing here calls it.
    pub async fn checkpoint(&self, id: Uuid) -> CriResult<CheckpointInfo> {
        sm::check_checkpoint(&self.state(id).await?.status)?;
        Err(CriError::Unsupported("a checkpoint of a container".into()))
    }

    /// See [`checkpoint`](Self::checkpoint).
    pub async fn restore(&self, id: Uuid, checkpoint: &Path) -> CriResult<()> {
        sm::check_restore(&self.state(id).await?.status)?;
        crate::criu::verify_for(checkpoint, id)?;
        Err(CriError::Unsupported("going on from a checkpoint".into()))
    }
}

// ── how it is done ──────────────────────────────────────────────────────────

impl Engine {
    async fn ready(&self) -> CriResult<&Ready> {
        // If it fails the next call tries again: somebody may have installed
        // an OCI runtime in between.
        self.ready.get_or_try_init(|| self.prepare()).await
    }

    async fn prepare(&self) -> CriResult<Ready> {
        let unavailable = |why: String| Err(CriError::Unavailable(why));
        if !cfg!(target_os = "linux") {
            return unavailable("containers need Linux".into());
        }
        let user = nix::unistd::geteuid();
        if !user.is_root() {
            return unavailable(format!(
                "containers need root, and this program runs as the user {user}"
            ));
        }
        let program = oci_runtime::find()?;
        let options = self.options.clone();
        let ready = blocking(move || {
            let root = &options.root;
            // overlayfs takes the names of folders apart at these.
            let is_plain = |root: &str| !root.contains([',', ':', '\\', '\n']);
            if !root.is_absolute() || !root.to_str().is_some_and(is_plain) {
                return Err(CriError::Unavailable(format!(
                    "{root:?} cannot hold containers: it has to be an absolute path without `,`, \
                     `:` and `\\`"
                )));
            }
            private_dir(&root.join("containers"))?;
            let lock = lock_folder(root)?;
            let state = options.run_dir.join("oci");
            private_dir(&state)?;
            Ok(Ready {
                runtime: OciRuntime::new(program, state),
                layers: Arc::new(LayerStore::new(root.clone())),
                boot: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?,
                _lock: lock,
            })
        })
        .await?;
        self.recover(&ready).await?;
        tracing::info!(
            oci_runtime = %ready.runtime.program().display(),
            root = %self.options.root.display(),
            "containers can run"
        );
        Ok(ready)
    }

    /// Clean up what an earlier run did not bring to an end. What cannot be
    /// cleaned up is no reason to do nothing for the others.
    async fn recover(&self, ready: &Ready) -> CriResult<()> {
        for entry in std::fs::read_dir(self.options.root.join("containers"))? {
            let path = entry?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let result = if name.starts_with(REMOVING) {
                let path = path.clone();
                blocking(move || rootfs::cleanup_rootfs(&path)).await
            } else if let Some(id) = id_of_folder(&name) {
                if path.join(RECORD).exists() {
                    continue;
                }
                tracing::info!(container_id = %id, "removing a container that was half made");
                self.clean(ready, id).await
            } else {
                Err(CriError::Runtime("this is no container".into()))
            };
            if let Err(e) = result {
                tracing::warn!("{} stays: {e}", path.display());
            }
        }
        let layers = ready.layers.clone();
        if let Err(e) = blocking(move || layers.remove_unfinished()).await {
            tracing::warn!("a layer that was unpacked in part stays: {e}");
        }
        Ok(())
    }

    fn dir(&self, id: Uuid) -> PathBuf {
        self.options.root.join("containers").join(id.to_string())
    }

    /// The log of a container whose request names none.
    fn own_log(&self, id: Uuid) -> PathBuf {
        let logs = self.options.root.join("log/containers");
        logs.join(format!("{id}.log"))
    }

    fn record(&self, id: Uuid) -> CriResult<Record> {
        read_json(&self.dir(id).join(RECORD))?.ok_or_else(|| CriError::NotFound(id.to_string()))
    }

    fn cgroups(&self, id: Uuid) -> CriResult<CgroupPaths> {
        read_json::<monitor::Created>(&self.dir(id).join(files::CREATED))?
            .map(|created| created.cgroups)
            .ok_or_else(|| CriError::NotFound(id.to_string()))
    }

    /// Wait for the turn to change the container `id`, and look at it.
    async fn turn(&self, id: Uuid) -> CriResult<(&Ready, OwnedMutexGuard<()>, Container)> {
        let ready = self.ready().await?;
        // Only containers that are there have turns.
        self.record(id)?;
        let turn = self.turns.entry(id).or_default().clone();
        let turn = turn.lock_owned().await;
        let record = self.record(id).inspect_err(|_| {
            // It was removed in the meantime.
            self.turns.remove(&id);
        })?;
        let container = self.look(ready, &record, None).await?;
        Ok((ready, turn, container))
    }

    // ── making ──────────────────────────────────────────────────────────────

    async fn create(&self, request: ContainerRequest, image: OciImage) -> CriResult<Container> {
        let ready = self.ready().await?;
        let id = Uuid::new_v4();
        let turn = self.turns.entry(id).or_default().clone();
        let _turn = turn.lock_owned().await;
        let made = self.make(ready, id, request, image).await;
        match &made {
            Ok(_) => tracing::info!(container_id = %id, "container created"),
            Err(_) => {
                if let Err(e) = self.clean(ready, id).await {
                    tracing::warn!(container_id = %id, "cannot be cleaned up: {e}");
                }
                self.turns.remove(&id);
            }
        }
        made
    }

    async fn make(
        &self,
        ready: &Ready,
        id: Uuid,
        request: ContainerRequest,
        image: OciImage,
    ) -> CriResult<Container> {
        let dir = self.dir(id);
        let own_log = self.own_log(id);
        let record = Record {
            id,
            log_path: request.log_path.clone().unwrap_or(own_log),
            stop_signal: names::stop_signal(image.config.stop_signal.as_deref())?,
            created_at: Utc::now(),
            boot: ready.boot.clone(),
            request,
        };
        let prepared = Prepared {
            dir: dir.clone(),
            record: record.clone(),
            image,
            layers: ready.layers.clone(),
            runtime: ready.runtime.clone(),
        };
        {
            let _layers_stay = self.layers_used.read().await;
            blocking(move || prepared.write()).await?;
        }
        let created = self.begin(&dir).await?;
        // From here on it is a container, even if the computer ends now.
        write_json_synced(&dir.join(RECORD), &record)?;
        let mut container = record.container(&dir);
        container.pid = Some(created.pid);
        Ok(container)
    }

    /// Start the monitor for the container in `dir` and wait until it has
    /// had the container created.
    async fn begin(&self, dir: &Path) -> CriResult<monitor::Created> {
        let messages = File::create(dir.join(files::MESSAGES))?;
        let mut call = self.this_program(monitor::COMMAND, dir);
        call.stdout(messages.try_clone()?).stderr(messages);
        let mut child = call.spawn().map_err(|e| {
            let program = self.options.monitor.display();
            CriError::Runtime(format!("the monitor {program} cannot be started: {e}"))
        })?;
        let begin = Instant::now();
        let result = loop {
            // In this order: it writes a file and then ends.
            let ended = child.try_wait()?;
            if let Some(created) = read_json(&dir.join(files::CREATED))? {
                break Ok(created);
            }
            if let Some(failed) = read_json::<monitor::Failed>(&dir.join(files::FAILED))? {
                break Err(CriError::Runtime(failed.message));
            }
            if let Some(status) = ended {
                let said = std::fs::read_to_string(dir.join(files::MESSAGES)).unwrap_or_default();
                let why = format!("the monitor ended with {status}: {}", said.trim());
                break Err(CriError::Runtime(why));
            }
            if begin.elapsed() > CREATION {
                let why = "the OCI runtime does not get done with creating the container";
                break Err(CriError::Runtime(why.into()));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        // Somebody has to ask how it ended.
        tokio::spawn(async move { child.wait().await });
        result
    }

    /// Start this program for one of the jobs in `monitor.rs`. It gets
    /// nothing of the environment of this process.
    fn this_program(&self, job: &str, folder: &Path) -> tokio::process::Command {
        let mut call = tokio::process::Command::new(&self.options.monitor);
        call.arg0("cave-runtime")
            .arg(job)
            .arg(folder)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null());
        call
    }

    async fn start(&self, id: Uuid) -> CriResult<()> {
        let (ready, _turn, container) = self.turn(id).await?;
        sm::check_start(&container.status)?;
        // The time has to be there when the container ends, which may be at
        // once.
        let started = self.dir(id).join(files::STARTED);
        write_json(&started, &Started { at: Utc::now() })?;
        if let Err(e) = ready.runtime.start(&id.to_string()).await {
            std::fs::remove_file(&started)?;
            return Err(e);
        }
        tracing::info!(container_id = %id, "container started");
        Ok(())
    }

    // ── looking ─────────────────────────────────────────────────────────────

    /// What a container is like now. `known` is its state if the OCI runtime
    /// was asked already.
    async fn look(
        &self,
        ready: &Ready,
        record: &Record,
        known: Option<State>,
    ) -> CriResult<Container> {
        let dir = self.dir(record.id);
        let mut container = record.container(&dir);
        if let Some(end) = read_json::<ExitRecord>(&dir.join(files::EXIT))? {
            container.end(Some(end));
            return Ok(container);
        }
        if record.boot != ready.boot {
            container.end(None);
            container.message = Some("unknown: the computer was started again since".into());
            return Ok(container);
        }
        let state = match known {
            Some(state) => Some(state),
            None => ready.runtime.state(&record.id.to_string()).await?,
        };
        if let (None, Some(pid)) = (&state, first_process(&dir)) {
            let why = "the OCI runtime does not know it any more, and it still runs";
            container.status = ContainerStatus::Failed(why.into());
            container.pid = Some(pid);
            return Ok(container);
        }
        container.status = match state.as_ref().map_or("stopped", |s| s.status.as_str()) {
            "creating" | "created" => ContainerStatus::Created,
            "running" => ContainerStatus::Running,
            "pausing" | "paused" => ContainerStatus::Paused,
            "stopped" => ContainerStatus::Stopped,
            other => ContainerStatus::Failed(format!("the OCI runtime says {other:?}")),
        };
        if container.status != ContainerStatus::Stopped {
            container.pid = state.map(|state| state.pid).filter(|pid| *pid > 0);
            if monitor_lives(&dir) {
                return Ok(container);
            }
            if !dir.join(files::EXIT).exists() {
                let gone = "its monitor is gone: nothing keeps its output any more, and how it \
                            ends will not be known";
                container.message = Some(gone.into());
                return Ok(container);
            }
            // It ended while it was looked at.
        }
        // The monitor is writing down how it ended.
        let begin = Instant::now();
        loop {
            // In this order: it writes the file and then ends.
            let lives = monitor_lives(&dir);
            if let Some(end) = read_json::<ExitRecord>(&dir.join(files::EXIT))? {
                container.end(Some(end));
                return Ok(container);
            }
            let end = read_json::<ExitRecord>(&dir.join(files::ENDED));
            let end = end.ok().flatten();
            let since = end.as_ref().map(|end| Utc::now() - end.finished_at);
            let since = since.and_then(|since| since.to_std().ok());
            let late = begin.elapsed().max(since.unwrap_or_default()) > LAST_OUTPUT;
            if late || !lives {
                let message = match (&end, lives) {
                    (Some(_), true) => "its last output is not yet in its log",
                    (Some(_), false) => "its last output is lost: its monitor ended before",
                    (None, true) => "its monitor has not yet said how it ended",
                    (None, false) => "unknown: its monitor ended before it",
                };
                container.end(end);
                container.message = Some(message.into());
                return Ok(container);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Wait until the OCI runtime says that a container is `wanted`. Freezing
    /// takes a moment, and not every program waits for its end.
    async fn until(&self, ready: &Ready, id: Uuid, wanted: ContainerStatus) -> CriResult<()> {
        let begin = Instant::now();
        loop {
            let now = self.look(ready, &self.record(id)?, None).await?.status;
            if now == wanted {
                return Ok(());
            }
            if now == ContainerStatus::Stopped || begin.elapsed() > DEATH {
                return Err(CriError::InvalidState(format!(
                    "the container {id} is {now:?} and not {wanted:?}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait(&self, ready: &Ready, id: Uuid) -> CriResult<Container> {
        let dir = self.dir(id);
        let mut looked: Option<Instant> = None;
        let mut unclear: Option<Instant> = None;
        loop {
            // One of the files is there soon after the end, as long as somebody
            // writes it. The OCI runtime is only asked if the first process
            // does not run any more: that is a new process every time.
            let ended = dir.join(files::ENDED).exists() || dir.join(files::EXIT).exists();
            let often = Duration::from_millis(500);
            let is_time = looked.is_none_or(|at| at.elapsed() > often);
            if ended || (is_time && first_process(&dir).is_none()) {
                let container = self.look(ready, &self.record(id)?, None).await?;
                if container.status == ContainerStatus::Stopped {
                    // How it ended is worth some patience, as long as somebody
                    // is there who can still tell.
                    let is_clear = container.exit_code.is_some() || !monitor_lives(&dir);
                    let since = *unclear.get_or_insert_with(Instant::now);
                    if is_clear || since.elapsed() > LATE_MONITOR {
                        return Ok(container);
                    }
                }
            }
            if is_time {
                looked = Some(Instant::now());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn list(self: Arc<Self>) -> CriResult<Vec<Container>> {
        self.ready().await?;
        let mut records = Vec::new();
        for entry in std::fs::read_dir(self.options.root.join("containers"))? {
            let name = entry?.file_name();
            let Some(id) = id_of_folder(&name.to_string_lossy()) else {
                continue;
            };
            match self.record(id) {
                Ok(record) => records.push(record),
                // Half made, or removed since.
                Err(CriError::NotFound(_)) => {}
                Err(e) => tracing::error!(container_id = %id, "cannot be read: {e}"),
            }
        }
        records.sort_by_key(|record| record.created_at);
        let ready = self.ready().await?;
        // One question for all of them, if the program knows how to answer.
        let states = ready.runtime.list().await.unwrap_or_default();
        let mut states: std::collections::HashMap<String, State> =
            states.into_iter().map(|s| (s.id.clone(), s)).collect();
        let mut looks = Vec::new();
        for record in records {
            let engine = self.clone();
            let state = states.remove(&record.id.to_string());
            looks.push(tokio::spawn(async move {
                let ready = engine.ready().await?;
                let container = engine.look(ready, &record, state).await;
                let dir = engine.dir(record.id);
                Ok(match container {
                    Ok(container) => Some(container),
                    // It may have been removed in the meantime.
                    Err(_) if !dir.join(RECORD).exists() => None,
                    // The others are shown all the same.
                    Err(e) => Some(Container {
                        status: ContainerStatus::Failed(e.to_string()),
                        ..record.container(&dir)
                    }),
                })
            }));
        }
        let mut containers = Vec::new();
        for look in looks {
            containers.extend(finished(look.await)?);
        }
        Ok(containers)
    }

    // ── ending ──────────────────────────────────────────────────────────────

    async fn stop(&self, id: Uuid, grace: Duration) -> CriResult<()> {
        if !grace.is_zero() {
            let (ready, turn, container) = self.turn(id).await?;
            sm::check_stop(&container.status)?;
            if container.status == ContainerStatus::Stopped {
                return Ok(());
            }
            let name = id.to_string();
            if container.status == ContainerStatus::Paused {
                // Nobody who stands still can react.
                ready.runtime.resume(&name).await?;
            }
            let signal = self.record(id)?.stop_signal;
            if let Err(e) = ready.runtime.kill(&name, signal).await {
                // It may have ended on its own.
                let now = self.look(ready, &self.record(id)?, None).await?;
                if now.status != ContainerStatus::Stopped {
                    return Err(e);
                }
            }
            // Others may do something with it while this waits, such as
            // ending it at once.
            drop(turn);
            if let Ok(ended) = tokio::time::timeout(grace, self.wait(ready, id)).await {
                return ended.map(drop);
            }
        }
        let (ready, _turn, container) = self.turn(id).await?;
        sm::check_stop(&container.status)?;
        if container.status == ContainerStatus::Stopped {
            return Ok(());
        }
        let name = id.to_string();
        let killed = ready.runtime.kill(&name, 9).await;
        if container.status == ContainerStatus::Paused {
            // On cgroup v1 it dies when it goes on.
            ready.runtime.resume(&name).await.ok();
        }
        match (
            killed,
            tokio::time::timeout(DEATH, self.wait(ready, id)).await,
        ) {
            (_, Ok(ended)) => ended.map(drop)?,
            (Err(e), Err(_)) => return Err(e),
            (Ok(()), Err(_)) => {
                return Err(CriError::Runtime(format!(
                    "the container {id} was killed and has not ended within {} seconds",
                    DEATH.as_secs()
                )))
            }
        }
        tracing::info!(container_id = %id, "container stopped");
        Ok(())
    }

    async fn kill(&self, id: Uuid, signal: i32) -> CriResult<()> {
        let signal = names::signal(signal)?;
        let (ready, _turn, container) = self.turn(id).await?;
        sm::check_kill(&container.status)?;
        if let Err(e) = ready.runtime.kill(&id.to_string(), signal).await {
            let now = self.look(ready, &self.record(id)?, None).await?;
            sm::check_kill(&now.status)?;
            return Err(e);
        }
        tracing::info!(container_id = %id, signal, "signal sent to container");
        Ok(())
    }

    /// Remove everything that belongs to the container `id`, whatever state
    /// it is in: also one that is just being created by a monitor nobody
    /// waits for any more.
    async fn clean(&self, ready: &Ready, id: Uuid) -> CriResult<()> {
        let dir = self.dir(id);
        let name = id.to_string();
        if dir.exists() {
            let begin = Instant::now();
            // Whoever has this lock is the last one here: with it in our
            // hands no monitor can begin.
            let lock = loop {
                ready.runtime.delete(&name).await?;
                let lock = File::create(dir.join(files::LOCK))?;
                match Flock::lock(lock, FlockArg::LockExclusiveNonblock) {
                    Ok(lock) => break lock,
                    Err(_) if begin.elapsed() < DEATH => {
                        // It has been ended by now, unless the OCI runtime
                        // did not know it any more.
                        if let Some(pid) = first_process(&dir) {
                            kill_with_others(pid);
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(_) => {
                        return Err(CriError::Runtime(format!(
                            "the monitor of the container {id} does not end"
                        )))
                    }
                }
            };
            // Something may have been created since the last time.
            ready.runtime.delete(&name).await?;
            let removing = self.dir(id).with_file_name(format!("{REMOVING}{id}"));
            blocking(move || {
                let bundle = dir.join(files::BUNDLE).join("config.json");
                if let Ok(Some(spec)) = read_json::<OciSpec>(&bundle) {
                    crate::cgroup::remove_empty(&spec.linux.cgroups_path);
                }
                rootfs::unmount(&dir.join("merged"))?;
                // From here on it is no container any more, also after a
                // restart in the middle of this.
                std::fs::rename(&dir, &removing)?;
                rootfs::cleanup_rootfs(&removing)
            })
            .await?;
            drop(lock);
        }
        let log = self.own_log(id);
        blocking(move || log_v2::remove_logs(&log)).await
    }

    // ── changing ────────────────────────────────────────────────────────────

    async fn update(&self, id: Uuid, update: ContainerUpdate) -> CriResult<Container> {
        let (ready, _turn, container) = self.turn(id).await?;
        let mut record = self.record(id)?;
        if let Some(limits) = &update.resources {
            sm::check_update(&container.status)?;
            let file = self.dir(id).join("resources.json");
            std::fs::write(
                &file,
                serde_json::to_vec(&bundle::resources(limits)?)
                    .map_err(|e| CriError::Runtime(e.to_string()))?,
            )?;
            ready.runtime.update(&id.to_string(), &file).await?;
            let now = &mut record.request.spec.resources;
            now.cpu_shares = limits.cpu_shares.or(now.cpu_shares);
            now.cpu_quota = limits.cpu_quota.or(now.cpu_quota);
            now.memory_limit = limits.memory_limit.or(now.memory_limit);
            now.pids_limit = limits.pids_limit.or(now.pids_limit);
        }
        if let Some(labels) = update.labels {
            record.request.spec.labels = labels;
        }
        write_json_synced(&self.dir(id).join(RECORD), &record)?;
        tracing::info!(container_id = %id, "container updated");
        Ok(Container {
            spec: record.request.spec,
            ..container
        })
    }

    // ── commands ────────────────────────────────────────────────────────────

    async fn exec(&self, id: Uuid, request: &ExecRequest) -> CriResult<ExecResult> {
        let ready = self.ready().await?;
        let record = self.record(id)?;
        let container = self.look(ready, &record, None).await?;
        sm::check_exec(&container.status)?;
        let folder = self.dir(id).join(format!("exec-{}", Uuid::new_v4()));
        let (dir, request) = (self.dir(id), request.clone());
        let config = ExecConfig {
            id: id.to_string(),
            runtime: ready.runtime.program().into(),
            runtime_root: ready.runtime.root().into(),
        };
        let command = Command::write(folder.clone(), move |folder| {
            let process = exec_process(&dir, &record, &request)?;
            write_json(&folder.join(files::PROCESS), &process)?;
            Ok(write_json(&folder.join(files::EXEC), &config)?)
        })
        .await?;
        command.run(self.this_program(monitor::EXEC, &folder)).await
    }
}

/// Lock the folder of the containers for one engine.
///
/// A process that an engine was just starting when it was killed has the lock
/// as well, until it becomes another program. So this waits a little before
/// it says that somebody else is there.
fn lock_folder(root: &Path) -> CriResult<Flock<File>> {
    let begin = Instant::now();
    let mut file = File::create(root.join("containers.lock"))?;
    loop {
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => return Ok(lock),
            Err((same, _)) if begin.elapsed() < Duration::from_secs(2) => {
                file = same;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err((_, e)) => {
                return Err(CriError::Unavailable(format!(
                    "another program looks after the containers in {}: {e}",
                    root.display()
                )))
            }
        }
    }
}

/// The id a folder in `containers` has as its name, in the form it is
/// written here.
fn id_of_folder(name: &str) -> Option<Uuid> {
    name.parse::<Uuid>()
        .ok()
        .filter(|id| id.to_string() == name)
}

/// Whether the monitor of the container in `dir` is there: it holds a lock
/// as long as it lives.
fn monitor_lives(dir: &Path) -> bool {
    File::open(dir.join(files::LOCK))
        .is_ok_and(|lock| Flock::lock(lock, FlockArg::LockSharedNonblock).is_err())
}

impl Record {
    /// The container as it was created.
    fn container(&self, dir: &Path) -> Container {
        let started = read_json::<Started>(&dir.join(files::STARTED));
        Container {
            id: self.id,
            spec: self.request.spec.clone(),
            status: ContainerStatus::Created,
            pid: None,
            created_at: self.created_at,
            started_at: started.ok().flatten().map(|started| started.at),
            finished_at: None,
            exit_code: None,
            signal: None,
            oom_killed: false,
            message: None,
            sandbox_id: self.request.sandbox_id,
            rootfs_path: dir.join("merged"),
            log_path: self.log_path.clone(),
            health: None,
        }
    }
}

impl Container {
    /// It has ended, the way `end` says. `None` if nobody saw it.
    fn end(&mut self, end: Option<ExitRecord>) {
        self.status = ContainerStatus::Stopped;
        self.pid = None;
        let Some(end) = end else {
            return;
        };
        self.exit_code = Some(end.code());
        self.signal = end.signal;
        self.started_at = end.started_at;
        self.finished_at = Some(end.finished_at);
        self.oom_killed = end.oom_killed;
        if end.lost_log_bytes > 0 {
            let lost = end.lost_log_bytes;
            self.message = Some(format!("{lost} bytes of its output could not be written"));
        }
    }
}

/// A container on its way to the monitor.
struct Prepared {
    dir: PathBuf,
    record: Record,
    image: OciImage,
    layers: Arc<LayerStore>,
    runtime: OciRuntime,
}

impl Prepared {
    /// Write the folder of the container and mount its root file system.
    fn write(self) -> CriResult<()> {
        let Self { dir, record, .. } = &self;
        let request = &record.request;
        let parent = request.cgroup_parent.as_deref();
        let parent = names::cgroup_parent(parent.unwrap_or(DEFAULT_CGROUP_PARENT))?;
        if request.log_path.is_none() {
            private_dir(record.log_path.parent().unwrap_or(dir))?;
        }
        names::log_path(&record.log_path)?;
        let rootfs = rootfs::assemble_rootfs(&self.image, &self.layers, dir)?;
        let id = record.id.to_string();
        let place = Place {
            id: &id,
            dir,
            rootfs: &rootfs,
            cgroups_path: format!("{parent}/{id}"),
        };
        let spec = bundle::prepare(request, &self.image, &place)?;
        let bundle = dir.join(files::BUNDLE);
        private_dir(&bundle)?;
        oci_spec::write(&spec, &bundle)?;
        let config = MonitorConfig {
            id,
            runtime: self.runtime.program().into(),
            runtime_root: self.runtime.root().into(),
            log_path: record.log_path.clone(),
            log: request.log.clone(),
        };
        Ok(write_json(&dir.join(files::CONFIG), &config)?)
    }
}

/// The process of a command: like the first one of the container but for
/// what `request` says.
fn exec_process(dir: &Path, record: &Record, request: &ExecRequest) -> CriResult<OciProcess> {
    let refuse = |why: String| Err(CriError::Exec(why));
    if request.tty {
        return Err(CriError::Unsupported("a terminal for a command".into()));
    }
    if request.command.first().is_none_or(|name| name.is_empty()) {
        return refuse("there is no command".into());
    }
    if request.command.iter().any(|part| part.contains('\0')) {
        return refuse("an argument of the command has a NUL byte".into());
    }
    let bundle = dir.join(files::BUNDLE).join("config.json");
    let spec: Option<OciSpec> = read_json(&bundle)?;
    let Some(OciSpec { mut process, .. }) = spec else {
        return Err(CriError::NotFound(record.id.to_string()));
    };
    process.args = request.command.clone();
    for (name, value) in &request.env {
        names::variable(name, value)?;
        let start = format!("{name}=");
        process.env.retain(|entry| !entry.starts_with(&start));
        process.env.push(format!("{start}{value}"));
    }
    if let Some(folder) = request.working_dir.as_deref().filter(|dir| !dir.is_empty()) {
        if !folder.starts_with('/') || folder.contains('\0') {
            return refuse(format!("the folder {folder:?} has to be an absolute path"));
        }
        process.cwd = folder.into();
    }
    if let Some(user) = &request.user {
        // The names are those in the container, and what the pod says about
        // root goes for commands too.
        let security = SecurityContext {
            run_as_non_root: record.request.security.run_as_non_root,
            ..Default::default()
        };
        process.user = image_user::resolve(&dir.join("merged"), Some(user), &security)?;
    }
    Ok(process)
}

/// A command in a container, with a folder for its files. Dropping it ends
/// the command and removes the folder.
struct Command {
    folder: PathBuf,
    call: Option<tokio::process::Child>,
}

impl Command {
    async fn write(
        folder: PathBuf,
        fill: impl FnOnce(&Path) -> CriResult<()> + Send + 'static,
    ) -> CriResult<Self> {
        let command = Self {
            folder: folder.clone(),
            call: None,
        };
        blocking(move || {
            private_dir(&folder)?;
            fill(&folder)
        })
        .await?;
        Ok(command)
    }

    /// Run the command with `call`, a program that ends the way it does.
    async fn run(mut self, mut call: tokio::process::Command) -> CriResult<ExecResult> {
        let begin = Instant::now();
        call.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = call
            .spawn()
            .map_err(|e| CriError::Exec(format!("it cannot be started: {e}")))?;
        let stdout = Collected::from(child.stdout.take());
        let stderr = Collected::from(child.stderr.take());
        let child = self.call.insert(child);
        let status = child.wait().await?;
        self.call = None;
        if let Some(failed) = read_json::<monitor::Failed>(&self.folder.join(files::FAILED))? {
            return Err(CriError::Exec(failed.message));
        }
        let exit_code = status.code().ok_or_else(|| {
            CriError::Exec(format!("whoever waits for the command ended with {status}"))
        })?;
        let (stdout, stderr) = (stdout.end().await, stderr.end().await);
        Ok(ExecResult {
            exit_code,
            truncated: stdout.1 || stderr.1,
            stdout: stdout.0,
            stderr: stderr.0,
            duration_ms: begin.elapsed().as_millis() as u64,
        })
    }

    /// End a command nobody waits for, with the processes it waits for
    /// itself. Whoever `call` is ends with it; ending only that would leave
    /// the command behind.
    async fn end(folder: &Path, call: &mut tokio::process::Child) {
        let begin = Instant::now();
        while let Ok(None) = call.try_wait() {
            let pid = std::fs::read_to_string(folder.join(files::PID)).unwrap_or_default();
            if let (Ok(pid), Some(waits)) = (pid.trim().parse::<u32>(), call.id()) {
                // As long as somebody waits for it the number belongs to it.
                if descends_from(pid, waits) {
                    kill_with_others(pid);
                }
            }
            if begin.elapsed() > DEATH {
                call.start_kill().ok();
                call.wait().await.ok();
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        let folder = std::mem::take(&mut self.folder);
        let Some(mut call) = self.call.take() else {
            std::fs::remove_dir_all(folder).ok();
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    Self::end(&folder, &mut call).await;
                    std::fs::remove_dir_all(folder).ok();
                });
            }
            Err(_) => {
                call.start_kill().ok();
            }
        }
    }
}

/// Whether the process `pid` was started by `ancestor`, directly or through
/// the OCI runtime.
fn descends_from(pid: u32, ancestor: u32) -> bool {
    let parent = parent_of(pid);
    parent == Some(ancestor) || parent.and_then(parent_of) == Some(ancestor)
}

/// The parent of a process that has not ended.
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name of the program is in brackets and may have anything in it.
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    match fields.next()? {
        "Z" | "X" => None,
        _ => fields.next()?.parse().ok(),
    }
}

/// The first process of the container in `dir` as long as it runs. The number
/// alone could belong to somebody else by now; this one has the monitor of
/// the container as its parent.
fn first_process(dir: &Path) -> Option<u32> {
    let created = read_json::<monitor::Created>(&dir.join(files::CREATED));
    let pid = created.ok().flatten()?.pid;
    let parent = std::fs::read(format!("/proc/{}/cmdline", parent_of(pid)?)).ok()?;
    let mut line = parent.split(|byte| *byte == 0);
    let folder = std::os::unix::ffi::OsStrExt::as_bytes(dir.as_os_str());
    line.any(|part| part == folder).then_some(pid)
}

/// Kill a process with all that belongs to it: its process group if it leads
/// one (runc gives every command a session of its own, crun does not), and
/// the processes it started.
fn kill_with_others(pid: u32) {
    use nix::sys::signal::{kill, killpg, Signal};
    let number = |pid: u32| nix::unistd::Pid::from_raw(pid as i32);
    // Before it ends: its children get another parent then.
    let started = descendants(pid);
    if nix::unistd::getpgid(Some(number(pid))) == Ok(number(pid)) {
        killpg(number(pid), Signal::SIGKILL).ok();
    }
    for pid in std::iter::once(pid).chain(started) {
        kill(number(pid), Signal::SIGKILL).ok();
    }
}

/// The processes `pid` started, directly or through others.
fn descendants(pid: u32) -> Vec<u32> {
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let numbers = processes.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    let parents: Vec<(u32, u32)> = numbers
        .filter_map(|process| Some((process, parent_of(process)?)))
        .collect();
    let mut found = vec![pid];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        let children = parents.iter().filter(|(_, p)| *p == parent);
        let new: Vec<u32> = children
            .map(|(process, _)| *process)
            .filter(|process| !found.contains(process))
            .collect();
        found.extend(new);
        next += 1;
    }
    found.split_off(1)
}

/// What comes out of a pipe, up to a limit; the rest is read and dropped, so
/// that the command does not stand still.
struct Collected {
    data: Arc<std::sync::Mutex<(Vec<u8>, bool)>>,
    task: tokio::task::JoinHandle<()>,
}

impl Collected {
    fn from(pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>) -> Self {
        use tokio::io::AsyncReadExt;
        let data = Arc::new(std::sync::Mutex::new((Vec::new(), false)));
        let kept = data.clone();
        let task = tokio::spawn(async move {
            let Some(mut pipe) = pipe else { return };
            let mut buffer = vec![0u8; 32 * 1024];
            while let Ok(n @ 1..) = pipe.read(&mut buffer).await {
                let mut kept = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let room = MAX_EXEC_OUTPUT.saturating_sub(kept.0.len()).min(n);
                kept.0.extend_from_slice(&buffer[..room]);
                kept.1 |= room < n;
            }
        });
        Self { data, task }
    }

    /// The text and whether something is missing, once the command has ended.
    /// What it wrote is in the pipe by then. A process it left behind can
    /// keep that open and is not waited for: when nothing comes any more, or
    /// it does not stop, that is the end.
    async fn end(mut self) -> (String, bool) {
        let mut before = self.size();
        for _ in 0..4 {
            let pause = Duration::from_millis(500);
            if tokio::time::timeout(pause, &mut self.task).await.is_ok() {
                break;
            }
            let now = self.size();
            if now == before {
                break;
            }
            before = now;
        }
        self.task.abort();
        let data = self.data();
        (String::from_utf8_lossy(&data.0).into_owned(), data.1)
    }

    fn data(&self) -> std::sync::MutexGuard<'_, (Vec<u8>, bool)> {
        self.data
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn size(&self) -> usize {
        self.data().0.len()
    }
}

/// What the kernel says about a process; `None` if it is gone.
fn process(pid: u32) -> Option<ContainerProcess> {
    let read = |name: &str| std::fs::read(format!("/proc/{pid}/{name}")).ok();
    let status = String::from_utf8_lossy(&read("status")?).into_owned();
    let field = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().next().map(str::to_string)
    };
    let line = read("cmdline")?;
    let line = String::from_utf8_lossy(&line);
    let line = line.trim_end_matches('\0').replace('\0', " ");
    Some(ContainerProcess {
        pid,
        user: field("Uid:")?,
        command: if line.is_empty() {
            field("Name:")?
        } else {
            line
        },
        cpu_percent: None,
        memory_bytes: field("VmRSS:")
            .and_then(|kb| kb.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn record() -> Record {
        let spec = ContainerSpec {
            name: "c".into(),
            image: "test.example/image:v1".into(),
            command: vec!["/bin/server".into(), "--port".into()],
            args: vec![],
            env: [("A".to_string(), "1".to_string())].into(),
            mounts: vec![],
            resources: Default::default(),
            labels: Default::default(),
            working_dir: Some("/srv".into()),
            user: None,
            hostname: None,
            network_mode: NetworkMode::Bridge,
            restart_policy: RestartPolicy::Never,
        };
        Record {
            id: Uuid::new_v4(),
            request: spec.into(),
            created_at: Utc::now(),
            log_path: "/var/log/c.log".into(),
            stop_signal: 15,
            boot: "this one".into(),
        }
    }

    /// The folder of a container with a specification and the files of its
    /// image that say who is who.
    fn folder(record: &Record) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join(files::BUNDLE);
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::create_dir_all(dir.path().join("merged/etc")).unwrap();
        let passwd = "root:x:0:0::/:\nweb:x:1234:1234::/:\n";
        std::fs::write(dir.path().join("merged/etc/passwd"), passwd).unwrap();
        let rootfs = dir.path().join("merged");
        let mut spec = oci_spec::generate(&record.request.spec, &rootfs, "0123456789ab");
        spec.process.user.uid = 77;
        oci_spec::write(&spec, &bundle).unwrap();
        dir
    }

    fn request(command: &[&str]) -> ExecRequest {
        ExecRequest {
            command: command.iter().map(|part| part.to_string()).collect(),
            env: Default::default(),
            working_dir: None,
            user: None,
            tty: false,
        }
    }

    #[test]
    fn a_command_is_like_the_container_but_for_what_it_says() {
        let record = record();
        let dir = folder(&record);
        let command = request(&["--looks-like-an-option", "x"]);
        let process = exec_process(dir.path(), &record, &command).unwrap();
        assert_eq!(process.args, ["--looks-like-an-option", "x"]);
        assert_eq!((process.cwd.as_str(), process.user.uid), ("/srv", 77));
        assert!(process.env.contains(&"A=1".to_string()));
        assert!(process.no_new_privileges && !process.terminal);

        let command = ExecRequest {
            env: [("A", "2"), ("B", "3")]
                .map(|(k, v)| (k.into(), v.into()))
                .into(),
            working_dir: Some("/tmp".into()),
            user: Some("web".into()),
            ..request(&["id"])
        };
        let process = exec_process(dir.path(), &record, &command).unwrap();
        assert_eq!((process.cwd.as_str(), process.user.uid), ("/tmp", 1234));
        let of_a: Vec<_> = process.env.iter().filter(|e| e.starts_with("A=")).collect();
        assert_eq!(of_a, ["A=2"], "a name is there once");
        assert!(process.env.contains(&"B=3".to_string()));
    }

    #[test]
    fn a_command_that_makes_no_sense_is_refused() {
        let mut record = record();
        let dir = folder(&record);
        let refused = |record: &Record, command: ExecRequest| {
            exec_process(dir.path(), record, &command)
                .unwrap_err()
                .to_string()
        };
        refused(&record, request(&[]));
        refused(&record, request(&[""]));
        refused(&record, request(&["a", "b\0c"]));
        for (name, value) in [("", "x"), ("A=B", "x"), ("A\0", "x"), ("A", "\0")] {
            let mut command = request(&["id"]);
            command.env.insert(name.into(), value.into());
            let why = refused(&record, command);
            assert!(why.contains("environment") && !why.contains('B'), "{why}");
        }
        for folder in ["relative", "/a\0b"] {
            let mut command = request(&["id"]);
            command.working_dir = Some(folder.into());
            refused(&record, command);
        }
        let mut command = request(&["id"]);
        command.tty = true;
        assert!(refused(&record, command).contains("terminal"));
        // What the pod says about root goes for commands too.
        record.request.security.run_as_non_root = true;
        let mut command = request(&["id"]);
        command.user = Some("0".into());
        assert!(refused(&record, command).contains("root"));
    }

    #[test]
    fn the_end_is_shown_the_way_kubernetes_does() {
        let mut end = ExitRecord {
            exit_code: None,
            signal: Some(9),
            started_at: Some(Utc::now()),
            finished_at: Utc::now(),
            oom_killed: true,
            oom_kills: 1,
            lost_log_bytes: 0,
        };
        let mut container = record().container(Path::new("/c"));
        container.pid = Some(7);
        container.end(Some(end.clone()));
        assert_eq!(container.status, ContainerStatus::Stopped);
        assert_eq!(
            (container.exit_code, container.signal),
            (Some(137), Some(9))
        );
        assert_eq!((container.pid, container.oom_killed), (None, true));
        assert_eq!(container.finished_at, Some(end.finished_at));
        assert_eq!(container.message, None);

        end.lost_log_bytes = 12;
        container.end(Some(end));
        assert!(container.message.unwrap().contains("12 bytes"));

        // Nobody saw it: no number is made up.
        let mut container = record().container(Path::new("/c"));
        container.end(None);
        assert_eq!(container.status, ContainerStatus::Stopped);
        assert_eq!((container.exit_code, container.finished_at), (None, None));
    }

    #[test]
    fn a_folder_is_a_container_only_with_the_name_of_an_id() {
        let id = Uuid::new_v4();
        assert_eq!(id_of_folder(&id.to_string()), Some(id));
        for name in [
            id.simple().to_string(),
            id.to_string().to_uppercase().replace('0', "A"),
            id.urn().to_string(),
            format!("{REMOVING}{id}"),
            "x".into(),
        ] {
            assert_eq!(id_of_folder(&name), None, "{name}");
        }
    }

    #[test]
    fn a_monitor_lives_as_long_as_it_holds_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!monitor_lives(dir.path()), "there never was one");
        let lock = File::create(dir.path().join(files::LOCK)).unwrap();
        assert!(!monitor_lives(dir.path()));
        let lock = Flock::lock(lock, FlockArg::LockExclusiveNonblock).unwrap();
        assert!(monitor_lives(dir.path()));
        drop(lock);
        assert!(!monitor_lives(dir.path()));
    }

    #[test]
    fn a_process_ends_with_all_that_it_started() {
        // One in a session of its own, too, if there is a program for that.
        let script = "sleep 777 & (sleep 778 & sleep 779) & \
                      setsid sleep 780 2>/dev/null & echo; wait";
        let mut shell = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // The shell has started them when it writes its line.
        let mut byte = [0];
        std::io::Read::read_exact(shell.stdout.as_mut().unwrap(), &mut byte).unwrap();
        let begin = Instant::now();
        while descendants(shell.id()).len() < 4 && begin.elapsed() < DEATH {
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = descendants(shell.id());
        assert!(
            started.len() >= 4 && !started.contains(&shell.id()),
            "{started:?}"
        );
        assert!(started.iter().all(|pid| descendants(*pid).len() <= 2));
        assert!(descends_from(started[0], std::process::id()));

        kill_with_others(shell.id());

        shell.wait().unwrap();
        // Who has ended is there until its new parent has asked for it.
        let lives = |pid: &u32| {
            let line = std::fs::read(format!("/proc/{pid}/cmdline"));
            line.is_ok_and(|line| !line.is_empty())
        };
        while started.iter().any(lives) {
            assert!(begin.elapsed() < DEATH, "one of {started:?} goes on");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whoever was killed while it started a process gives the lock back a
    /// moment later. Somebody who keeps it is another engine.
    #[test]
    fn the_lock_of_a_folder_is_waited_for_a_little() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_folder(dir.path()).unwrap();
        let freed = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        let _lock = lock_folder(dir.path()).unwrap();
        freed.join().unwrap();
        let why = lock_folder(dir.path()).unwrap_err();
        assert!(matches!(why, CriError::Unavailable(_)), "{why}");
    }

    /// Without root or an OCI runtime nothing is made and nothing claimed.
    #[tokio::test]
    async fn an_engine_that_cannot_run_containers_says_so_every_time() {
        let engine = ContainerEngine::new(EngineOptions {
            root: "not/absolute".into(),
            run_dir: "not/absolute".into(),
            monitor: "/no/such/program".into(),
        });
        for _ in 0..2 {
            let why = engine.check().await.unwrap_err();
            assert!(matches!(why, CriError::Unavailable(_)), "{why}");
        }
        let id = Uuid::new_v4();
        for result in [
            engine.list().await.map(drop),
            engine.start(id).await,
            engine.stop(id, Duration::ZERO).await,
            engine.remove(id, true).await,
            engine.logs(id, &LogOptions::default()).await.map(drop),
        ] {
            assert!(
                matches!(result, Err(CriError::Unavailable(_))),
                "{result:?}"
            );
        }
        assert!(!Path::new("not").exists());
    }
}
