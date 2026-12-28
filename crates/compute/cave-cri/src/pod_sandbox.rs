// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the containers of a pod share, while containers come and go: the
//! namespaces for network, IPC and host name, `/dev/shm`, and the one for
//! processes if the pod asks for it.
//!
//! # What keeps it
//!
//! A namespace lives as long as a process is in it or its file is mounted
//! somewhere. The usual answer is a container of its own that does nothing
//! ("pause"): a process per pod, and an image that has to be pulled. Here
//! the files are mounted, `<run_dir>/sandboxes/<id>/ns/net` and so on. The
//! kernel keeps them, so they stay when cave-runtime ends, there is nothing
//! that could be killed, and the path is what a network plugin expects.
//!
//! The namespace for processes is different: it ends with its first process,
//! mounted or not. So a pod with `shareProcessNamespace` gets one small
//! process of this program (`cave-runtime sandbox-init <folder>`), which
//! collects processes that lost their parent and does nothing else.
//!
//! Both are made by a helper, `cave-runtime sandbox-namespaces <folder>`:
//! whoever makes a namespace is in it, and this program should stay where it
//! is. The helper ends when all is in place.
//!
//! ```text
//! <run_dir>/sandboxes/<id>/   for root only
//!   sandbox.json              the record; written last, so a folder without
//!                             it is a half-made sandbox
//!   request.json              what the helper has to do
//!   ns/net ns/ipc ns/uts ns/pid
//!   shm/                      /dev/shm of all containers
//! ```

use crate::cgroup;
use crate::error::{CriError, CriResult};
use crate::models::is_host_label;
use crate::monitor::{read_json, write_json, write_json_synced};
use crate::names;
use crate::paths::private_dir;
use crate::rootfs;
use crate::runtime::EngineOptions;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use uuid::Uuid;

/// The argument that makes a program the helper that makes the namespaces.
pub const NAMESPACES: &str = "sandbox-namespaces";
/// The argument that makes a program the first process of a namespace.
pub const INIT: &str = "sandbox-init";

const RECORD: &str = "sandbox.json";
const REQUEST: &str = "request.json";
const MESSAGES: &str = "messages";
const INIT_PID: &str = "init.json";
/// What Kubernetes gives to `/dev/shm`.
const SHM_BYTES: u64 = 64 * 1024 * 1024;
/// How long the helper may take.
const PATIENCE: Duration = Duration::from_secs(30);

/// Which namespace of one kind a container is in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Namespace {
    /// One that is made for it.
    #[default]
    Own,
    /// That of the computer.
    Host,
    /// The one this file stands for.
    At(PathBuf),
}

/// The namespaces of a container that can be shared, and what belongs to
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodNamespaces {
    #[serde(default)]
    pub network: Namespace,
    #[serde(default)]
    pub ipc: Namespace,
    #[serde(default)]
    pub uts: Namespace,
    #[serde(default)]
    pub pid: Namespace,
    /// The folder that is `/dev/shm`; `None` for one of its own.
    #[serde(default)]
    pub shm: Option<PathBuf>,
}

/// What a pod wants to share.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxRequest {
    /// The name the containers see. With `host_network` it is that of the
    /// computer, and this is not used.
    pub hostname: String,
    pub host_network: bool,
    pub host_ipc: bool,
    pub host_pid: bool,
    pub share_process_namespace: bool,
    /// Settings of the kernel that belong to a namespace, such as
    /// `net.ipv4.ip_unprivileged_port_start`. Others are refused.
    pub sysctls: Vec<(String, String)>,
    /// The size of `/dev/shm`; 64 MiB if it is not given.
    pub shm_bytes: Option<u64>,
    /// The cgroup for the first process of a shared namespace.
    pub cgroup_parent: Option<String>,
    pub labels: HashMap<String, String>,
}

/// A sandbox the way it is now.
#[derive(Debug, Clone)]
pub struct PodSandbox {
    pub id: Uuid,
    pub request: SandboxRequest,
    pub created_at: DateTime<Utc>,
    /// Whether containers can be started in it. After a restart of the
    /// computer they cannot.
    pub ready: bool,
    /// The first process of the shared namespace.
    pub init: Option<u32>,
    folder: PathBuf,
}

