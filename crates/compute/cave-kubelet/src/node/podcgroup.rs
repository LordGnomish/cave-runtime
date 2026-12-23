// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The cgroup of a pod, below that of its QoS class. The containers are in
//! cgroups of their own below it, which the OCI runtime makes.
//!
//! The names are those of the kubelet with the driver `cgroupfs`:
//! `/kubepods/burstable/pod<uid>`, and pods of the class `Guaranteed`
//! directly in `/kubepods`.

use super::compute::Limits;
use nix::sys::statfs::{statfs, CGROUP2_SUPER_MAGIC};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ROOT: &str = "/sys/fs/cgroup";
/// The controllers a pod is limited and measured with.
const V1: [&str; 6] = ["cpu", "cpuacct", "memory", "pids", "blkio", "devices"];
const V2: [&str; 4] = ["cpu", "memory", "pids", "io"];
const PERIOD: u32 = 100_000;

pub fn is_v2() -> bool {
    statfs(ROOT).is_ok_and(|fs| fs.filesystem_type() == CGROUP2_SUPER_MAGIC)
}

/// The cgroup of the pod `uid` below `root`.
pub fn path(root: &str, class: &str, uid: &str) -> String {
    match class {
        "Guaranteed" => format!("{root}/pod{uid}"),
        class => format!("{root}/{}/pod{uid}", class.to_lowercase()),
    }
}

/// The folders of `path`, one for each tree there is.
pub fn folders(path: &str) -> Vec<(&'static str, PathBuf)> {
    let path = path.trim_start_matches('/');
    match is_v2() {
        true => vec![("", Path::new(ROOT).join(path))],
        false => {
            let trees = V1.iter().map(|name| (*name, Path::new(ROOT).join(name)));
            // Some controllers can be missing, and some share a tree.
            let trees = trees.filter(|(_, tree)| tree.join("cgroup.procs").exists());
            trees.map(|(name, tree)| (name, tree.join(path))).collect()
        }
    }
}

fn write(folder: &Path, file: &str, value: impl ToString) -> io::Result<()> {
    let path = folder.join(file);
    std::fs::write(&path, value.to_string())
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

pub fn make(path: &str, limits: &Limits) -> io::Result<()> {
    for (controller, folder) in folders(path) {
        std::fs::create_dir_all(&folder)?;
        if controller.is_empty() {
            hand_down(path)?;
            write_v2(&folder, limits)?;
        } else {
            write_v1(controller, &folder, limits)?;
        }
    }
    Ok(())
}

fn write_v1(controller: &str, folder: &Path, limits: &Limits) -> io::Result<()> {
    match controller {
        "cpu" => {
            write(folder, "cpu.shares", limits.cpu_shares)?;
            if folder.join("cpu.cfs_quota_us").exists() {
                write(folder, "cpu.cfs_period_us", PERIOD)?;
                write(folder, "cpu.cfs_quota_us", limits.cpu_quota.unwrap_or(-1))?;
            }
        }
        "memory" => {
            if let Some(memory) = limits.memory {
                write(folder, "memory.limit_in_bytes", memory)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The controllers have to be allowed in every cgroup above.
fn hand_down(path: &str) -> io::Result<()> {
    let mut folder = PathBuf::from(ROOT);
    for name in path.trim_start_matches('/').split('/') {
        let there = std::fs::read_to_string(folder.join("cgroup.controllers"))?;
        for controller in V2
            .iter()
            .filter(|c| there.split_whitespace().any(|t| t == **c))
        {
            write(&folder, "cgroup.subtree_control", format!("+{controller}"))?;
        }
        folder.push(name);
    }
    Ok(())
}

fn write_v2(folder: &Path, limits: &Limits) -> io::Result<()> {
    let is_there = |name: &str| folder.join(name).exists();
    if is_there("cpu.weight") {
        // From 2..262144 to 1..10000, as runc does it for the containers.
        let weight = 1 + (limits.cpu_shares.max(2) - 2) * 9999 / 262_142;
        write(folder, "cpu.weight", weight)?;
        let quota = limits
            .cpu_quota
            .map_or("max".into(), |quota| quota.to_string());
        write(folder, "cpu.max", format!("{quota} {PERIOD}"))?;
    }
    if is_there("memory.max") {
        let memory = limits
            .memory
            .map_or("max".into(), |memory| memory.to_string());
        write(folder, "memory.max", memory)?;
    }
    Ok(())
}

/// Remove the cgroup of a pod with all that is left in it. No process may be
/// in there; one that is just ending is waited for.
///
/// On v1 the OCI runtime puts a container into every tree there is, so it is
/// looked for in all of them.
pub fn remove(path: &str) -> io::Result<()> {
    let mut trees = vec![PathBuf::from(ROOT)];
    if !is_v2() {
        let entries = std::fs::read_dir(ROOT)?;
        trees = entries
            .map(|tree| Ok(tree?.path()))
            .collect::<io::Result<_>>()?;
    }
    for folder in trees
        .iter()
        .map(|tree| tree.join(path.trim_start_matches('/')))
    {
        let begin = Instant::now();
        while let Err(e) = remove_tree(&folder) {
            if begin.elapsed() > Duration::from_secs(5) {
                return Err(io::Error::new(
                    e.kind(),
                    format!("{}: {e}", folder.display()),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

fn remove_tree(folder: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_tree(&entry.path())?;
        }
    }
    std::fs::remove_dir(folder)
}

/// What a cgroup uses, with everything below it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Used {
    pub cpu_nanos: u64,
    pub memory: u64,
    pub working_set: u64,
    pub rss: u64,
    pub page_faults: u64,
    pub major_page_faults: u64,
    pub processes: u64,
}

/// Measure the cgroup `path`; `None` if it is not there.
pub fn used(path: &str) -> Option<Used> {
    let folders = folders(path);
    let folder = |controller: &str| {
        let found = folders
            .iter()
            .find(|(name, _)| name.is_empty() || *name == controller);
        found.map(|(_, folder)| folder.clone())
    };
    let read = |controller: &str, v2: &str, v1: &str| {
        let name = if is_v2() { v2 } else { v1 };
        std::fs::read_to_string(folder(controller)?.join(name)).ok()
    };
    let number = |text: String| text.trim().parse::<u64>().ok();
    let member = |text: &str, key: &str| {
        text.lines()
            .find_map(|line| {
                line.strip_prefix(key)?
                    .strip_prefix(' ')?
                    .trim()
                    .parse()
                    .ok()
            })
            .unwrap_or(0u64)
    };
    let memory = read("memory", "memory.current", "memory.usage_in_bytes").and_then(number);
    let stat = read("memory", "memory.stat", "memory.stat").unwrap_or_default();
    let v2 = is_v2();
    let of = |new: &str, old: &str| member(&stat, if v2 { new } else { old });
    let cpu = read("cpuacct", "cpu.stat", "cpuacct.usage")?;
    let memory = memory.unwrap_or(0);
    Some(Used {
        cpu_nanos: match v2 {
            true => member(&cpu, "usage_usec") * 1000,
            false => number(cpu)?,
        },
        memory,
        working_set: memory.saturating_sub(of("inactive_file", "total_inactive_file")),
        rss: of("anon", "total_rss"),
        page_faults: of("pgfault", "total_pgfault"),
        major_page_faults: of("pgmajfault", "total_pgmajfault"),
        processes: read("pids", "pids.current", "pids.current")
            .and_then(number)
            .unwrap_or(0),
    })
}
