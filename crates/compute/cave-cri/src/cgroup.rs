// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! cgroup v2 resource limit management.
//!
//! Creates and manages cgroup directories under /sys/fs/cgroup/ for
//! container resource isolation (CPU, memory, PIDs).

use crate::error::{CriError, CriResult};
use crate::models::{CgroupStats, ResourceLimits};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const CAVE_CGROUP_PREFIX: &str = "cave";
const DEFAULT_TENANT: &str = "default";

/// Whether this computer has the one tree of cgroup v2 at `/sys/fs/cgroup`,
/// and not the trees of v1 with one per controller.
pub(crate) fn is_unified() -> bool {
    #[cfg(target_os = "linux")]
    {
        use nix::sys::statfs::{statfs, CGROUP2_SUPER_MAGIC};
        statfs(CGROUP_ROOT).is_ok_and(|fs| fs.filesystem_type() == CGROUP2_SUPER_MAGIC)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Where the cgroup of a container is: one folder on cgroup v2, one per
/// controller on v1. It is found by looking at a process in it, so whatever
/// the OCI runtime made of the path it was given, this is the right one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgroupPaths {
    /// The folder in the one tree of cgroup v2.
    pub unified: Option<PathBuf>,
    /// The folders of cgroup v1, by the name of the controller.
    pub controllers: BTreeMap<String, PathBuf>,
}

impl CgroupPaths {
    /// The cgroup the process `pid` is in.
    pub(crate) fn of_process(pid: u32) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        Ok(Self::parse(&text, is_unified()))
    }

    /// Read `/proc/<pid>/cgroup` (cgroups(7)): lines of the form
    /// `number:controller,controller:/path`, without controllers for v2.
    fn parse(text: &str, unified: bool) -> Self {
        let mut paths = Self::default();
        for line in text.lines() {
            let mut fields = line.splitn(3, ':').skip(1);
            let (Some(controllers), Some(path)) = (fields.next(), fields.next()) else {
                continue;
            };
            let path = Path::new(path.trim_start_matches('/'));
            // A path that leads up is one outside of what is mounted here.
            if path.components().any(|c| c == Component::ParentDir) {
                continue;
            }
            match (unified, controllers) {
                (true, "") => paths.unified = Some(Path::new(CGROUP_ROOT).join(path)),
                (false, controllers) => {
                    for name in controllers.split(',') {
                        if !name.is_empty() && !name.starts_with("name=") {
                            let folder = Path::new(CGROUP_ROOT).join(name).join(path);
                            paths.controllers.insert(name.to_string(), folder);
                        }
                    }
                }
                _ => {}
            }
        }
        paths
    }

    /// The file of the controller `controller` that is called `v2` in the
    /// one version and `v1` in the other.
    fn file(&self, controller: &str, v2: &str, v1: &str) -> Option<PathBuf> {
        match &self.unified {
            Some(folder) => Some(folder.join(v2)),
            None => Some(self.controllers.get(controller)?.join(v1)),
        }
    }

    /// How many processes the kernel ended in this cgroup because of
    /// memory; `None` if it does not say.
    pub(crate) fn oom_kills(&self) -> Option<u64> {
        let file = self.file("memory", "memory.events", "memory.oom_control")?;
        keyed_value(&std::fs::read_to_string(file).ok()?, "oom_kill")
    }
}

/// Remove the cgroup `path` of a container from every hierarchy it is in, if
/// there is nothing in it. An OCI runtime does that itself, but not always
/// when it could not create the container.
/// Returns whether it is gone everywhere.
pub(crate) fn remove_empty(path: &str) -> bool {
    remove_empty_in(Path::new(CGROUP_ROOT), is_unified(), path)
}

/// Move the process `pid` into the cgroup `path`, next to the containers of
/// its pod, so that it counts for the pod. On v1 it goes into the trees of
/// the controllers the pod is limited by.
pub(crate) fn enter(path: &str, pid: u32) -> std::io::Result<()> {
    let root = Path::new(CGROUP_ROOT);
    let path = path.trim_start_matches('/');
    let trees = match is_unified() {
        true => vec![root.to_path_buf()],
        false => ["cpu", "memory", "pids"].map(|name| root.join(name)).into(),
    };
    for folder in trees.iter().map(|tree| tree.join(path)) {
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join("cgroup.procs"), pid.to_string())?;
    }
    Ok(())
}

fn remove_empty_in(root: &Path, unified: bool, path: &str) -> bool {
    let path = path.trim_start_matches('/');
    if path.is_empty() || path.split('/').any(|name| name == "..") {
        return true;
    }
    let mut trees = vec![root.to_path_buf()];
    if !unified {
        let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
        trees = entries.map(|entry| entry.path()).collect();
    }
    let mut gone = true;
    for folder in trees.iter().map(|tree| tree.join(path)) {
        // The kernel refuses it while there is a process in it.
        if folder.is_dir() && std::fs::remove_dir(&folder).is_ok() {
            tracing::debug!("removed the empty cgroup {}", folder.display());
        }
        gone &= !folder.is_dir();
    }
    gone
}

/// What the processes in a cgroup use, the ones in cgroups below it
/// included.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// Time on the processors so far.
    pub cpu_usec: u64,
    pub memory: u64,
    pub memory_peak: u64,
    /// Memory without the part of the file cache that is given up first:
    /// what Kubernetes compares with limits.
    pub memory_working_set: u64,
    /// Memory that belongs to no file.
    pub memory_rss: u64,
    pub memory_swap: u64,
    pub page_faults: u64,
    pub major_page_faults: u64,
    pub pids: u64,
}

