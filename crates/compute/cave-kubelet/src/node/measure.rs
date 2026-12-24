// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What this computer is and has, measured.

use super::compute::Amounts;
use std::net::{IpAddr, UdpSocket};
use std::path::Path;
use std::sync::Mutex;

fn read(path: &str) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.trim().to_string()
}

/// A line `<name>: <number> kB` of `/proc/meminfo`, in bytes.
fn memory_line(name: &str) -> Option<u64> {
    let text = read("/proc/meminfo");
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
    let number: u64 = line.trim().trim_end_matches(" kB").parse().ok()?;
    Some(number * 1024)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
}

pub fn memory() -> Memory {
    Memory {
        total: memory_line("MemTotal").unwrap_or(0),
        available: memory_line("MemAvailable").unwrap_or(0),
    }
}

pub fn processors() -> u64 {
    let text = read("/proc/cpuinfo");
    let lines = text.lines().filter(|line| line.starts_with("processor"));
    (lines.count() as u64).max(1)
}

/// The time all processors worked since the start, in nanoseconds.
pub fn processor_time() -> Option<u64> {
    let text = read("/proc/stat");
    let line = text.lines().next()?.strip_prefix("cpu ")?;
    let ticks: Vec<u64> = line
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    // user, nice, system, idle, iowait, irq, softirq, steal
    let busy: u64 = [0, 1, 2, 5, 6, 7]
        .iter()
        .filter_map(|n| ticks.get(*n))
        .sum();
    // The kernel counts in hundredths of a second for programs.
    Some(busy * 10_000_000)
}

/// A file system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Disk {
    pub size: u64,
    pub available: u64,
    pub inodes: u64,
    pub inodes_free: u64,
}

impl Disk {
    pub fn used(&self) -> u64 {
        self.size.saturating_sub(self.available)
    }
}

/// The file system `path` is on.
pub fn disk(path: &Path) -> Option<Disk> {
    // Before the folder is made it is that of the one above.
    let there = path.ancestors().find(|path| path.exists())?;
    let found = rustix::fs::statvfs(there).ok()?;
    Some(Disk {
        size: found.f_blocks * found.f_frsize,
        available: found.f_bavail * found.f_frsize,
        inodes: found.f_files,
        inodes_free: found.f_favail,
    })
}

/// Processes and threads, and how many there can be.
pub fn processes() -> (u64, u64) {
    let load = read("/proc/loadavg");
    let there = load
        .split_whitespace()
        .nth(3)
        .and_then(|part| part.split_once('/'));
    let there = there.and_then(|(_, all)| all.parse().ok()).unwrap_or(0);
    let most = ["/proc/sys/kernel/pid_max", "/proc/sys/kernel/threads-max"];
    let most = most.iter().filter_map(|path| read(path).parse().ok()).min();
    (there, most.unwrap_or(u64::MAX))
}

/// The addresses this computer would use to reach others, one per family.
/// Nothing is sent for that.
pub fn addresses() -> Vec<IpAddr> {
    let to = [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")];
    let found = to.iter().filter_map(|(from, to)| {
        let socket = UdpSocket::bind(from).ok()?;
        socket.connect(to).ok()?;
        Some(socket.local_addr().ok()?.ip())
    });
    found
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .collect()
}

/// The addresses of this node. A node can begin before it has one, so they
/// are looked for until there are some.
pub struct Addresses {
    known: Mutex<Vec<IpAddr>>,
    look: Box<dyn Fn() -> Vec<IpAddr> + Send + Sync>,
}

impl Addresses {
    /// Those that are `given`, or else what `look` finds.
    pub fn new(given: Vec<IpAddr>, look: impl Fn() -> Vec<IpAddr> + Send + Sync + 'static) -> Self {
        Self {
            known: Mutex::new(given),
            look: Box::new(look),
        }
    }

    pub fn get(&self) -> Vec<IpAddr> {
        let mut known = self.known.lock().unwrap_or_else(|p| p.into_inner());
        if known.is_empty() {
            *known = (self.look)();
        }
        known.clone()
    }
}

/// Let this program have as many files open as it may, and say how many that
/// are. Those of a service are often few unless it asks for more.
pub fn open_files() -> u64 {
    use nix::sys::resource::{getrlimit, setrlimit, Resource::RLIMIT_NOFILE};
    let Ok((now, most)) = getrlimit(RLIMIT_NOFILE) else {
        return 1024;
    };
    match setrlimit(RLIMIT_NOFILE, most, most) {
        Ok(()) => most,
        Err(_) => now,
    }
}

/// What pods can use, in the names of Kubernetes.
pub fn capacity(root: &Path, max_pods: i64) -> Amounts {
    let amount = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let mut found = Amounts::new();
    found.insert("cpu".into(), amount(processors() * 1000));
    found.insert("memory".into(), amount(memory().total));
    found.insert("pods".into(), max_pods);
    if let Some(disk) = disk(root) {
        found.insert("ephemeral-storage".into(), amount(disk.size));
    }
    found
}

pub fn host_name() -> String {
    let name = nix::unistd::gethostname().ok();
    let name = name.and_then(|name| name.into_string().ok());
    name.unwrap_or_default().to_lowercase()
}

pub fn architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "powerpc64" => "ppc64le",
        other => other,
    }
}

/// `nodeInfo` of a node, without the version of the OCI runtime.
pub fn node_info() -> serde_json::Value {
    let os = read("/etc/os-release");
    let os = os
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="));
    let machine = read("/etc/machine-id");
    let system = read("/sys/class/dmi/id/product_uuid");
    serde_json::json!({
        "machineID": machine,
        "systemUUID": if system.is_empty() { &machine } else { &system },
        "bootID": read("/proc/sys/kernel/random/boot_id"),
        "kernelVersion": read("/proc/sys/kernel/osrelease"),
        "osImage": os.unwrap_or("Linux").trim_matches('"'),
        "operatingSystem": "linux",
        "architecture": architecture(),
        "kubeletVersion": VERSION,
        "kubeProxyVersion": "",
        "containerRuntimeVersion": "",
    })
}

/// The version of Kubernetes whose behaviour this follows, and this program.
pub const VERSION: &str = concat!("v1.36.0+cave.", env!("CARGO_PKG_VERSION"));