impl PodSandbox {
    /// The file of its network namespace; `None` if that is the one of the
    /// computer.
    pub fn network_namespace(&self) -> Option<PathBuf> {
        (!self.request.host_network).then(|| self.folder.join("ns/net"))
    }

    /// Whether its files stand for namespaces. They are mounted, and mounts can
    /// go while the computer runs.
    #[cfg(target_os = "linux")]
    fn is_mounted(&self) -> bool {
        use nix::sys::statfs::{statfs, NSFS_MAGIC};
        let PodNamespaces {
            network,
            ipc,
            uts,
            pid,
            ..
        } = self.namespaces();
        [network, ipc, uts, pid].iter().all(|one| match one {
            Namespace::At(file) => statfs(file).is_ok_and(|fs| fs.filesystem_type() == NSFS_MAGIC),
            Namespace::Own | Namespace::Host => true,
        })
    }

    /// There are no namespaces on other systems.
    #[cfg(not(target_os = "linux"))]
    fn is_mounted(&self) -> bool {
        false
    }

    /// What a container of this pod has to be created with.
    pub fn namespaces(&self) -> PodNamespaces {
        let place = |host: bool, kind: &str| match host {
            true => Namespace::Host,
            false => Namespace::At(self.folder.join("ns").join(kind)),
        };
        let request = &self.request;
        PodNamespaces {
            network: place(request.host_network, "net"),
            ipc: place(request.host_ipc, "ipc"),
            // Where the network is shared, so is the name.
            uts: place(request.host_network, "uts"),
            pid: match (request.host_pid, request.share_process_namespace) {
                (true, _) => Namespace::Host,
                (false, true) => place(false, "pid"),
                (false, false) => Namespace::Own,
            },
            shm: Some(match request.host_ipc {
                true => "/dev/shm".into(),
                false => self.folder.join("shm"),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    id: Uuid,
    request: SandboxRequest,
    created_at: DateTime<Utc>,
    boot: String,
    init: Option<u32>,
}

/// The sandboxes in the folder of an engine. It can be cloned.
#[derive(Clone)]
pub struct PodSandboxes(Arc<Inner>);

struct Inner {
    folder: PathBuf,
    program: PathBuf,
    /// Set once what an earlier run left half-made is gone.
    recovered: Mutex<bool>,
    /// Whoever removes a sandbox does it alone.
    turns: DashMap<Uuid, Arc<Mutex<()>>>,
}

fn failed(why: impl std::fmt::Display) -> CriError {
    CriError::Sandbox(why.to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CriResult<T> + Send + 'static,
) -> CriResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(failed(format!("the operation was cut off: {e}"))))
}

impl PodSandboxes {
    /// The sandboxes that belong to the containers of an engine with these
    /// `options`. Its program has to call
    /// [`monitor::run_if_requested`](crate::monitor::run_if_requested).
    pub fn new(options: EngineOptions) -> Self {
        Self(Arc::new(Inner {
            folder: options.run_dir.join("sandboxes"),
            program: options.monitor,
            recovered: Mutex::new(false),
            turns: DashMap::new(),
        }))
    }

    async fn ready(&self) -> CriResult<()> {
        let mut recovered = self.0.recovered.lock().await;
        if !*recovered {
            let folder = self.0.folder.clone();
            blocking(move || recover(&folder)).await?;
            *recovered = true;
        }
        Ok(())
    }

    /// Make a sandbox. If that fails nothing is left of it. It goes on to
    /// its end if the caller stops waiting.
    pub async fn create(&self, request: SandboxRequest) -> CriResult<PodSandbox> {
        self.ready().await?;
        let inner = self.0.clone();
        blocking(move || {
            let id = Uuid::new_v4();
            let folder = inner.folder.join(id.to_string());
            match inner.make(id, &folder, request) {
                Ok(record) => Ok(record.look(&folder, &boot_id()?)),
                Err(e) => {
                    if let Err(e) = clean(&folder) {
                        tracing::warn!(sandbox_id = %id, "cannot be cleaned up: {e}");
                    }
                    Err(e)
                }
            }
        })
        .await
    }

    pub async fn get(&self, id: Uuid) -> CriResult<PodSandbox> {
        self.ready().await?;
        let folder = self.0.folder.join(id.to_string());
        blocking(move || {
            let record: Option<Record> = read_json(&folder.join(RECORD))?;
            let record = record.ok_or_else(|| failed(format!("there is no sandbox {id}")))?;
            Ok(record.look(&folder, &boot_id()?))
        })
        .await
    }

    /// All sandboxes, oldest first.
    pub async fn list(&self) -> CriResult<Vec<PodSandbox>> {
        self.ready().await?;
        let folder = self.0.folder.clone();
        blocking(move || {
            let boot = boot_id()?;
            let mut found = Vec::new();
            for entry in std::fs::read_dir(&folder)? {
                let folder = entry?.path();
                match read_json::<Record>(&folder.join(RECORD)) {
                    Ok(Some(record)) => found.push(record.look(&folder, &boot)),
                    Ok(None) => {}
                    Err(e) => tracing::error!("a sandbox cannot be read: {e}"),
                }
            }
            found.sort_by_key(|sandbox| sandbox.created_at);
            Ok(found)
        })
        .await
    }

    /// Remove a sandbox. Its containers have to be gone; what still runs in
    /// its namespace for processes ends. One that is not there is no error.
    pub async fn remove(&self, id: Uuid) -> CriResult<()> {
        self.ready().await?;
        let folder = self.0.folder.join(id.to_string());
        let turn = self.0.turns.entry(id).or_default().clone();
        let turn = turn.lock_owned().await;
        let inner = self.0.clone();
        blocking(move || {
            // It goes on to its end if the caller stops waiting.
            let _turn = turn;
            clean(&folder)?;
            inner.turns.remove(&id);
            Ok(())
        })
        .await
    }
}

impl Inner {
    fn make(&self, id: Uuid, folder: &Path, request: SandboxRequest) -> CriResult<Record> {
        check(&request)?;
        private_dir(folder)?;
        std::fs::create_dir(folder.join("ns"))?;
        if !request.host_ipc {
            shared_memory(&folder.join("shm"), request.shm_bytes.unwrap_or(SHM_BYTES))?;
        }
        write_json(&folder.join(REQUEST), &request)?;
        self.call_helper(folder)?;
        let init = read_json::<u32>(&folder.join(INIT_PID))?;
        let record = Record {
            id,
            request,
            created_at: Utc::now(),
            boot: boot_id()?,
            init,
        };
        write_json_synced(&folder.join(RECORD), &record)?;
        Ok(record)
    }

    fn call_helper(&self, folder: &Path) -> CriResult<()> {
        use std::os::unix::process::CommandExt;
        let messages = std::fs::File::create(folder.join(MESSAGES))?;
        let mut helper = std::process::Command::new(&self.program)
            .arg0("cave-runtime")
            .arg(NAMESPACES)
            .arg(folder)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(messages.try_clone()?)
            .stderr(messages)
            .spawn()
            .map_err(|e| failed(format!("{} cannot be started: {e}", self.program.display())))?;
        let begin = Instant::now();
        let ended = loop {
            if let Some(ended) = helper.try_wait()? {
                break ended;
            }
            if begin.elapsed() > PATIENCE {
                helper.kill().ok();
                helper.wait().ok();
                return Err(failed("the namespaces are not made in time"));
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        if ended.success() {
            return Ok(());
        }
        let said = std::fs::read_to_string(folder.join(MESSAGES)).unwrap_or_default();
        Err(failed(match said.trim() {
            "" => format!("the namespaces are not made: {ended}"),
            said => said.trim_start_matches("cave-cri: ").to_string(),
        }))
    }
}

impl Record {
    fn look(self, folder: &Path, boot: &str) -> PodSandbox {
        let init_lives = self.init.is_none_or(|pid| is_init(pid, folder));
        let mut sandbox = PodSandbox {
            ready: false,
            id: self.id,
            request: self.request,
            created_at: self.created_at,
            init: self.init,
            folder: folder.to_path_buf(),
        };
        sandbox.ready = self.boot == boot && init_lives && sandbox.is_mounted();
        sandbox
    }
}

fn boot_id() -> CriResult<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?)
}

fn check(request: &SandboxRequest) -> CriResult<()> {
    let name = &request.hostname;
    if !request.host_network && !(name.len() <= 64 && name.split('.').all(is_host_label)) {
        return Err(failed(format!("{name:?} is no host name")));
    }
    if let Some(parent) = &request.cgroup_parent {
        names::cgroup_parent(parent)?;
    }
    for (name, value) in &request.sysctls {
        let path = sysctl_path(name)?;
        let of_host = match path.starts_with("net/") {
            true => request.host_network,
            false => request.host_ipc,
        };
        if of_host {
            let why = "it would change the computer, whose namespace the pod uses";
            return Err(failed(format!("the sysctl {name} is refused: {why}")));
        }
        if value.contains(['\0', '\n']) {
            return Err(failed(format!("the sysctl {name} has no such value")));
        }
    }
    Ok(())
}

/// The file below `/proc/sys` for a sysctl that belongs to a namespace.
///
/// The parts of a name are separated by dots or by slashes, whichever comes
/// first in it; the other sign then stands for itself (sysctl.d(5)).
fn sysctl_path(name: &str) -> CriResult<String> {
    let path: String = match name.find(['.', '/']) {
        Some(at) if name.as_bytes()[at] == b'.' => name
            .chars()
            .map(|c| match c {
                '.' => '/',
                '/' => '.',
                c => c,
            })
            .collect(),
        _ => name.into(),
    };
    let plain = path.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    });
    let own = ["net/", "fs/mqueue/", "kernel/shm", "kernel/msg"];
    if plain && (own.iter().any(|start| path.starts_with(start)) || path == "kernel/sem") {
        return Ok(path);
    }
    Err(failed(format!(
        "the sysctl {name} is refused: it does not belong to a pod"
    )))
}

#[cfg(target_os = "linux")]
fn shared_memory(folder: &Path, bytes: u64) -> CriResult<()> {
    use nix::mount::{mount, MsFlags};
    std::fs::create_dir(folder)?;
    let options = format!("mode=1777,size={bytes}");
    let flags = MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC;
    mount(Some("shm"), folder, Some("tmpfs"), flags, Some(&*options))
        .map_err(|e| failed(format!("/dev/shm cannot be mounted: {e}")))
}

#[cfg(not(target_os = "linux"))]
fn shared_memory(_folder: &Path, _bytes: u64) -> CriResult<()> {
    Err(failed("containers need Linux"))
}

/// Remove what an earlier run did not finish.
fn recover(folder: &Path) -> CriResult<()> {
    private_dir(folder)?;
    for entry in std::fs::read_dir(folder)? {
        let folder = entry?.path();
        if !folder.join(RECORD).exists() {
            tracing::info!("removing the half-made sandbox {}", folder.display());
            if let Err(e) = clean(&folder) {
                tracing::warn!("{} stays: {e}", folder.display());
            }
        }
    }
    Ok(())
}

/// Whether `pid` is the first process of the sandbox in `folder`. The number
/// alone could belong to somebody else by now.
fn is_init(pid: u32, folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // Empty for a process that has ended.
    let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    line.split(|byte| *byte == 0)
        .any(|part| part == folder.as_os_str().as_bytes())
}

/// Remove everything of the sandbox in `folder`.
fn clean(folder: &Path) -> CriResult<()> {
    if !folder.exists() {
        return Ok(());
    }
    // The namespace for processes ends with its first process, and the
    // kernel ends all others in it.
    if let Some(pid) = read_json::<u32>(&folder.join(INIT_PID))? {
        let begin = Instant::now();
        while is_init(pid, folder) {
            let init = nix::unistd::Pid::from_raw(pid as i32);
            nix::sys::signal::kill(init, nix::sys::signal::Signal::SIGKILL).ok();
            if begin.elapsed() > PATIENCE {
                return Err(failed("the first process of the sandbox does not end"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let request: Option<SandboxRequest> = read_json(&folder.join(REQUEST))?;
    if let (Some(parent), Some(id)) = (
        request.and_then(|request| request.cgroup_parent),
        folder.file_name().and_then(|name| name.to_str()),
    ) {
        let begin = Instant::now();
        while !cgroup::remove_empty(&format!("{parent}/{id}")) && begin.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    for kind in ["net", "ipc", "uts", "pid"] {
        rootfs::unmount(&folder.join("ns").join(kind))?;
    }
    rootfs::unmount(&folder.join("shm"))?;
    // Not a sandbox any more, also after a restart in the middle of this.
    std::fs::remove_file(folder.join(RECORD)).ok();
    rootfs::cleanup_rootfs(folder)
}

#[cfg(target_os = "linux")]
pub(crate) use on_linux::{init, make_namespaces};

#[cfg(not(target_os = "linux"))]
pub(crate) fn make_namespaces(_folder: &Path) -> Result<i32, String> {
    Err("containers need Linux".into())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn init(_folder: &Path) -> Result<i32, String> {
    Err("containers need Linux".into())
}

#[cfg(target_os = "linux")]
mod on_linux {
    use super::*;
    use nix::mount::{mount, MsFlags};
    use nix::sched::{unshare, CloneFlags};
    use rustix::net::{netlink, AddressFamily, RecvFlags, SendFlags, SocketType};

    /// Make the namespaces for the sandbox in `folder` and mount their
    /// files. This is the work of a process of its own, on one thread.
    pub(crate) fn make_namespaces(folder: &Path) -> Result<i32, String> {
        let request: SandboxRequest = read_json(&folder.join(REQUEST))
            .map_err(|e| e.to_string())?
            .ok_or("there is no request")?;
        let mut flags = CloneFlags::empty();
        let mut kinds = Vec::new();
        if !request.host_network {
            flags |= CloneFlags::CLONE_NEWNET | CloneFlags::CLONE_NEWUTS;
            kinds.extend(["net", "uts"]);
        }
        if !request.host_ipc {
            flags |= CloneFlags::CLONE_NEWIPC;
            kinds.push("ipc");
        }
        unshare(flags).map_err(|e| format!("the namespaces cannot be made: {e}"))?;
        if !request.host_network {
            nix::unistd::sethostname(&request.hostname).map_err(|e| format!("hostname: {e}"))?;
            loopback_up().map_err(|e| format!("the loopback interface stays down: {e}"))?;
        }
        for (name, value) in &request.sysctls {
            let path = sysctl_path(name).map_err(|e| e.to_string())?;
            std::fs::write(Path::new("/proc/sys").join(path), value)
                .map_err(|e| format!("the sysctl {name} cannot be set to {value:?}: {e}"))?;
        }
        for kind in kinds {
            keep(&format!("/proc/thread-self/ns/{kind}"), folder, kind)?;
        }
        if request.share_process_namespace && !request.host_pid {
            let pid = start_init(folder)?;
            write_json(&folder.join(INIT_PID), &pid).map_err(|e| e.to_string())?;
            keep(&format!("/proc/{pid}/ns/pid"), folder, "pid")?;
            if let Some(parent) = &request.cgroup_parent {
                let id = folder.file_name().unwrap_or_default().to_string_lossy();
                cgroup::enter(&format!("{parent}/{id}"), pid)
                    .map_err(|e| format!("the cgroup of the sandbox: {e}"))?;
            }
        }
        Ok(0)
    }

    /// Mount the file `namespace` in the folder of the sandbox.
    fn keep(namespace: &str, folder: &Path, kind: &str) -> Result<(), String> {
        let place = folder.join("ns").join(kind);
        let failed = |e: &dyn std::fmt::Display| format!("{namespace} cannot be kept: {e}");
        std::fs::File::create(&place).map_err(|e| failed(&e))?;
        let none: Option<&str> = None;
        mount(Some(namespace), &place, none, MsFlags::MS_BIND, none).map_err(|e| failed(&e))
    }

    /// Start the first process of a new namespace for processes.
    fn start_init(folder: &Path) -> Result<u32, String> {
        use std::os::unix::process::CommandExt;
        unshare(CloneFlags::CLONE_NEWPID)
            .map_err(|e| format!("the namespace for processes cannot be made: {e}"))?;
        let child = std::process::Command::new("/proc/self/exe")
            .arg0("cave-runtime")
            .arg(INIT)
            .arg(folder)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("the first process cannot be started: {e}"))?;
        Ok(child.id())
    }

    /// Be the first process of a namespace: collect every process that lost
    /// its parent, until somebody ends it.
    ///
    /// The kernel protects the first process of a namespace from signals of
    /// the processes in it for which it has no handler. From outside it is
    /// ended with SIGKILL.
    pub(crate) fn init(_folder: &Path) -> Result<i32, String> {
        use tokio::signal::unix::{signal, SignalKind};
        nix::unistd::setsid().ok();
        std::fs::write("/proc/self/oom_score_adj", "-998").ok();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(async {
            let mut ended = signal(SignalKind::child()).map_err(|e| e.to_string())?;
            loop {
                let options = rustix::process::WaitOptions::NOHANG;
                while let Ok(Some(_)) = rustix::process::wait(options) {}
                ended.recv().await;
            }
        })
    }

    /// Set the loopback interface up. It is always the first one of a
    /// network. This is `ip link set lo up` in the words of rtnetlink(7).
    fn loopback_up() -> std::io::Result<()> {
        const RTM_NEWLINK: u16 = 16;
        const NLM_F_REQUEST: u16 = 1;
        const NLM_F_ACK: u16 = 4;
        const NLMSG_ERROR: u16 = 2;
        const IFF_UP: u32 = 1;
        const LOOPBACK: i32 = 1;
        let mut message = Vec::new();
        // struct nlmsghdr
        message.extend(32u32.to_ne_bytes());
        message.extend(RTM_NEWLINK.to_ne_bytes());
        message.extend((NLM_F_REQUEST | NLM_F_ACK).to_ne_bytes());
        message.extend(1u32.to_ne_bytes());
        message.extend(0u32.to_ne_bytes());
        // struct ifinfomsg: family, padding, type, index, flags, change
        message.extend([0u8; 4]);
        message.extend(LOOPBACK.to_ne_bytes());
        message.extend(IFF_UP.to_ne_bytes());
        message.extend(IFF_UP.to_ne_bytes());

        // NETLINK_ROUTE is the protocol 0.
        let socket = rustix::net::socket(AddressFamily::NETLINK, SocketType::RAW, None)?;
        let kernel = netlink::SocketAddrNetlink::new(0, 0);
        rustix::net::sendto(&socket, &message, SendFlags::empty(), &kernel)?;
        let mut answer = [0u8; 512];
        let (n, _) = rustix::net::recv(&socket, &mut answer[..], RecvFlags::empty())?;
        let kind = answer.get(4..6).map(|b| u16::from_ne_bytes([b[0], b[1]]));
        if n < 20 || kind != Some(NLMSG_ERROR) {
            return Err(std::io::Error::other("the kernel gave no answer"));
        }
        // Zero, or an error number with a minus sign.
        match i32::from_ne_bytes([answer[16], answer[17], answer[18], answer[19]]) {
            0 => Ok(()),
            error => Err(std::io::Error::from_raw_os_error(-error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sysctl_has_two_spellings() {
        for (name, path) in [
            ("net.ipv4.ip_forward", "net/ipv4/ip_forward"),
            ("net/ipv4/ip_forward", "net/ipv4/ip_forward"),
            (
                "net.ipv4.conf.eth0/1.forwarding",
                "net/ipv4/conf/eth0.1/forwarding",
            ),
            (
                "net/ipv4/conf/eth0.1/forwarding",
                "net/ipv4/conf/eth0.1/forwarding",
            ),
            ("kernel.sem", "kernel/sem"),
            ("kernel.shmmax", "kernel/shmmax"),
            ("fs.mqueue.msg_max", "fs/mqueue/msg_max"),
        ] {
            assert_eq!(sysctl_path(name).unwrap(), path);
        }
        for name in [
            "",
            "net",
            "net.",
            "net/../kernel/panic",
            "net./.",
            "kernel.semaphore",
            "kernel.panic",
            "vm.swappiness",
            "/net/ipv4/ip_forward",
            "net.ipv4.a b",
        ] {
            assert!(sysctl_path(name).is_err(), "{name}");
        }
    }
}