impl CgroupPaths {
    /// Read the current usage. It is an error if the cgroup is gone or its
    /// controllers are not there: zero would be a claim.
    pub(crate) fn usage(&self) -> CriResult<Usage> {
        let read = |controller: &str, v2: &str, v1: &str| -> CriResult<String> {
            let file = self.file(controller, v2, v1).ok_or_else(|| {
                CriError::Cgroup(format!(
                    "there is no cgroup with the controller {controller}"
                ))
            })?;
            std::fs::read_to_string(&file)
                .map_err(|e| CriError::Cgroup(format!("{}: {e}", file.display())))
        };
        let number = |controller: &str, v2: &str, v1: &str| -> CriResult<u64> {
            let text = read(controller, v2, v1)?;
            text.trim()
                .parse()
                .map_err(|_| CriError::Cgroup(format!("{v2} or {v1} is no number: {text:?}")))
        };
        let memory = number("memory", "memory.current", "memory.usage_in_bytes")?;
        let stat = read("memory", "memory.stat", "memory.stat")?;
        let is_unified = self.unified.is_some();
        let stat =
            |v2: &str, v1: &str| keyed_value(&stat, if is_unified { v2 } else { v1 }).unwrap_or(0);
        let cpu_usec = if is_unified {
            keyed_value(&read("cpu", "cpu.stat", "")?, "usage_usec").unwrap_or(0)
        } else {
            number("cpuacct", "", "cpuacct.usage")? / 1000
        };
        // cgroup v1 counts memory and swap space together.
        let swap = number(
            "memory",
            "memory.swap.current",
            "memory.memsw.usage_in_bytes",
        )
        .map(|swap| {
            if is_unified {
                swap
            } else {
                swap.saturating_sub(memory)
            }
        });
        Ok(Usage {
            cpu_usec,
            memory,
            memory_peak: number("memory", "memory.peak", "memory.max_usage_in_bytes")
                .unwrap_or(memory)
                .max(memory),
            memory_working_set: memory.saturating_sub(stat("inactive_file", "total_inactive_file")),
            memory_rss: stat("anon", "total_rss"),
            memory_swap: swap.unwrap_or(0),
            page_faults: stat("pgfault", "total_pgfault"),
            major_page_faults: stat("pgmajfault", "total_pgmajfault"),
            pids: number("pids", "pids.current", "pids.current")?,
        })
    }

    /// The processes in this cgroup, as this computer numbers them.
    pub(crate) fn processes(&self) -> CriResult<Vec<u32>> {
        let file = self
            .file("pids", "cgroup.procs", "cgroup.procs")
            .ok_or_else(|| CriError::Cgroup("the cgroup of the container is unknown".into()))?;
        let text = std::fs::read_to_string(&file)
            .map_err(|e| CriError::Cgroup(format!("{}: {e}", file.display())))?;
        Ok(text.lines().filter_map(|pid| pid.parse().ok()).collect())
    }
}

/// The value of `key` in a file with one `key value` per line.
fn keyed_value(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == key).then(|| value.trim().parse().ok()).flatten()
    })
}

/// Handle to a container's cgroup. The `tenant_id` segment is part of the
/// canonical path so every container's cgroup tree is hard-isolated by
/// tenant. Mirrors containerd v2.2.3
/// `pkg/cri/server/container_create_linux.go` cgroup path layout, with an
/// additional tenant prefix injected by cave.
#[derive(Debug, Clone)]
pub struct CgroupHandle {
    pub path: PathBuf,
    pub container_id: String,
    pub tenant_id: String,
}

impl CgroupHandle {
    pub fn new(container_id: &str) -> Self {
        Self::with_root(container_id, DEFAULT_TENANT, Path::new(CGROUP_ROOT))
    }

    /// Tenant-scoped handle rooted at an arbitrary cgroup hierarchy root.
    /// On Linux, callers pass `/sys/fs/cgroup`; tests pass a tempdir.
    pub fn with_root(container_id: &str, tenant_id: &str, root: &Path) -> Self {
        Self {
            path: root
                .join(CAVE_CGROUP_PREFIX)
                .join(tenant_id)
                .join(container_id),
            container_id: container_id.to_string(),
            tenant_id: tenant_id.to_string(),
        }
    }
}

/// Create a cgroup v2 directory and apply resource limits.
///
/// On Linux, a hierarchy this process may not write to (not root and no
/// delegated subtree, or a read-only cgroup mount) is tolerated when the
/// container asks for no limits: a warning is logged and the container gets
/// no cgroup of its own. This is the rule of runc's fs2 manager
/// (`libcontainer/cgroups/fs2/fs2.go`, `Manager.Apply`). If any limit is
/// requested the failure is an error, because the limit would not be
/// enforced.
pub fn create_cgroup(container_id: &str, limits: &ResourceLimits) -> CriResult<CgroupHandle> {
    create_cgroup_at(Path::new(CGROUP_ROOT), container_id, limits)
}

