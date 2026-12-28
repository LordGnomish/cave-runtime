// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! OCI runtime spec (config.json) generation.
//!
//! Produces the JSON spec passed to runc/crun.  Follows the OCI Runtime
//! Specification: <https://github.com/opencontainers/runtime-spec/blob/main/config.md>

use crate::error::{CriError, CriResult};
use crate::models::{
    ContainerSpec, Mount, MountType, NetworkMode, ResourceLimits, SeccompProfile, SecurityContext,
};
use crate::seccomp::default_profile;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ── Top-level spec ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciSpec {
    #[serde(rename = "ociVersion")]
    pub oci_version: String,
    pub process: OciProcess,
    pub root: OciRoot,
    pub hostname: String,
    pub mounts: Vec<OciMount>,
    pub linux: OciLinux,
    pub annotations: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciProcess {
    pub terminal: bool,
    pub user: OciUser,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub cwd: String,
    pub capabilities: OciCapabilities,
    #[serde(rename = "noNewPrivileges")]
    pub no_new_privileges: bool,
    pub rlimits: Vec<OciRlimit>,
    /// How early the kernel ends it when memory runs out, from -1000 to
    /// 1000. Without a value it would have that of its parent.
    #[serde(
        rename = "oomScoreAdj",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub oom_score_adj: Option<i32>,
    #[serde(
        rename = "apparmorProfile",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub apparmor_profile: Option<String>,
    #[serde(
        rename = "selinuxLabel",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub selinux_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciUser {
    pub uid: u32,
    pub gid: u32,
    #[serde(
        rename = "additionalGids",
        skip_serializing_if = "Vec::is_empty",
        default
    )]
    pub additional_gids: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciCapabilities {
    pub bounding: Vec<String>,
    pub effective: Vec<String>,
    pub permitted: Vec<String>,
    pub ambient: Vec<String>,
    pub inheritable: Vec<String>,
}

impl OciCapabilities {
    fn default_container() -> Self {
        let caps = [
            "CAP_AUDIT_WRITE",
            "CAP_CHOWN",
            "CAP_DAC_OVERRIDE",
            "CAP_FOWNER",
            "CAP_FSETID",
            "CAP_KILL",
            "CAP_MKNOD",
            "CAP_NET_BIND_SERVICE",
            "CAP_NET_RAW",
            "CAP_SETFCAP",
            "CAP_SETGID",
            "CAP_SETPCAP",
            "CAP_SETUID",
            "CAP_SYS_CHROOT",
        ];
        Self::of(caps.map(String::from).to_vec())
    }

    /// `caps` for root in the container, and for whoever becomes root in it.
    /// Another user has none: `ambient` and `inheritable` would hand them
    /// on, and stay empty as in containerd (`WithoutAmbientCaps`).
    fn of(caps: Vec<String>) -> Self {
        Self {
            bounding: caps.clone(),
            effective: caps.clone(),
            permitted: caps,
            ambient: vec![],
            inheritable: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciRlimit {
    #[serde(rename = "type")]
    pub kind: String,
    pub hard: u64,
    pub soft: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciRoot {
    pub path: String,
    pub readonly: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciMount {
    pub destination: String,
    #[serde(rename = "type")]
    pub mount_type: String,
    pub source: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciLinux {
    pub namespaces: Vec<OciNamespace>,
    pub resources: OciResources,
    #[serde(rename = "seccomp")]
    pub seccomp: Option<OciSeccomp>,
    #[serde(rename = "maskedPaths")]
    pub masked_paths: Vec<String>,
    #[serde(rename = "readonlyPaths")]
    pub readonly_paths: Vec<String>,
    #[serde(rename = "cgroupsPath")]
    pub cgroups_path: String,
    /// Devices in `/dev` besides those every container has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<OciDevice>,
    /// Whether mounts of the container are seen outside, and the other way.
    #[serde(
        rename = "rootfsPropagation",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub rootfs_propagation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciDevice {
    pub path: String,
    /// `c` or `b`.
    #[serde(rename = "type")]
    pub kind: String,
    pub major: i64,
    pub minor: i64,
    #[serde(rename = "fileMode")]
    pub file_mode: u32,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciNamespace {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// What is not limited is left out: an empty object could be read as a
/// limit of zero.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OciResources {
    #[serde(default, skip_serializing_if = "is_default")]
    pub cpu: OciCpu,
    #[serde(default, skip_serializing_if = "is_default")]
    pub memory: OciMemory,
    #[serde(default, skip_serializing_if = "is_default")]
    pub pids: OciPids,
    /// Which devices may be used, on top of those every container has. The
    /// rules count from first to last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<OciDeviceRule>,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciDeviceRule {
    pub allow: bool,
    /// `r`, `w` and `m` (mknod). Without type and numbers for all devices.
    pub access: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OciCpu {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shares: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub period: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OciMemory {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OciPids {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciSeccomp {
    #[serde(rename = "defaultAction")]
    pub default_action: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    #[serde(default)]
    pub syscalls: Vec<OciSyscall>,
    /// What a profile from a file has besides, such as `flags`.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciSyscall {
    pub names: Vec<String>,
    pub action: String,
    /// The error number for `SCMP_ACT_ERRNO`; `EPERM` if there is none.
    #[serde(rename = "errnoRet", default, skip_serializing_if = "Option::is_none")]
    pub errno_ret: Option<u32>,
    /// Conditions that all have to hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<OciSeccompArg>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciSeccompArg {
    pub index: u32,
    pub value: u64,
    #[serde(rename = "valueTwo", default)]
    pub value_two: u64,
    pub op: String,
}

// ── Default system mounts (same as containerd / Docker) ──────────────────────

fn default_mounts() -> Vec<OciMount> {
    vec![
        OciMount {
            destination: "/proc".into(),
            mount_type: "proc".into(),
            source: "proc".into(),
            options: vec!["nosuid".into(), "noexec".into(), "nodev".into()],
        },
        OciMount {
            destination: "/dev".into(),
            mount_type: "tmpfs".into(),
            source: "tmpfs".into(),
            options: vec![
                "nosuid".into(),
                "strictatime".into(),
                "mode=755".into(),
                "size=65536k".into(),
            ],
        },
        OciMount {
            destination: "/dev/pts".into(),
            mount_type: "devpts".into(),
            source: "devpts".into(),
            options: vec![
                "nosuid".into(),
                "noexec".into(),
                "newinstance".into(),
                "ptmxmode=0666".into(),
                "mode=0620".into(),
                "gid=5".into(),
            ],
        },
        OciMount {
            destination: "/dev/shm".into(),
            mount_type: "tmpfs".into(),
            source: "shm".into(),
            options: vec![
                "nosuid".into(),
                "noexec".into(),
                "nodev".into(),
                "mode=1777".into(),
                "size=65536k".into(),
            ],
        },
        OciMount {
            destination: "/dev/mqueue".into(),
            mount_type: "mqueue".into(),
            source: "mqueue".into(),
            options: vec!["nosuid".into(), "noexec".into(), "nodev".into()],
        },
        OciMount {
            destination: "/sys".into(),
            mount_type: "sysfs".into(),
            source: "sysfs".into(),
            options: vec![
                "nosuid".into(),
                "noexec".into(),
                "nodev".into(),
                "ro".into(),
            ],
        },
        // `cgroup` stands for either version: the runtime shows the container
        // its own part of what the computer has.
        OciMount {
            destination: "/sys/fs/cgroup".into(),
            mount_type: "cgroup".into(),
            source: "cgroup".into(),
            options: vec![
                "nosuid".into(),
                "noexec".into(),
                "nodev".into(),
                "relatime".into(),
                "ro".into(),
            ],
        },
    ]
}

// ── Builder ───────────────────────────────────────────────────────────────────

/// Generate an OCI runtime spec from a container spec + merged rootfs path.
///
/// This is the specification of an ordinary container. What the image and
/// the pod say comes on top of it: the crate puts both together when a
/// container is created.
pub fn generate(spec: &ContainerSpec, rootfs: &PathBuf, container_id: &str) -> OciSpec {
    let args = build_args(spec);
    let env = build_env(spec);
    let cwd = spec.working_dir.clone().unwrap_or_else(|| "/".into());

    let mut mounts = default_mounts();
    for m in &spec.mounts {
        mounts.push(user_mount(m));
    }
    let capabilities = OciCapabilities::default_container();
    let seccomp = default_profile(&capabilities.bounding);

    OciSpec {
        oci_version: "1.0.2-dev".into(),
        process: OciProcess {
            terminal: false,
            user: OciUser {
                uid: 0,
                gid: 0,
                additional_gids: vec![],
            },
            args,
            env,
            cwd,
            capabilities,
            no_new_privileges: true,
            // The soft limit is one that `select(2)` can live with. Programs
            // that need more files raise it up to the hard one.
            rlimits: vec![OciRlimit {
                kind: "RLIMIT_NOFILE".into(),
                hard: 524_288,
                soft: 1024,
            }],
            oom_score_adj: None,
            apparmor_profile: None,
            selinux_label: None,
        },
        root: OciRoot {
            path: rootfs.to_string_lossy().into_owned(),
            readonly: false,
        },
        hostname: spec
            .hostname
            .clone()
            .unwrap_or_else(|| container_id[..12.min(container_id.len())].to_string()),
        mounts,
        linux: OciLinux {
            namespaces: namespaces(&spec.network_mode),
            resources: OciResources {
                // Nothing but null, zero, random and the like, which the
                // runtime adds itself.
                devices: vec![OciDeviceRule {
                    allow: false,
                    access: "rwm".into(),
                }],
                ..limits(&spec.resources)
            },
            seccomp: Some(seccomp),
            masked_paths: masked_paths(Path::new("/sys/devices/system/cpu")),
            readonly_paths: vec![
                "/proc/bus".into(),
                "/proc/fs".into(),
                "/proc/irq".into(),
                "/proc/sys".into(),
                "/proc/sysrq-trigger".into(),
            ],
            cgroups_path: format!("/cave/{}", container_id),
            devices: vec![],
            rootfs_propagation: None,
        },
        annotations: HashMap::new(),
    }
}

/// What tells about the computer and not about the container, as in
/// containerd (`pkg/oci/spec.go`) and Docker (`daemon/pkg/oci/defaults.go`).
/// `cpus` is the folder with one folder for each processor.
fn masked_paths(cpus: &Path) -> Vec<String> {
    let mut masked = [
        "/proc/acpi",
        "/proc/asound",
        "/proc/interrupts",
        "/proc/kcore",
        "/proc/keys",
        "/proc/latency_stats",
        "/proc/timer_list",
        "/proc/timer_stats",
        "/proc/sched_debug",
        "/proc/scsi",
        "/sys/devices/virtual/powercap",
        "/sys/firmware",
    ]
    .map(String::from)
    .to_vec();
    // How often each processor was too hot. Not every computer counts it.
    let folders = std::fs::read_dir(cpus).into_iter().flatten().flatten();
    let mut numbers: Vec<u32> = folders
        .filter_map(|cpu| cpu.file_name().to_str()?.strip_prefix("cpu")?.parse().ok())
        .collect();
    numbers.sort_unstable();
    for number in numbers {
        let counters = cpus.join(format!("cpu{number}/thermal_throttle"));
        if counters.is_dir() {
            masked.push(counters.display().to_string());
        }
    }
    masked
}

/// The limits of a container in the words of the specification.
pub(crate) fn limits(limits: &ResourceLimits) -> OciResources {
    OciResources {
        cpu: OciCpu {
            shares: limits.cpu_shares,
            quota: limits.cpu_quota,
            period: limits.cpu_quota.map(|_| 100_000),
        },
        memory: OciMemory {
            limit: limits.memory_limit.map(|v| v as i64),
            swap: None,
        },
        pids: OciPids {
            limit: limits.pids_limit.map(|v| v as i64),
        },
        devices: vec![],
    }
}

/// The namespaces of a container. Its network is one of its own, in which
/// there is nothing but a loopback interface, or with `Host` that of the
/// computer. A network that pods share does not exist yet, so `Bridge` and
/// `None` are the same here.
fn namespaces(network: &NetworkMode) -> Vec<OciNamespace> {
    let mut kinds = vec!["pid", "ipc", "uts", "mount"];
    if !matches!(network, NetworkMode::Host) {
        kinds.push("network");
    }
    // Where there is one tree of cgroups, a container sees its own part.
    if crate::cgroup::is_unified() {
        kinds.push("cgroup");
    }
    kinds
        .into_iter()
        .map(|kind| OciNamespace {
            kind: kind.into(),
            path: None,
        })
        .collect()
}

/// Write config.json to container bundle directory.
pub fn write(spec: &OciSpec, bundle_dir: &PathBuf) -> std::io::Result<()> {
    let path = bundle_dir.join("config.json");
    let json = serde_json::to_string_pretty(spec)?;
    std::fs::write(path, json)
}

fn build_args(spec: &ContainerSpec) -> Vec<String> {
    let mut args = spec.command.clone();
    args.extend(spec.args.clone());
    if args.is_empty() {
        args.push("/bin/sh".into());
    }
    args
}

fn build_env(spec: &ContainerSpec) -> Vec<String> {
    let mut env: Vec<String> = spec
        .env
        .iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect();
    // Always inject PATH if not set
    if !env.iter().any(|e| e.starts_with("PATH=")) {
        env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    }
    // The map has no order of its own.
    env.sort();
    env
}

fn user_mount(m: &Mount) -> OciMount {
    let (mount_type, mut options) = match m.mount_type {
        MountType::Bind => ("bind".to_string(), vec!["rbind".to_string()]),
        MountType::Tmpfs => (
            "tmpfs".to_string(),
            vec!["nosuid".to_string(), "noexec".to_string()],
        ),
        MountType::Volume => ("bind".to_string(), vec!["rbind".to_string()]),
    };
    // Translate CRI mount propagation → OCI options. Cite: containerd v2.2.3
    // `pkg/cri/server/container_create_linux.go` (mount propagation map).
    let prop = match m.propagation {
        crate::models::MountPropagation::Private => "rprivate",
        crate::models::MountPropagation::HostToContainer => "rslave",
        crate::models::MountPropagation::Bidirectional => "rshared",
    };
    options.push(prop.into());
    if m.read_only {
        options.push("ro".into());
    }
    OciMount {
        destination: m.destination.to_string_lossy().into_owned(),
        mount_type,
        source: m.source.to_string_lossy().into_owned(),
        options,
    }
}

// ─── Volume + security context injectors (deeper-002) ───────────────────────
//
// Cite: containerd v2.2.3
// `pkg/cri/server/container_create_linux.go::generateContainerMounts` and
// `pkg/cri/server/container_create_linux.go::setOCISecurityContext`.

/// Append/replace user mounts on an already-rendered OCI spec. Existing
/// default mounts (proc/sys/dev/...) are preserved; user-supplied mounts
/// are appended in the order given. If a user mount has the same
/// `destination` as a default mount, the user mount wins (last-write-wins
/// at runtime as well).
pub fn apply_volume_mounts(spec: &mut OciSpec, user_mounts: &[Mount]) {
    for m in user_mounts {
        let dest = m.destination.to_string_lossy().into_owned();
        spec.mounts.retain(|existing| existing.destination != dest);
        spec.mounts.push(user_mount(m));
    }
}

/// Fold a CRI [`SecurityContext`] into the OCI spec. Mirrors the per-knob
/// translation in containerd v2.2.3
/// `pkg/cri/server/container_create_linux.go::setOCISecurityContext` and
/// runc v1.4.2 `libcontainer/specconv/spec_linux.go`.
///
/// "All capabilities" are all that Linux knows. A container that is really
/// started gets of them what this program has itself.
pub fn apply_security_context(spec: &mut OciSpec, sec: &SecurityContext) {
    apply_security_context_with(spec, sec, &full_capability_set());
}

/// The same with `all` as "all capabilities": nobody can give more than he
/// has. The runtimes refuse a container that asks for more, so containerd
/// takes its own as well (`WithAllCurrentCapabilities`). A capability that
/// is asked for by its name is left to the runtime, which says if it cannot
/// give it.
pub(crate) fn apply_security_context_with(
    spec: &mut OciSpec,
    sec: &SecurityContext,
    all: &[String],
) {
    if let Some(uid) = sec.run_as_user {
        spec.process.user.uid = uid;
    }
    if let Some(gid) = sec.run_as_group {
        spec.process.user.gid = gid;
    }
    if !sec.supplemental_groups.is_empty() {
        spec.process.user.additional_gids = sec.supplemental_groups.clone();
    }

    spec.root.readonly = sec.readonly_rootfs;
    spec.process.no_new_privileges = !sec.allow_privilege_escalation;

    // Privileged → grant all capabilities; clear masked/readonly paths
    // and seccomp so the container can introspect /proc and /sys freely.
    if sec.privileged {
        spec.process.capabilities = OciCapabilities::of(all.to_vec());
        spec.linux.masked_paths.clear();
        spec.linux.readonly_paths.clear();
        spec.linux.seccomp = None;
        // It may gain what it has anyway.
        spec.process.no_new_privileges = false;
        spec.linux.resources.devices = vec![OciDeviceRule {
            allow: true,
            access: "rwm".into(),
        }];
        spec.linux.devices = host_devices();
        for mount in &mut spec.mounts {
            if matches!(mount.destination.as_str(), "/sys" | "/sys/fs/cgroup") {
                mount.options.retain(|option| option != "ro");
            }
        }
    } else {
        // As containerd does it: `ALL` says where to start, with everything
        // or with nothing, and the single names count after that. So
        // `drop: [ALL]` with something added gives just that. Drops apply
        // AFTER adds.
        let names = |list: &[String]| -> Vec<String> {
            list.iter().map(|cap| normalise_cap(cap)).collect()
        };
        let (add, drop) = (names(&sec.capabilities_add), names(&sec.capabilities_drop));
        let has_all = |list: &[String]| list.iter().any(|cap| cap == "ALL");
        let mut caps = std::collections::BTreeSet::new();
        if has_all(&add) {
            caps.extend(all.iter().cloned());
        } else {
            caps.extend(spec.process.capabilities.bounding.iter().cloned());
        }
        if has_all(&drop) {
            caps.clear();
        }
        caps.extend(add.into_iter().filter(|cap| cap != "ALL"));
        caps.retain(|cap| !drop.contains(cap));
        spec.process.capabilities = OciCapabilities::of(caps.into_iter().collect());

        spec.linux.seccomp = match sec.seccomp_profile.as_ref() {
            Some(SeccompProfile::Unconfined) => None,
            // The profile of a file takes the place of this one when the
            // container is created, or the container is not.
            Some(SeccompProfile::Localhost(_)) | Some(SeccompProfile::RuntimeDefault) | None => {
                Some(default_profile(&spec.process.capabilities.bounding))
            }
        };
    }
}

/// The devices of this computer, for a privileged container. Terminals and
/// what is mounted below `/dev` belong to the container itself.
#[cfg(target_os = "linux")]
fn host_devices() -> Vec<OciDevice> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    fn walk(dir: &std::path::Path, found: &mut Vec<OciDevice>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let (Some(name), Ok(meta)) = (path.to_str(), std::fs::symlink_metadata(&path)) else {
                continue;
            };
            let kind = meta.file_type();
            if kind.is_dir() {
                let own = ["/dev/pts", "/dev/shm", "/dev/fd", "/dev/mqueue"];
                if !own.contains(&name) {
                    walk(&path, found);
                }
            } else if (kind.is_char_device() || kind.is_block_device())
                && !matches!(name, "/dev/console" | "/dev/ptmx")
            {
                found.push(OciDevice {
                    path: name.to_string(),
                    kind: if kind.is_char_device() { "c" } else { "b" }.into(),
                    major: nix::sys::stat::major(meta.rdev()) as i64,
                    minor: nix::sys::stat::minor(meta.rdev()) as i64,
                    file_mode: meta.mode() & 0o7777,
                    uid: meta.uid(),
                    gid: meta.gid(),
                });
            }
        }
    }
    let mut found = Vec::new();
    walk(std::path::Path::new("/dev"), &mut found);
    found
}

#[cfg(not(target_os = "linux"))]
fn host_devices() -> Vec<OciDevice> {
    Vec::new()
}

fn normalise_cap(s: &str) -> String {
    let s = s.trim().to_uppercase();
    if s.starts_with("CAP_") || s == "ALL" {
        s
    } else {
        format!("CAP_{}", s)
    }
}

/// The capabilities of Linux, each at the place of its number
/// (`linux/capability.h`).
#[rustfmt::skip]
const CAPABILITIES: [&str; 41] = [
    "CAP_CHOWN", "CAP_DAC_OVERRIDE", "CAP_DAC_READ_SEARCH", "CAP_FOWNER", "CAP_FSETID",
    "CAP_KILL", "CAP_SETGID", "CAP_SETUID", "CAP_SETPCAP", "CAP_LINUX_IMMUTABLE",
    "CAP_NET_BIND_SERVICE", "CAP_NET_BROADCAST", "CAP_NET_ADMIN", "CAP_NET_RAW", "CAP_IPC_LOCK",
    "CAP_IPC_OWNER", "CAP_SYS_MODULE", "CAP_SYS_RAWIO", "CAP_SYS_CHROOT", "CAP_SYS_PTRACE",
    "CAP_SYS_PACCT", "CAP_SYS_ADMIN", "CAP_SYS_BOOT", "CAP_SYS_NICE", "CAP_SYS_RESOURCE",
    "CAP_SYS_TIME", "CAP_SYS_TTY_CONFIG", "CAP_MKNOD", "CAP_LEASE", "CAP_AUDIT_WRITE",
    "CAP_AUDIT_CONTROL", "CAP_SETFCAP", "CAP_MAC_OVERRIDE", "CAP_MAC_ADMIN", "CAP_SYSLOG",
    "CAP_WAKE_ALARM", "CAP_BLOCK_SUSPEND", "CAP_AUDIT_READ", "CAP_PERFMON", "CAP_BPF",
    "CAP_CHECKPOINT_RESTORE",
];

fn full_capability_set() -> Vec<String> {
    named(u64::MAX)
}

/// The capabilities in `mask`, in the order of their names.
fn named(mask: u64) -> Vec<String> {
    let numbered = CAPABILITIES.iter().enumerate();
    let mut names: Vec<String> = numbered
        .filter(|(number, _)| mask >> number & 1 == 1)
        .map(|(_, name)| name.to_string())
        .collect();
    names.sort_unstable();
    names
}

/// The capabilities that this program can give to a container.
pub(crate) fn own_capabilities() -> CriResult<Vec<String>> {
    let status = std::fs::read_to_string("/proc/self/status");
    status.and_then(|text| capabilities_in(&text)).map_err(|e| {
        CriError::Runtime(format!("the capabilities of this program are unknown: {e}"))
    })
}

/// What a process with this `/proc/<pid>/status` can give: what it has, and
/// what its children may have.
fn capabilities_in(status: &str) -> std::io::Result<Vec<String>> {
    let mask = |name: &str| {
        let value = status.lines().find_map(|line| line.strip_prefix(name));
        value
            .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
            .ok_or_else(|| std::io::Error::other(format!("no {name} in its status")))
    };
    Ok(named(mask("CapPrm:")? & mask("CapBnd:")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        ContainerSpec, NetworkMode, ResourceLimits, RestartPolicy, SecurityContext,
    };

    fn basic_spec() -> ContainerSpec {
        ContainerSpec {
            name: "test".into(),
            image: "nginx:latest".into(),
            command: vec!["/bin/nginx".into()],
            args: vec!["-g".into(), "daemon off;".into()],
            env: [("PORT".to_string(), "8080".to_string())].into(),
            mounts: vec![],
            resources: ResourceLimits::default(),
            labels: Default::default(),
            working_dir: Some("/app".into()),
            user: None,
            hostname: Some("my-container".into()),
            network_mode: NetworkMode::Bridge,
            restart_policy: RestartPolicy::Never,
        }
    }

    #[test]
    fn generate_oci_version() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.oci_version, "1.0.2-dev");
    }

    #[test]
    fn generate_args_combines_command_and_args() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.process.args[0], "/bin/nginx");
        assert!(spec.process.args.contains(&"-g".to_string()));
        assert!(spec.process.args.contains(&"daemon off;".to_string()));
    }

    #[test]
    fn generate_empty_command_defaults_to_sh() {
        let mut s = basic_spec();
        s.command = vec![];
        s.args = vec![];
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.process.args, vec!["/bin/sh"]);
    }

    #[test]
    fn generate_env_contains_user_vars() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(spec.process.env.iter().any(|e| e.starts_with("PORT=")));
    }

    #[test]
    fn generate_env_injects_path_when_missing() {
        let mut s = basic_spec();
        s.env.clear();
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert!(spec.process.env.iter().any(|e| e.starts_with("PATH=")));
    }

    #[test]
    fn generate_env_does_not_duplicate_path() {
        let mut s = basic_spec();
        s.env.insert("PATH".into(), "/custom/bin".into());
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        let path_count = spec
            .process
            .env
            .iter()
            .filter(|e| e.starts_with("PATH="))
            .count();
        assert_eq!(path_count, 1);
    }

    #[test]
    fn generate_working_dir() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.process.cwd, "/app");
    }

    #[test]
    fn generate_default_working_dir_is_root() {
        let mut s = basic_spec();
        s.working_dir = None;
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.process.cwd, "/");
    }

    #[test]
    fn generate_root_path_matches_rootfs() {
        let spec = generate(
            &basic_spec(),
            &PathBuf::from("/var/lib/cave/containers/abc/merged"),
            "abc123",
        );
        assert!(spec.root.path.contains("merged"));
    }

    #[test]
    fn generate_hostname_from_spec() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.hostname, "my-container");
    }

    #[test]
    fn generate_hostname_truncates_id_when_none() {
        let mut s = basic_spec();
        s.hostname = None;
        let spec = generate(&s, &PathBuf::from("/merged"), "abcdef123456789");
        assert_eq!(spec.hostname, "abcdef123456");
    }

    #[test]
    fn generate_includes_default_system_mounts() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let dests: Vec<&str> = spec.mounts.iter().map(|m| m.destination.as_str()).collect();
        assert!(dests.contains(&"/proc"));
        assert!(dests.contains(&"/sys"));
        assert!(dests.contains(&"/dev"));
        assert!(dests.contains(&"/dev/shm"));
    }

    #[test]
    fn generate_user_bind_mount_appended() {
        let mut s = basic_spec();
        s.mounts.push(Mount {
            source: "/host/data".into(),
            destination: "/data".into(),
            read_only: false,
            mount_type: MountType::Bind,
            propagation: crate::models::MountPropagation::Private,
        });
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        let data_mount = spec
            .mounts
            .iter()
            .find(|m| m.destination == "/data")
            .unwrap();
        assert_eq!(data_mount.mount_type, "bind");
        assert!(data_mount.options.contains(&"rbind".to_string()));
    }

    #[test]
    fn generate_readonly_user_mount_has_ro_option() {
        let mut s = basic_spec();
        s.mounts.push(Mount {
            source: "/host/cfg".into(),
            destination: "/etc/cfg".into(),
            read_only: true,
            mount_type: MountType::Bind,
            propagation: crate::models::MountPropagation::Private,
        });
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        let m = spec
            .mounts
            .iter()
            .find(|m| m.destination == "/etc/cfg")
            .unwrap();
        assert!(m.options.contains(&"ro".to_string()));
    }

    #[test]
    fn generate_tmpfs_mount() {
        let mut s = basic_spec();
        s.mounts.push(Mount {
            source: "tmpfs".into(),
            destination: "/tmp".into(),
            read_only: false,
            mount_type: MountType::Tmpfs,
            propagation: crate::models::MountPropagation::Private,
        });
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        let m = spec
            .mounts
            .iter()
            .find(|m| m.destination == "/tmp")
            .unwrap();
        assert_eq!(m.mount_type, "tmpfs");
    }

    #[test]
    fn generate_namespaces_include_all_required() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let kinds: Vec<&str> = spec
            .linux
            .namespaces
            .iter()
            .map(|n| n.kind.as_str())
            .collect();
        assert!(kinds.contains(&"pid"));
        assert!(kinds.contains(&"network"));
        assert!(kinds.contains(&"mount"));
        assert!(kinds.contains(&"ipc"));
        assert!(kinds.contains(&"uts"));
    }

    #[test]
    fn generate_cgroups_path() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(spec.linux.cgroups_path.contains("abc123"));
    }

    #[test]
    fn generate_resources_cpu_shares() {
        let mut s = basic_spec();
        s.resources.cpu_shares = Some(512);
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.linux.resources.cpu.shares, Some(512));
    }

    #[test]
    fn generate_resources_cpu_quota_sets_period() {
        let mut s = basic_spec();
        s.resources.cpu_quota = Some(50_000);
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.linux.resources.cpu.quota, Some(50_000));
        assert_eq!(spec.linux.resources.cpu.period, Some(100_000));
    }

    #[test]
    fn generate_resources_memory_limit() {
        let mut s = basic_spec();
        s.resources.memory_limit = Some(512 * 1024 * 1024);
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.linux.resources.memory.limit, Some(512 * 1024 * 1024));
    }

    #[test]
    fn generate_resources_pids_limit() {
        let mut s = basic_spec();
        s.resources.pids_limit = Some(100);
        let spec = generate(&s, &PathBuf::from("/merged"), "abc123");
        assert_eq!(spec.linux.resources.pids.limit, Some(100));
    }

    #[test]
    fn generate_no_new_privileges() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(spec.process.no_new_privileges);
    }

    #[test]
    fn generate_capabilities_include_net_bind() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(spec
            .process
            .capabilities
            .bounding
            .contains(&"CAP_NET_BIND_SERVICE".to_string()));
    }

    #[test]
    fn generate_seccomp_default_action_deny() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let seccomp = spec.linux.seccomp.unwrap();
        assert_eq!(seccomp.default_action, "SCMP_ACT_ERRNO");
    }

    #[test]
    fn generate_seccomp_allows_common_syscalls() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let seccomp = spec.linux.seccomp.unwrap();
        let allowed: Vec<&str> = seccomp
            .syscalls
            .iter()
            .filter(|s| s.action == "SCMP_ACT_ALLOW")
            .flat_map(|s| s.names.iter().map(|n| n.as_str()))
            .collect();
        assert!(allowed.contains(&"read"));
        assert!(allowed.contains(&"write"));
        assert!(allowed.contains(&"execve"));
        assert!(allowed.contains(&"exit_group"));
    }

    #[test]
    fn generate_masked_paths_include_proc_kcore() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(spec.linux.masked_paths.contains(&"/proc/kcore".to_string()));
    }

    #[test]
    fn generate_readonly_paths_include_proc_sys() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(spec.linux.readonly_paths.contains(&"/proc/sys".to_string()));
    }

    /// What tells about the computer and not about the container.
    #[test]
    fn what_shows_the_work_of_the_computer_is_masked() {
        let cpus = tempfile::tempdir().unwrap();
        for path in [
            "cpu0/thermal_throttle",
            "cpu1",
            "cpu12/thermal_throttle",
            "cpufreq",
        ] {
            std::fs::create_dir_all(cpus.path().join(path)).unwrap();
        }
        let masked = masked_paths(cpus.path());
        for path in [
            "/proc/interrupts",
            "/proc/kcore",
            "/proc/keys",
            "/sys/firmware",
        ] {
            assert!(masked.contains(&path.to_string()), "{path}");
        }
        let throttle: Vec<&String> = masked.iter().filter(|p| p.contains("throttle")).collect();
        let of = |cpu: &str| format!("{}/{cpu}/thermal_throttle", cpus.path().display());
        assert_eq!(throttle, [&of("cpu0"), &of("cpu12")]);

        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let here = masked_paths(std::path::Path::new("/sys/devices/system/cpu"));
        assert_eq!(spec.linux.masked_paths, here);
    }

    /// The lines are masks in which every capability has the bit of its
    /// number (capabilities(7), proc_pid_status(5)).
    #[test]
    fn the_capabilities_of_a_process_are_read() {
        let status = |permitted: &str, bounding: &str| {
            format!("Name:\tx\nCapInh:\t0\nCapPrm:\t{permitted}\nCapEff:\t0\nCapBnd:\t{bounding}\n")
        };
        let all = "000001ffffffffff";
        assert_eq!(
            capabilities_in(&status(all, all)).unwrap(),
            full_capability_set()
        );
        // Without CAP_SYS_RESOURCE, which has the number 24.
        let but_one = capabilities_in(&status(all, "000001fffeffffff")).unwrap();
        assert_eq!(but_one.len(), 40);
        assert!(!but_one.contains(&"CAP_SYS_RESOURCE".to_string()));
        assert_eq!(capabilities_in(&status("1", all)).unwrap(), ["CAP_CHOWN"]);
        assert_eq!(
            capabilities_in(&status("10000200000", all)).unwrap(),
            ["CAP_CHECKPOINT_RESTORE", "CAP_SYS_ADMIN"]
        );
        assert!(capabilities_in(&status("0", all)).unwrap().is_empty());
        // One that is newer than this list has no name here.
        assert_eq!(
            capabilities_in(&status("ffffffffffffffff", all))
                .unwrap()
                .len(),
            41
        );
        assert!(capabilities_in("Name:\tx\n").is_err());
        assert!(capabilities_in(&status("no mask", all)).is_err());
    }

    /// "All" is all that there is to give. What is asked for by name is
    /// passed on, so that the container says if it cannot have it.
    #[test]
    fn all_capabilities_are_those_this_program_has() {
        let own = ["CAP_CHOWN", "CAP_KILL", "CAP_SYS_ADMIN"].map(String::from);
        let with = |security: SecurityContext| {
            let mut spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
            apply_security_context_with(&mut spec, &security, &own);
            spec.process.capabilities
        };
        let privileged = with(SecurityContext {
            privileged: true,
            ..Default::default()
        });
        assert_eq!(privileged.bounding, own);
        let names = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let all = with(SecurityContext {
            capabilities_add: names(&["ALL", "SYS_TIME"]),
            capabilities_drop: names(&["KILL"]),
            ..Default::default()
        });
        assert_eq!(all.bounding, ["CAP_CHOWN", "CAP_SYS_ADMIN", "CAP_SYS_TIME"]);
        assert_eq!(all.effective, all.bounding);
        // The ordinary ones are the same for everybody.
        let ordinary = with(SecurityContext::default());
        assert_eq!(
            ordinary.bounding,
            OciCapabilities::default_container().bounding
        );
    }

    // ── against `runc spec` ───────────────────────────────────────────────────

    /// Everything `runc spec` writes into the default specification of an
    /// OCI runtime is in this one too: the mounts with their type and
    /// options, the namespaces, the paths that are hidden or read-only, and
    /// the rule that denies devices.
    #[test]
    fn generate_has_what_runc_spec_writes() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let written = std::process::Command::new("runc")
            .args(["spec", "--bundle"])
            .arg(dir.path())
            .status();
        if !written.is_ok_and(|status| status.success()) {
            // Past the test harness, which hides what a test that passes says.
            let line = "LEFT OUT generate_has_what_runc_spec_writes: there is no runc\n";
            std::io::stderr().write_all(line.as_bytes()).unwrap();
            return;
        }
        let theirs = std::fs::read(dir.path().join("config.json")).unwrap();
        let theirs: serde_json::Value = serde_json::from_slice(&theirs).unwrap();
        let ours = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let ours = serde_json::to_value(&ours).unwrap();
        let list = |of: &serde_json::Value| of.as_array().cloned().unwrap_or_default();

        for mount in list(&theirs["mounts"]) {
            let here = list(&ours["mounts"])
                .into_iter()
                .find(|m| m["destination"] == mount["destination"])
                .unwrap_or_else(|| panic!("{} is not mounted", mount["destination"]));
            assert_eq!(here["type"], mount["type"], "{mount}");
            for option in list(&mount["options"]) {
                assert!(
                    list(&here["options"]).contains(&option),
                    "{option} of {mount}"
                );
            }
        }
        for paths in ["maskedPaths", "readonlyPaths", "namespaces"] {
            for path in list(&theirs["linux"][paths]) {
                assert!(
                    list(&ours["linux"][paths]).contains(&path),
                    "{path} in {paths}"
                );
            }
        }
        assert_eq!(
            ours["linux"]["resources"]["devices"],
            theirs["linux"]["resources"]["devices"]
        );
        for set in ["bounding", "effective", "permitted"] {
            for name in list(&theirs["process"]["capabilities"][set]) {
                let here = list(&ours["process"]["capabilities"][set]);
                assert!(here.contains(&name), "{name} in {set}");
            }
        }
        assert_eq!(
            ours["process"]["noNewPrivileges"],
            theirs["process"]["noNewPrivileges"]
        );
    }

    /// An empty `cpu`, `memory` or `pids` is not the same as none: a runtime
    /// can read a limit of zero into it.
    #[test]
    fn what_is_not_limited_is_left_out() {
        let made = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let json = serde_json::to_value(&made).unwrap();
        let resources = json["linux"]["resources"].as_object().unwrap();
        assert_eq!(resources.keys().collect::<Vec<_>>(), ["devices"]);
        let back: OciSpec = serde_json::from_value(json).unwrap();
        assert_eq!(back.linux.resources.pids.limit, None);
    }

    /// Programs such as databases raise the number of open files up to the
    /// hard limit; the soft one stays where `select(2)` needs it.
    #[test]
    fn generate_open_files_can_be_raised() {
        let made = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let files = &made.process.rlimits[0];
        assert_eq!(files.kind, "RLIMIT_NOFILE");
        assert_eq!((files.soft, files.hard), (1024, 524_288));
    }

    fn with_capabilities(add: &[&str], drop: &[&str]) -> Vec<String> {
        let mut made = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let names = |list: &[&str]| list.iter().map(|c| c.to_string()).collect();
        let security = crate::models::SecurityContext {
            capabilities_add: names(add),
            capabilities_drop: names(drop),
            ..Default::default()
        };
        apply_security_context(&mut made, &security);
        made.process.capabilities.bounding
    }

    /// `drop: [ALL]` with some added again is how a container gets exactly
    /// what it needs (Kubernetes, "Restricted" pod security standard). `ALL`
    /// is the start, single names count after it.
    #[test]
    fn all_capabilities_can_be_dropped_and_some_added() {
        assert_eq!(
            with_capabilities(&["NET_BIND_SERVICE"], &["ALL"]),
            ["CAP_NET_BIND_SERVICE"]
        );
        assert_eq!(
            with_capabilities(&["cap_net_admin", "chown"], &["all", "CHOWN"]),
            ["CAP_NET_ADMIN"]
        );
        let all_but_one = with_capabilities(&["ALL"], &["SYS_ADMIN"]);
        assert!(!all_but_one.contains(&"CAP_SYS_ADMIN".to_string()));
        assert!(all_but_one.contains(&"CAP_SYS_PTRACE".to_string()));
        assert!(with_capabilities(&["ALL"], &["ALL"]).is_empty());
    }

    /// The filter for system calls follows the capabilities.
    #[test]
    fn the_seccomp_profile_fits_the_capabilities() {
        let allows_mount = |spec: &OciSpec| {
            let rules = &spec.linux.seccomp.as_ref().unwrap().syscalls;
            rules.iter().any(|r| r.names.contains(&"mount".to_string()))
        };
        let mut made = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        assert!(!allows_mount(&made));
        let security = crate::models::SecurityContext {
            capabilities_add: vec!["SYS_ADMIN".into()],
            ..Default::default()
        };
        apply_security_context(&mut made, &security);
        assert!(allows_mount(&made));
    }

    /// A privileged container sees and changes what belongs to the computer.
    #[test]
    fn a_privileged_container_has_the_devices_and_a_writable_sys() {
        let mut made = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let security = crate::models::SecurityContext {
            privileged: true,
            ..Default::default()
        };
        apply_security_context(&mut made, &security);
        let rules = &made.linux.resources.devices;
        assert_eq!(rules.len(), 1);
        assert!(rules[0].allow && rules[0].access == "rwm");
        assert!(!made.process.no_new_privileges);
        for name in ["/sys", "/sys/fs/cgroup"] {
            let mount = made.mounts.iter().find(|m| m.destination == name).unwrap();
            assert!(!mount.options.contains(&"ro".to_string()), "{name}");
        }
        #[cfg(target_os = "linux")]
        {
            let null = made.linux.devices.iter().find(|d| d.path == "/dev/null");
            let null = null.expect("the devices of the computer are there");
            assert_eq!((null.kind.as_str(), null.major, null.minor), ("c", 1, 3));
            assert!(!made
                .linux
                .devices
                .iter()
                .any(|d| d.path.starts_with("/dev/pts")));
        }
    }

    #[test]
    fn write_produces_valid_json() {
        let dir = tempfile::tempdir().unwrap();
        let s = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        write(&s, &dir.path().to_path_buf()).unwrap();
        let content = std::fs::read_to_string(dir.path().join("config.json")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["ociVersion"], "1.0.2-dev");
    }

    #[test]
    fn generated_spec_roundtrips_json() {
        let spec = generate(&basic_spec(), &PathBuf::from("/merged"), "abc123");
        let json = serde_json::to_string(&spec).unwrap();
        let back: OciSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back.oci_version, spec.oci_version);
        assert_eq!(back.process.args, spec.process.args);
    }
}