/// `create_cgroup` with the hierarchy root as a parameter: `/sys/fs/cgroup`
/// in production, a directory of their own choosing in tests.
fn create_cgroup_at(
    root: &Path,
    container_id: &str,
    limits: &ResourceLimits,
) -> CriResult<CgroupHandle> {
    let handle = CgroupHandle::with_root(container_id, DEFAULT_TENANT, root);

    #[cfg(target_os = "linux")]
    {
        match std::fs::create_dir_all(&handle.path) {
            Ok(()) => apply_limits(&handle, limits)?,
            Err(e) if hierarchy_not_writable(&e) && !requests_any_limit(limits) => {
                tracing::warn!(
                    "cannot create cgroup {}: {} — no limits requested, continuing without a cgroup",
                    handle.path.display(),
                    e
                );
            }
            Err(e) => {
                return Err(CriError::Cgroup(format!(
                    "failed to create cgroup {}: {}",
                    handle.path.display(),
                    e
                )));
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = limits;
        tracing::warn!("cgroups not supported on this OS — resource limits not enforced");
    }

    Ok(handle)
}

/// Whether creating a cgroup failed because this process may not write to
/// the hierarchy: `EACCES` / `EPERM` (not root, subtree not delegated) or
/// `EROFS` (cgroup filesystem mounted read-only, as inside most containers).
#[cfg(target_os = "linux")]
fn hierarchy_not_writable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Whether `apply_limits` would write anything for these limits.
#[cfg(target_os = "linux")]
fn requests_any_limit(limits: &ResourceLimits) -> bool {
    limits.cpu_shares.is_some()
        || limits.cpu_quota.is_some()
        || limits.memory_limit.is_some()
        || limits.pids_limit.is_some()
}

/// Update resource limits on an existing cgroup.
pub fn update_cgroup(handle: &CgroupHandle, limits: &ResourceLimits) -> CriResult<()> {
    apply_limits(handle, limits)
}

/// Remove cgroup directory.
pub fn remove_cgroup(handle: &CgroupHandle) -> CriResult<()> {
    #[cfg(target_os = "linux")]
    {
        if handle.path.exists() {
            std::fs::remove_dir(&handle.path)
                .map_err(|e| CriError::Cgroup(format!("failed to remove cgroup: {}", e)))?;
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = handle;
    }
    Ok(())
}

/// Read current resource usage from cgroup.
pub fn read_stats(handle: &CgroupHandle) -> CriResult<CgroupStats> {
    #[cfg(target_os = "linux")]
    let stats = CgroupStats {
        cpu_usage_usec: read_cpu_stat(&handle.path.join("cpu.stat"), "usage_usec").unwrap_or(0),
        memory_current: read_file_u64(&handle.path.join("memory.current")).unwrap_or(0),
        memory_peak: read_file_u64(&handle.path.join("memory.peak")).unwrap_or(0),
        pids_current: read_file_u64(&handle.path.join("pids.current")).unwrap_or(0),
    };
    #[cfg(not(target_os = "linux"))]
    let stats = {
        let _ = handle;
        CgroupStats::default()
    };

    Ok(stats)
}

/// Read extended cgroup v2 stats including io.stat, user/sys usec, and throttle info.
pub fn read_stats_v2(handle: &CgroupHandle) -> CriResult<crate::models::CgroupStatsV2> {
    #[cfg(target_os = "linux")]
    let stats = {
        let cpu_stat_path = handle.path.join("cpu.stat");
        let (rbytes, wbytes) = read_io_stat(&handle.path.join("io.stat")).unwrap_or((0, 0));
        crate::models::CgroupStatsV2 {
            cpu_usage_usec: read_cpu_stat(&cpu_stat_path, "usage_usec").unwrap_or(0),
            cpu_user_usec: read_cpu_stat(&cpu_stat_path, "user_usec").unwrap_or(0),
            cpu_system_usec: read_cpu_stat(&cpu_stat_path, "system_usec").unwrap_or(0),
            cpu_nr_throttled: read_cpu_stat(&cpu_stat_path, "nr_throttled").unwrap_or(0),

            memory_current: read_file_u64(&handle.path.join("memory.current")).unwrap_or(0),
            memory_peak: read_file_u64(&handle.path.join("memory.peak")).unwrap_or(0),
            memory_swap_current: read_file_u64(&handle.path.join("memory.swap.current"))
                .unwrap_or(0),

            pids_current: read_file_u64(&handle.path.join("pids.current")).unwrap_or(0),
            pids_max_reached: read_pids_events(&handle.path.join("pids.events")).unwrap_or(0),

            io_read_bytes: rbytes,
            io_write_bytes: wbytes,
        }
    };
    #[cfg(not(target_os = "linux"))]
    let stats = {
        let _ = handle;
        crate::models::CgroupStatsV2::default()
    };

    Ok(stats)
}

fn apply_limits(handle: &CgroupHandle, limits: &ResourceLimits) -> CriResult<()> {
    #[cfg(target_os = "linux")]
    {
        if let Some(cpu_shares) = limits.cpu_shares {
            write_file(&handle.path.join("cpu.weight"), &cpu_shares.to_string())?;
        }
        if let Some(cpu_quota) = limits.cpu_quota {
            write_file(
                &handle.path.join("cpu.max"),
                &format!("{} 100000", cpu_quota),
            )?;
        }
        if let Some(mem) = limits.memory_limit {
            write_file(&handle.path.join("memory.max"), &mem.to_string())?;
        }
        if let Some(pids) = limits.pids_limit {
            write_file(&handle.path.join("pids.max"), &pids.to_string())?;
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (handle, limits);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn write_file(path: &std::path::Path, content: &str) -> CriResult<()> {
    std::fs::write(path, content).map_err(|e| {
        crate::error::CriError::Cgroup(format!("write {} failed: {}", path.display(), e))
    })
}

// ─── OS-independent real I/O writers (used by tests + by Linux runtime) ──────
//
// The legacy `apply_limits` is gated behind `#[cfg(target_os = "linux")]` so
// the host kernel's cgroup v2 hierarchy is only touched on Linux. The
// `*_in` variants below take an explicit cgroup root, do real `std::fs::*`
// I/O on every OS, and are what the deeper-002 tests exercise against a
// `tempdir()`.
//
// Cite: containerd v2.2.3 `pkg/cri/server/container_create_linux.go`
// + runc v1.4.2 `libcontainer/cgroups/fs2/{cpu,memory,pids,io}.go` —
// each knob below maps 1:1 to the runc fs2 writer.

/// Materialise the cgroup directory under `root`. Returns the populated
/// handle. Real `mkdir -p` even on macOS / dev hosts — backs the test
/// suite without `#[cfg(target_os = "linux")]` gating.
pub fn create_cgroup_in(
    container_id: &str,
    tenant_id: &str,
    root: &Path,
    limits: &ResourceLimits,
) -> CriResult<CgroupHandle> {
    let handle = CgroupHandle::with_root(container_id, tenant_id, root);
    std::fs::create_dir_all(&handle.path)
        .map_err(|e| CriError::Cgroup(format!("create {} failed: {}", handle.path.display(), e)))?;
    apply_limits_in(&handle, limits)?;
    Ok(handle)
}

/// Apply resource limits by writing real bytes to the cgroup files under
/// `handle.path`. Cite: runc v1.4.2 `libcontainer/cgroups/fs2/cpu.go`
/// `setCpuWeight` + `setCpuMax`, `fs2/memory.go` `setMemory`,
/// `fs2/pids.go` `setPids`.
pub fn apply_limits_in(handle: &CgroupHandle, limits: &ResourceLimits) -> CriResult<()> {
    if let Some(cpu_shares) = limits.cpu_shares {
        write_real(&handle.path.join("cpu.weight"), &cpu_shares.to_string())?;
    }
    if let Some(cpu_quota) = limits.cpu_quota {
        write_real(
            &handle.path.join("cpu.max"),
            &format!("{} 100000", cpu_quota),
        )?;
    }
    if let Some(mem) = limits.memory_limit {
        write_real(&handle.path.join("memory.max"), &mem.to_string())?;
    }
    if let Some(pids) = limits.pids_limit {
        write_real(&handle.path.join("pids.max"), &pids.to_string())?;
    }
    Ok(())
}

/// Move a process into this cgroup by writing its PID to `cgroup.procs`.
/// Cite: runc v1.4.2 `libcontainer/cgroups/fs2/fs2.go` `Apply`.
pub fn attach_pid(handle: &CgroupHandle, pid: u32) -> CriResult<()> {
    write_real(&handle.path.join("cgroup.procs"), &pid.to_string())
}

/// Set a freezer state. Cite: runc v1.4.2 `libcontainer/cgroups/fs2/freezer.go`
/// — accepts `THAWED` / `FROZEN`.
pub fn set_freezer(handle: &CgroupHandle, state: FreezerState) -> CriResult<()> {
    let value = match state {
        FreezerState::Thawed => "0",
        FreezerState::Frozen => "1",
    };
    write_real(&handle.path.join("cgroup.freeze"), value)
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum FreezerState {
    Thawed,
    Frozen,
}

/// Read the canonical cgroup v2 stats from `handle.path` regardless of OS.
/// Cite: containerd `pkg/cri/server/container_stats_list_linux.go` v2.2.3.
pub fn read_stats_in(handle: &CgroupHandle) -> CriResult<crate::models::CgroupStatsV2> {
    let mut stats = crate::models::CgroupStatsV2::default();
    let cpu_stat_path = handle.path.join("cpu.stat");
    stats.cpu_usage_usec = read_cpu_stat_real(&cpu_stat_path, "usage_usec");
    stats.cpu_user_usec = read_cpu_stat_real(&cpu_stat_path, "user_usec");
    stats.cpu_system_usec = read_cpu_stat_real(&cpu_stat_path, "system_usec");
    stats.cpu_nr_throttled = read_cpu_stat_real(&cpu_stat_path, "nr_throttled");

    stats.memory_current = read_u64_real(&handle.path.join("memory.current"));
    stats.memory_peak = read_u64_real(&handle.path.join("memory.peak"));
    stats.memory_swap_current = read_u64_real(&handle.path.join("memory.swap.current"));

    stats.pids_current = read_u64_real(&handle.path.join("pids.current"));
    stats.pids_max_reached = read_pids_events_real(&handle.path.join("pids.events"));

    let (rbytes, wbytes) = read_io_stat_real(&handle.path.join("io.stat"));
    stats.io_read_bytes = rbytes;
    stats.io_write_bytes = wbytes;
    Ok(stats)
}

/// Remove the cgroup directory (and any empty parents we created).
pub fn remove_cgroup_in(handle: &CgroupHandle) -> CriResult<()> {
    if handle.path.exists() {
        std::fs::remove_dir_all(&handle.path).map_err(|e| {
            CriError::Cgroup(format!("remove {} failed: {}", handle.path.display(), e))
        })?;
    }
    Ok(())
}

fn write_real(path: &Path, content: &str) -> CriResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            CriError::Cgroup(format!("ensure parent {} failed: {}", parent.display(), e))
        })?;
    }
    std::fs::write(path, content)
        .map_err(|e| CriError::Cgroup(format!("write {} failed: {}", path.display(), e)))
}

fn read_u64_real(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn read_cpu_stat_real(path: &Path, key: &str) -> u64 {
    let Ok(content) = std::fs::read_to_string(path) else {
        return 0;
    };
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix(&format!("{} ", key)) {
            return rest.trim().parse().unwrap_or(0);
        }
    }
    0
}

fn read_pids_events_real(path: &Path) -> u64 {
    let Ok(content) = std::fs::read_to_string(path) else {
        return 0;
    };
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("max ") {
            return rest.trim().parse().unwrap_or(0);
        }
    }
    0
}

fn read_io_stat_real(path: &Path) -> (u64, u64) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return (0, 0);
    };
    let mut total_r = 0u64;
    let mut total_w = 0u64;
    for line in content.lines() {
        // Format: "<major>:<minor> rbytes=N wbytes=M rios=X wios=Y dbytes=Z dios=W"
        for token in line.split_whitespace().skip(1) {
            if let Some(v) = token.strip_prefix("rbytes=") {
                total_r += v.parse().unwrap_or(0);
            } else if let Some(v) = token.strip_prefix("wbytes=") {
                total_w += v.parse().unwrap_or(0);
            }
        }
    }
    (total_r, total_w)
}

#[cfg(target_os = "linux")]
fn read_file_u64(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Read a `key value` line from cpu.stat.
#[cfg(target_os = "linux")]
fn read_cpu_stat(path: &std::path::Path, key: &str) -> Option<u64> {
    let content = std::fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let mut parts = line.splitn(2, ' ');
        if parts.next()? == key {
            return parts.next()?.trim().parse().ok();
        }
    }
    None
}

/// Parse pids.events for "max" (number of times pids.max was hit).
#[cfg(target_os = "linux")]
fn read_pids_events(path: &std::path::Path) -> Option<u64> {
    let content = std::fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let mut parts = line.splitn(2, ' ');
        if parts.next()? == "max" {
            return parts.next()?.trim().parse().ok();
        }
    }
    None
}

/// Parse io.stat — sum rbytes and wbytes across all devices.
/// Format: `8:0 rbytes=... wbytes=... rios=... wios=... dbytes=... dios=...`
#[cfg(target_os = "linux")]
fn read_io_stat(path: &std::path::Path) -> Option<(u64, u64)> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut total_rbytes = 0u64;
    let mut total_wbytes = 0u64;
    for line in content.lines() {
        // Skip device column
        let fields = line.split_whitespace().skip(1);
        for field in fields {
            if let Some(v) = field.strip_prefix("rbytes=") {
                total_rbytes += v.parse::<u64>().unwrap_or(0);
            } else if let Some(v) = field.strip_prefix("wbytes=") {
                total_wbytes += v.parse::<u64>().unwrap_or(0);
            }
        }
    }
    Some((total_rbytes, total_wbytes))
}

// Non-Linux stubs — defined so that #[cfg(target_os = "linux")] blocks inside
// read_stats_v2 still reference real names at the call site on Linux.
// On macOS/Windows these are never called, so allow dead_code.
#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn read_cpu_stat(_path: &std::path::Path, _key: &str) -> Option<u64> {
    None
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn read_file_u64(_path: &std::path::Path) -> Option<u64> {
    None
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn read_pids_events(_path: &std::path::Path) -> Option<u64> {
    None
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn read_io_stat(_path: &std::path::Path) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cgroup_handle_path() {
        let h = CgroupHandle::new("abc123");
        assert!(h.path.to_string_lossy().contains("cave"));
        assert!(h.path.to_string_lossy().contains("abc123"));
    }

    #[test]
    fn test_read_stats_non_linux() {
        let h = CgroupHandle::new("test");
        let stats = read_stats(&h).unwrap();
        assert_eq!(stats.cpu_usage_usec, 0);
    }

    #[test]
    fn test_cgroup_handle_path_with_hyphens() {
        let id = "abc-def-123-456";
        let h = CgroupHandle::new(id);
        assert!(h.path.to_string_lossy().contains("abc-def-123-456"));
        assert_eq!(h.container_id, id);
    }

    #[test]
    fn test_cgroup_handle_path_structure() {
        let h = CgroupHandle::new("mycontainer");
        let path = h.path.to_string_lossy();
        assert!(path.starts_with("/sys/fs/cgroup"));
        assert!(path.contains("cave"));
        assert!(path.ends_with("mycontainer"));
    }

    #[test]
    fn test_cgroup_handle_empty_id() {
        let h = CgroupHandle::new("");
        // Empty id should still produce a valid path under cave/
        assert!(h.path.to_string_lossy().contains("cave"));
        assert_eq!(h.container_id, "");
    }

    #[test]
    fn an_empty_cgroup_is_removed_from_every_tree() {
        let dir = tempfile::tempdir().unwrap();
        let make = |path: &str| {
            let folder = dir.path().join(path);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        };
        let (memory, pids) = (make("memory/pods/a"), make("pids/pods/a"));
        let used = make("cpu/pods/a/below");
        let other = make("memory/pods/b");
        remove_empty_in(dir.path(), false, "/pods/a");
        assert!(!memory.exists() && !pids.exists() && used.exists() && other.exists());

        let unified = make("pods/a");
        remove_empty_in(dir.path(), true, "/pods/a");
        assert!(!unified.exists());
        // Never anything but the folder that is named.
        for path in ["", "/", "/..", "/pods/../pods/b"] {
            make("pods/b");
            remove_empty_in(dir.path(), true, path);
            assert!(dir.path().join("pods/b").exists(), "{path:?}");
        }
    }

    /// The same numbers in the files of both versions.
    #[test]
    fn usage_is_read_from_either_version() {
        let write = |dir: &Path, files: &[(&str, &str)]| {
            std::fs::create_dir_all(dir).unwrap();
            for (name, content) in files {
                std::fs::write(dir.join(name), content).unwrap();
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let v2 = dir.path().join("unified");
        let stat = "anon 700\nfile 300\ninactive_file 250\npgfault 40\npgmajfault 4\n";
        write(
            &v2,
            &[
                ("memory.current", "1000\n"),
                ("memory.peak", "1500\n"),
                ("memory.swap.current", "10\n"),
                ("memory.stat", stat),
                ("pids.current", "3\n"),
                ("cpu.stat", "usage_usec 5000\nuser_usec 1\n"),
            ],
        );
        let unified = CgroupPaths {
            unified: Some(v2.clone()),
            ..Default::default()
        };
        let v1 = |name: &str| dir.path().join(name);
        // A cgroup of its own is counted without those below it, so the
        // numbers of the whole tree are taken.
        let stat = "rss 1\ninactive_file 1\ntotal_rss 700\ntotal_inactive_file 250\n\
                    total_pgfault 40\ntotal_pgmajfault 4\n";
        write(
            &v1("memory"),
            &[
                ("memory.usage_in_bytes", "1000\n"),
                ("memory.max_usage_in_bytes", "1500\n"),
                ("memory.memsw.usage_in_bytes", "1010\n"),
                ("memory.stat", stat),
            ],
        );
        write(&v1("pids"), &[("pids.current", "3\n")]);
        write(&v1("cpuacct"), &[("cpuacct.usage", "5000999\n")]);
        let names = ["memory", "pids", "cpuacct"];
        let separate = CgroupPaths {
            unified: None,
            controllers: names.map(|name| (name.to_string(), v1(name))).into(),
        };

        for paths in [&unified, &separate] {
            let usage = paths.usage().unwrap();
            assert_eq!(
                usage,
                Usage {
                    cpu_usec: 5000,
                    memory: 1000,
                    memory_peak: 1500,
                    memory_working_set: 750,
                    memory_rss: 700,
                    memory_swap: 10,
                    page_faults: 40,
                    major_page_faults: 4,
                    pids: 3,
                }
            );
        }

        // A cgroup that is gone has no usage, not even none.
        std::fs::remove_dir_all(&v2).unwrap();
        std::fs::remove_dir_all(v1("memory")).unwrap();
        for paths in [&unified, &separate, &CgroupPaths::default()] {
            let why = paths.usage().unwrap_err().to_string();
            assert!(why.contains("memory"), "{why}");
        }
    }

    /// Only the memory and the number of processes have to be there: the
    /// kernel has `memory.peak` since 5.19, and counts swap space only if it
    /// is told to.
    #[test]
    fn usage_does_without_what_older_kernels_do_not_have() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("memory.current"), "1000\n").unwrap();
        std::fs::write(dir.path().join("memory.stat"), "anon 700\n").unwrap();
        std::fs::write(dir.path().join("pids.current"), "3\n").unwrap();
        std::fs::write(dir.path().join("cpu.stat"), "usage_usec 5\n").unwrap();
        let paths = CgroupPaths {
            unified: Some(dir.path().into()),
            ..Default::default()
        };
        let usage = paths.usage().unwrap();
        assert_eq!((usage.memory_peak, usage.memory_swap), (1000, 0));
        assert_eq!(usage.memory_working_set, 1000);
    }

    #[test]
    fn test_create_cgroup_returns_handle() {
        // Not in the tree of this computer, where it would stay.
        let root = tempfile::tempdir().unwrap();
        let limits = ResourceLimits::default();
        let h = create_cgroup_at(root.path(), "create-test-id", &limits).unwrap();
        assert!(h.path.to_string_lossy().contains("create-test-id"));
    }

    #[test]
    fn test_create_cgroup_zero_limits() {
        // On Linux this creates a directory and writes the limit files, so
        // the hierarchy root is a tempdir instead of the host's
        // /sys/fs/cgroup, which a test run is not allowed to write to.
        let root = tempfile::tempdir().unwrap();
        let limits = ResourceLimits {
            cpu_shares: Some(0),
            cpu_quota: Some(0),
            memory_limit: Some(0),
            pids_limit: Some(0),
        };
        let h = create_cgroup_at(root.path(), "zero-limits-id", &limits).unwrap();
        assert_eq!(h.container_id, "zero-limits-id");
        #[cfg(target_os = "linux")]
        assert!(h.path.is_dir());
    }

    #[test]
    fn test_update_cgroup_default_limits() {
        let h = CgroupHandle::new("update-test");
        let limits = ResourceLimits::default();
        assert!(update_cgroup(&h, &limits).is_ok());
    }

    #[test]
    fn test_update_cgroup_all_limits_set() {
        // Limits can only be written to a cgroup that exists, and on Linux
        // they really are written: the handle gets a directory in a tempdir
        // instead of a path under the host's /sys/fs/cgroup.
        let root = tempfile::tempdir().unwrap();
        let h = CgroupHandle::with_root("update-all", DEFAULT_TENANT, root.path());
        std::fs::create_dir_all(&h.path).unwrap();
        let limits = ResourceLimits {
            cpu_shares: Some(1024),
            cpu_quota: Some(50000),
            memory_limit: Some(512 * 1024 * 1024),
            pids_limit: Some(100),
        };
        assert!(update_cgroup(&h, &limits).is_ok());
        #[cfg(target_os = "linux")]
        {
            let read = |file: &str| std::fs::read_to_string(h.path.join(file)).unwrap();
            assert_eq!(read("cpu.weight"), "1024");
            assert_eq!(read("cpu.max"), "50000 100000");
            assert_eq!(read("memory.max"), "536870912");
            assert_eq!(read("pids.max"), "100");
        }
    }

    #[test]
    fn test_remove_cgroup_nonexistent_path() {
        let h = CgroupHandle::new("nonexistent-xyz-999");
        // Should succeed because on non-linux it's a no-op
        // and on linux it checks path.exists() first
        assert!(remove_cgroup(&h).is_ok());
    }

    #[test]
    fn test_read_stats_all_fields_zero_on_non_linux() {
        let h = CgroupHandle::new("stats-zero-test");
        let stats = read_stats(&h).unwrap();
        assert_eq!(stats.cpu_usage_usec, 0);
        assert_eq!(stats.memory_current, 0);
        assert_eq!(stats.memory_peak, 0);
        assert_eq!(stats.pids_current, 0);
    }

    // ── create_cgroup on Linux, hierarchy root injected ──────────────────────
    //
    // `create_cgroup_at` is `create_cgroup` with the hierarchy root as a
    // parameter. None of these tests needs privileges or touches
    // /sys/fs/cgroup, and each gives the same result with and without root.

    /// sysfs refuses mkdir(2) for every caller (EPERM for root, EACCES for
    /// anyone else), which makes it a stand-in for a cgroup hierarchy this
    /// process may not write to. Fails loudly instead of creating
    /// directories somewhere else if /sys is not sysfs.
    #[cfg(target_os = "linux")]
    fn unwritable_hierarchy() -> &'static Path {
        use nix::sys::statfs::{statfs, SYSFS_MAGIC};
        let root = Path::new("/sys/kernel");
        let fs = statfs(root).expect("statfs(/sys/kernel)");
        assert_eq!(
            fs.filesystem_type(),
            SYSFS_MAGIC,
            "/sys/kernel must be on sysfs for this test"
        );
        root
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn create_cgroup_at_creates_the_cgroup_and_writes_the_limits() {
        let root = tempfile::tempdir().unwrap();
        let limits = ResourceLimits {
            cpu_shares: Some(512),
            cpu_quota: Some(50_000),
            memory_limit: Some(256 * 1024 * 1024),
            pids_limit: Some(128),
        };

        let h = create_cgroup_at(root.path(), "ctr-create", &limits).unwrap();

        assert_eq!(h.path, root.path().join("cave/default/ctr-create"));
        assert!(h.path.is_dir());
        let read = |file: &str| std::fs::read_to_string(h.path.join(file)).unwrap();
        assert_eq!(read("cpu.weight"), "512");
        assert_eq!(read("cpu.max"), "50000 100000");
        assert_eq!(read("memory.max"), "268435456");
        assert_eq!(read("pids.max"), "128");
    }

    /// Same rule as runc's fs2 manager (`Manager.Apply`): without permission
    /// to create the cgroup, a container that asks for no limits still
    /// starts; it just has no cgroup of its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn create_cgroup_at_without_limits_tolerates_an_unwritable_hierarchy() {
        let root = unwritable_hierarchy();

        let h = create_cgroup_at(root, "ctr-no-limits", &ResourceLimits::default()).unwrap();

        assert_eq!(h.container_id, "ctr-no-limits");
        assert_eq!(h.path, root.join("cave/default/ctr-no-limits"));
        assert!(!h.path.exists());
    }

    /// A limit that cannot be enforced is an error, never a warning.
    #[cfg(target_os = "linux")]
    #[test]
    fn create_cgroup_at_with_limits_fails_on_an_unwritable_hierarchy() {
        let root = unwritable_hierarchy();
        let limits = ResourceLimits {
            pids_limit: Some(64),
            ..Default::default()
        };

        let err = create_cgroup_at(root, "ctr-limits", &limits).unwrap_err();

        assert!(matches!(err, CriError::Cgroup(_)), "got {err:?}");
        assert!(!root.join("cave").exists());
    }

    /// Only a missing permission is tolerated. Here the hierarchy root is a
    /// regular file, so mkdir fails with ENOTDIR, with or without limits.
    #[cfg(target_os = "linux")]
    #[test]
    fn create_cgroup_at_does_not_tolerate_other_errors() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("hierarchy");
        std::fs::write(&not_a_dir, b"").unwrap();

        let err =
            create_cgroup_at(&not_a_dir, "ctr-enotdir", &ResourceLimits::default()).unwrap_err();

        assert!(matches!(err, CriError::Cgroup(_)), "got {err:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_missing_permission_counts_as_an_unwritable_hierarchy() {
        use nix::libc::{EACCES, EBUSY, EINVAL, ENOENT, ENOSPC, ENOTDIR, EPERM, EROFS};
        let os_error = std::io::Error::from_raw_os_error;

        for errno in [EACCES, EPERM, EROFS] {
            assert!(hierarchy_not_writable(&os_error(errno)), "errno {errno}");
        }
        for errno in [ENOENT, ENOTDIR, ENOSPC, EBUSY, EINVAL] {
            assert!(!hierarchy_not_writable(&os_error(errno)), "errno {errno}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn every_set_limit_counts_as_requested() {
        assert!(!requests_any_limit(&ResourceLimits::default()));

        let one_at_a_time = [
            ResourceLimits {
                cpu_shares: Some(100),
                ..Default::default()
            },
            ResourceLimits {
                cpu_quota: Some(50_000),
                ..Default::default()
            },
            ResourceLimits {
                memory_limit: Some(4096),
                ..Default::default()
            },
            ResourceLimits {
                pids_limit: Some(0),
                ..Default::default()
            },
        ];
        for limits in &one_at_a_time {
            assert!(requests_any_limit(limits), "{limits:?}");
        }
    }

    // ── the cgroups of a container ────────────────────────────────────────────

    /// `/proc/<pid>/cgroup` (cgroups(7)) for one tree, and for one tree per
    /// controller with the new one next to them.
    #[test]
    fn the_cgroups_of_a_process_are_found_in_either_version() {
        let v2 = CgroupPaths::parse("0::/cave/default/x\n", true);
        assert_eq!(v2.unified, Some("/sys/fs/cgroup/cave/default/x".into()));
        assert!(v2.controllers.is_empty());

        let v1 = CgroupPaths::parse(
            "12:cpu,cpuacct:/cave/x\n4:memory:/cave/x\n1:name=systemd:/cave/x\n0::/cave/x\n",
            false,
        );
        assert_eq!(v1.unified, None);
        let at = |name: &str| v1.controllers[name].to_str().unwrap().to_string();
        assert_eq!(at("cpuacct"), "/sys/fs/cgroup/cpuacct/cave/x");
        assert_eq!(at("memory"), "/sys/fs/cgroup/memory/cave/x");
        assert_eq!(v1.controllers.len(), 3);

        // Seen from another namespace the way leads up and out.
        let outside = CgroupPaths::parse("0::/../../x\n", true);
        assert_eq!(outside, CgroupPaths::default());
    }

    #[test]
    fn processes_that_were_ended_for_memory_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let v2 = CgroupPaths {
            unified: Some(dir.path().to_path_buf()),
            controllers: Default::default(),
        };
        assert_eq!(v2.oom_kills(), None, "unknown is not zero");
        std::fs::write(
            dir.path().join("memory.events"),
            "low 0\nhigh 0\nmax 12\noom 3\noom_kill 2\noom_group_kill 0\n",
        )
        .unwrap();
        assert_eq!(v2.oom_kills(), Some(2));
        let v1 = CgroupPaths {
            unified: None,
            controllers: [("memory".to_string(), dir.path().to_path_buf())].into(),
        };
        std::fs::write(
            dir.path().join("memory.oom_control"),
            "oom_kill_disable 0\nunder_oom 0\noom_kill 1\n",
        )
        .unwrap();
        assert_eq!(v1.oom_kills(), Some(1));
    }

    // ── v2 stats ──────────────────────────────────────────────────────────────

    #[test]
    fn read_stats_v2_all_zero_on_non_linux() {
        let h = CgroupHandle::new("v2-zero-test");
        let stats = read_stats_v2(&h).unwrap();
        assert_eq!(stats.cpu_usage_usec, 0);
        assert_eq!(stats.cpu_user_usec, 0);
        assert_eq!(stats.cpu_system_usec, 0);
        assert_eq!(stats.cpu_nr_throttled, 0);
        assert_eq!(stats.memory_current, 0);
        assert_eq!(stats.memory_peak, 0);
        assert_eq!(stats.memory_swap_current, 0);
        assert_eq!(stats.pids_current, 0);
        assert_eq!(stats.pids_max_reached, 0);
        assert_eq!(stats.io_read_bytes, 0);
        assert_eq!(stats.io_write_bytes, 0);
    }

    #[test]
    fn read_stats_v2_returns_ok() {
        let h = CgroupHandle::new("v2-ok-test");
        assert!(read_stats_v2(&h).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_cpu_stat_from_file() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cpu.stat");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "usage_usec 123456").unwrap();
        writeln!(f, "user_usec 80000").unwrap();
        writeln!(f, "system_usec 43456").unwrap();
        writeln!(f, "nr_periods 100").unwrap();
        writeln!(f, "nr_throttled 5").unwrap();
        assert_eq!(read_cpu_stat(&path, "usage_usec"), Some(123456));
        assert_eq!(read_cpu_stat(&path, "user_usec"), Some(80000));
        assert_eq!(read_cpu_stat(&path, "nr_throttled"), Some(5));
        assert_eq!(read_cpu_stat(&path, "missing_key"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_io_stat_from_file() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("io.stat");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            "8:0 rbytes=1024 wbytes=2048 rios=10 wios=20 dbytes=0 dios=0"
        )
        .unwrap();
        writeln!(
            f,
            "8:16 rbytes=512 wbytes=256 rios=5 wios=3 dbytes=0 dios=0"
        )
        .unwrap();
        let (r, w) = read_io_stat(&path).unwrap();
        assert_eq!(r, 1536); // 1024 + 512
        assert_eq!(w, 2304); // 2048 + 256
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_pids_events_from_file() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pids.events");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "max 3").unwrap();
        assert_eq!(read_pids_events(&path), Some(3));
    }
}
