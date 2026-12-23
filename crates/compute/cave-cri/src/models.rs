// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Data models for the container runtime.

use crate::content::digest::{Digest, DigestAlgorithm};
use crate::error::{CriError, CriResult};
use crate::manifest_list::Platform;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use uuid::Uuid;

/// Specification for creating a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    pub command: Vec<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub mounts: Vec<Mount>,
    pub resources: ResourceLimits,
    pub labels: HashMap<String, String>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub network_mode: NetworkMode,
    pub restart_policy: RestartPolicy,
}

/// Resource limits enforced via cgroup v2.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub cpu_shares: Option<u64>,
    pub cpu_quota: Option<i64>,
    pub memory_limit: Option<u64>,
    pub pids_limit: Option<u64>,
}

/// A running or stopped container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Container {
    pub id: Uuid,
    pub spec: ContainerSpec,
    pub status: ContainerStatus,
    pub pid: Option<u32>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// What the first process returned, or 128 and the number of the signal
    /// that ended it. `None` as long as the container has not ended, and if
    /// nobody saw how it did; `message` says so then.
    pub exit_code: Option<i32>,
    /// The signal that ended it.
    #[serde(default)]
    pub signal: Option<i32>,
    /// Whether the kernel ended it for the memory it took.
    #[serde(default)]
    pub oom_killed: bool,
    /// What there is to say about its state.
    #[serde(default)]
    pub message: Option<String>,
    /// The pod sandbox it belongs to.
    #[serde(default)]
    pub sandbox_id: Option<Uuid>,
    pub rootfs_path: PathBuf,
    pub log_path: PathBuf,
    pub health: Option<HealthStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerStatus {
    Created,
    Running,
    Paused,
    Stopped,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum NetworkMode {
    Host,
    #[default]
    Bridge,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum RestartPolicy {
    #[default]
    Never,
    OnFailure {
        max_retries: u32,
    },
    Always,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mount {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub read_only: bool,
    pub mount_type: MountType,
    /// CRI-side propagation mode (private / rslave / rshared). Mirrors
    /// containerd `pkg/cri/server/container_create_linux.go` mount propagation
    /// translation in v2.2.3.
    #[serde(default)]
    pub propagation: MountPropagation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MountType {
    Bind,
    Volume,
    Tmpfs,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MountPropagation {
    #[default]
    Private,
    HostToContainer,
    Bidirectional,
}

/// Cite: containerd `pkg/cri/server/container_create_linux.go`
/// (setOCISecurityContext) v2.2.3 + runc `libcontainer/specconv/spec_linux.go`
/// v1.4.2. Full per-container security knobs that get folded into the OCI
/// runtime spec.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecurityContext {
    pub run_as_user: Option<u32>,
    pub run_as_group: Option<u32>,
    #[serde(default)]
    pub supplemental_groups: Vec<u32>,
    pub run_as_non_root: bool,
    pub readonly_rootfs: bool,
    pub allow_privilege_escalation: bool,
    pub privileged: bool,
    #[serde(default)]
    pub capabilities_add: Vec<String>,
    #[serde(default)]
    pub capabilities_drop: Vec<String>,
    pub seccomp_profile: Option<SeccompProfile>,
    pub apparmor_profile: Option<String>,
    pub selinux_label: Option<SelinuxLabel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeccompProfile {
    /// `RuntimeDefault` — apply the runtime's built-in seccomp filter.
    RuntimeDefault,
    /// `Unconfined` — disable seccomp entirely.
    Unconfined,
    /// `Localhost` — load the JSON profile at the given path.
    Localhost(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelinuxLabel {
    pub user: Option<String>,
    pub role: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub level: Option<String>,
}

/// OCI image metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciImage {
    /// The reference it was pulled by.
    pub reference: String,
    /// The digest of the configuration, which is the id of the image.
    pub digest: String,
    /// The digest of the manifest or index the reference led to: what
    /// `name@digest` names, and Kubernetes shows as `imageID`.
    #[serde(default)]
    pub manifest_digest: Option<String>,
    pub layers: Vec<OciLayer>,
    pub config: ImageConfig,
    pub size_bytes: u64,
    pub pulled_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciLayer {
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    pub local_path: Option<PathBuf>,
}

/// What an image says about running it (image-spec, config.md).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImageConfig {
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub env: HashMap<String, String>,
    pub working_dir: Option<String>,
    /// `user`, `uid`, `user:group`, `uid:gid` and so on; the names are those
    /// of the `/etc/passwd` and `/etc/group` in the image.
    pub user: Option<String>,
    pub exposed_ports: Vec<String>,
    pub labels: HashMap<String, String>,
    /// The signal that asks a container of this image to end, such as
    /// `SIGQUIT` or `SIGRTMIN+3`. `SIGTERM` if there is none.
    #[serde(default)]
    pub stop_signal: Option<String>,
    /// Folders the image wants a volume for.
    #[serde(default)]
    pub volumes: Vec<String>,
    /// The digests of the unpacked layers, base first.
    #[serde(default)]
    pub diff_ids: Vec<String>,
}

impl ImageConfig {
    /// Read the configuration blob of an image. Returns the platform it is
    /// for as well.
    pub fn from_blob(blob: &[u8]) -> CriResult<(Self, Platform)> {
        let file: ConfigFile = serde_json::from_slice(blob)
            .map_err(|e| CriError::Image(format!("the image configuration cannot be read: {e}")))?;
        let run = file.config.unwrap_or_default();
        let text = |value: Option<String>| value.filter(|v| !v.is_empty());
        let config = Self {
            entrypoint: run.entrypoint.unwrap_or_default(),
            cmd: run.cmd.unwrap_or_default(),
            env: run
                .env
                .unwrap_or_default()
                .iter()
                .map(|entry| entry.split_once('=').unwrap_or((entry, "")))
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            working_dir: text(run.working_dir),
            user: text(run.user),
            exposed_ports: run.exposed_ports.unwrap_or_default().into_keys().collect(),
            labels: run.labels.unwrap_or_default(),
            stop_signal: text(run.stop_signal),
            volumes: run.volumes.unwrap_or_default().into_keys().collect(),
            diff_ids: file.rootfs.diff_ids.unwrap_or_default(),
        };
        let platform = Platform {
            architecture: file.architecture.unwrap_or_default(),
            os: file.os.unwrap_or_default(),
            variant: text(file.variant),
            ..Default::default()
        };
        Ok((config, platform))
    }
}

/// The configuration blob as it is written: the names are mixed, and what
/// is not set can be missing, empty or `null`.
#[derive(Deserialize)]
struct ConfigFile {
    architecture: Option<String>,
    os: Option<String>,
    variant: Option<String>,
    config: Option<RunConfig>,
    #[serde(default)]
    rootfs: RootFs,
}

#[derive(Default, Deserialize)]
struct RootFs {
    diff_ids: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RunConfig {
    user: Option<String>,
    exposed_ports: Option<BTreeMap<String, serde_json::Value>>,
    env: Option<Vec<String>>,
    entrypoint: Option<Vec<String>>,
    cmd: Option<Vec<String>>,
    volumes: Option<BTreeMap<String, serde_json::Value>>,
    working_dir: Option<String>,
    labels: Option<HashMap<String, String>>,
    stop_signal: Option<String>,
}

/// OCI manifest (Docker Registry HTTP API v2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciManifest {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(rename = "mediaType", default)]
    pub media_type: String,
    pub config: OciDescriptor,
    pub layers: Vec<OciDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OciDescriptor {
    #[serde(rename = "mediaType")]
    pub media_type: String,
    pub digest: String,
    pub size: u64,
}

/// cgroup v2 resource usage stats.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CgroupStats {
    pub cpu_usage_usec: u64,
    pub memory_current: u64,
    pub memory_peak: u64,
    pub pids_current: u64,
}

/// Container exec request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRequest {
    pub command: Vec<String>,
    pub env: HashMap<String, String>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
    pub tty: bool,
}

/// Parsed image reference: registry/repository:tag@digest
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageReference {
    pub registry: String,
    pub repository: String,
    pub tag: Option<String>,
    pub digest: Option<String>,
}

impl ImageReference {
    /// [`ImageReference::parse`] for a reference that comes from outside:
    /// one that does not follow the grammar is refused.
    ///
    /// The grammar is the one of the distribution project
    /// (`reference/reference.go`): `[host[:port]/]path[:tag][@digest]`. A
    /// reference that passed has no part that means something else in a
    /// URL or a path.
    pub fn parse_checked(reference: &str) -> CriResult<Self> {
        let refuse = |why: &str| {
            Err(CriError::Image(format!(
                "{:?} is not an image reference: {why}",
                without_user(reference)
            )))
        };
        if reference.matches('@').count() > 1 {
            return refuse("more than one `@`");
        }
        let parsed = Self::parse(reference);
        if parsed.registry.len() + 1 + parsed.repository.len() > 255 {
            return refuse("the name is longer than 255 characters");
        }
        if !is_registry_host(&parsed.registry) {
            return refuse("the registry has to be a host name or address with an optional port");
        }
        if !parsed.repository.split('/').all(is_path_component) {
            return refuse(
                "the parts of the name are lower-case letters and digits, \
                 with single `.`, `_`, `__` or dashes between them",
            );
        }
        if parsed.tag.as_deref().is_some_and(|tag| !is_tag(tag)) {
            return refuse("the tag is malformed");
        }
        if let Some(digest) = &parsed.digest {
            match Digest::parse(digest) {
                Ok(d) if d.algorithm() != DigestAlgorithm::Sha384 => {}
                Ok(_) => return refuse("the digest has to be a sha256 or sha512"),
                Err(why) => return refuse(&why.to_string()),
            }
        }
        Ok(parsed)
    }

    pub fn parse(reference: &str) -> Self {
        let (ref_without_digest, digest) = if let Some(idx) = reference.find('@') {
            (&reference[..idx], Some(reference[idx + 1..].to_string()))
        } else {
            (reference, None)
        };

        let (ref_without_tag, tag) = if let Some(idx) = ref_without_digest.rfind(':') {
            if ref_without_digest[idx + 1..].contains('/') {
                (ref_without_digest, None)
            } else {
                (
                    &ref_without_digest[..idx],
                    Some(ref_without_digest[idx + 1..].to_string()),
                )
            }
        } else {
            (ref_without_digest, None)
        };

        let (registry, name) = match ref_without_tag.split_once('/') {
            Some((host, name)) if host.contains(['.', ':']) || host == "localhost" => (host, name),
            _ => ("docker.io", ref_without_tag),
        };
        // The official images of Docker Hub have no owner in their name, with
        // and without the host (distribution `reference/normalize.go`).
        let official = matches!(registry, "docker.io" | "index.docker.io") && !name.contains('/');
        Self {
            registry: registry.to_string(),
            repository: format!("{}{name}", if official { "library/" } else { "" }),
            tag,
            digest,
        }
    }

    pub fn full_reference(&self) -> String {
        let mut s = format!("{}/{}", self.registry, self.repository);
        if let Some(ref tag) = self.tag {
            s.push_str(&format!(":{}", tag));
        }
        if let Some(ref digest) = self.digest {
            s.push_str(&format!("@{}", digest));
        }
        s
    }
}

/// `reference` for a message. In the address of a web page a user can stand
/// before an `@`, with a password. Before the one of a digest stands a name.
fn without_user(reference: &str) -> String {
    let digest = reference
        .rfind('@')
        .filter(|at| {
            let algorithm = reference[at + 1..].split(':').next();
            matches!(algorithm, Some("sha256" | "sha384" | "sha512"))
        })
        .unwrap_or(reference.len());
    match reference[..digest].rfind('@') {
        Some(at) => format!("...{}", &reference[at..]),
        None => reference.to_string(),
    }
}

/// `host[:port]`, where the host is a name, an IPv4 address or an IPv6
/// address in brackets.
fn is_registry_host(registry: &str) -> bool {
    let (host, port) = match registry.rsplit_once(':') {
        // The colons of `[::1]` are no port separator.
        Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
        _ => (registry, None),
    };
    let port_ok = port.is_none_or(|p| {
        p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n != 0)
    });
    let host_ok = match host.strip_prefix('[') {
        Some(v6) => v6
            .strip_suffix(']')
            .is_some_and(|v6| v6.parse::<std::net::Ipv6Addr>().is_ok()),
        None => host.split('.').all(is_host_label),
    };
    port_ok && host_ok
}

/// One part of a host name: letters, digits, and dashes in between.
pub(crate) fn is_host_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// `[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*`
fn is_path_component(component: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = component.as_bytes();
    if !bytes.first().copied().is_some_and(is_word) || !bytes.last().copied().is_some_and(is_word) {
        return false;
    }
    component
        .split(|c: char| c.is_ascii() && is_word(c as u8))
        .filter(|separator| !separator.is_empty())
        .all(|separator| {
            matches!(separator, "." | "_" | "__") || separator.bytes().all(|b| b == b'-')
        })
}

/// `[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}`
fn is_tag(tag: &str) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    tag.len() <= 128
        && tag.bytes().next().is_some_and(word)
        && tag.bytes().all(|b| word(b) || b == b'.' || b == b'-')
}

/// Pod sandbox specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxSpec {
    pub name: String,
    pub namespace: String,
    pub labels: HashMap<String, String>,
    pub annotations: HashMap<String, String>,
    pub hostname: Option<String>,
    pub dns_config: Option<DnsConfig>,
    pub port_mappings: Vec<PortMapping>,
    pub log_directory: Option<String>,
    pub cgroup_parent: Option<String>,
    /// Runtime handler name from `PodSandboxConfig.runtime_handler`
    /// (Kubernetes `RuntimeClass.handler`). Empty/None → use the registry
    /// default. See KEP-585.
    #[serde(default)]
    pub runtime_handler: Option<String>,
    /// User-namespace mode for the pod (KEP-127). `Host` (default) skips
    /// remapping; `Pod` remaps container UID/GID 0 to a per-pod host
    /// range allocated by `UserNsAllocator`.
    #[serde(default)]
    pub user_namespace_mode: UserNamespaceMode,
}

/// `pod.spec.hostUsers` translation. KEP-127.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserNamespaceMode {
    /// `hostUsers: true` — share the host user namespace.
    #[default]
    Host,
    /// `hostUsers: false` — allocate a private user namespace per pod.
    Pod,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DnsConfig {
    pub servers: Vec<String>,
    pub searches: Vec<String>,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortMapping {
    pub protocol: String,
    pub container_port: u16,
    pub host_port: u16,
    pub host_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxState {
    Ready,
    NotReady,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sandbox {
    pub id: Uuid,
    pub spec: SandboxSpec,
    pub state: SandboxState,
    pub created_at: DateTime<Utc>,
    pub network_ip: Option<String>,
}

/// Process running inside a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerProcess {
    pub pid: u32,
    /// The number of the user. Names are different in every container.
    pub user: String,
    pub command: String,
    /// `None` for a single look, which cannot tell.
    pub cpu_percent: Option<f64>,
    pub memory_bytes: u64,
}

/// Container checkpoint metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointInfo {
    pub container_id: Uuid,
    pub path: String,
    pub created_at: DateTime<Utc>,
    pub size_bytes: u64,
}

/// A single log line from a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerLogEntry {
    pub timestamp: DateTime<Utc>,
    pub stream: String,
    pub message: String,
}

/// Container resource usage snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerStats {
    pub container_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub cgroup: CgroupStats,
    /// `None` for a single look, which cannot tell.
    pub cpu_percent: Option<f64>,
    /// How much of its limit it uses; `None` without a limit.
    pub memory_percent: Option<f64>,
}

/// Snapshot kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotKind {
    Committed,
    Active,
    View,
}

/// OCI snapshot (overlayfs layer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: Uuid,
    pub name: String,
    pub parent: Option<String>,
    pub labels: HashMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub kind: SnapshotKind,
}

/// Disk usage for a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotUsage {
    pub snapshot_id: Uuid,
    pub size_bytes: u64,
    pub inodes: u64,
}

/// Mount point for a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMount {
    pub kind: String,
    pub source: String,
    pub options: Vec<String>,
}

/// Network attachment status for a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkStatus {
    pub container_id: Uuid,
    pub network_name: String,
    pub ip_address: Option<String>,
    pub mac_address: Option<String>,
    pub gateway: Option<String>,
    pub interface: Option<String>,
    pub attached: bool,
}

/// Runtime version info (mirrors containerd Version RPC).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeVersion {
    pub version: String,
    pub api_version: String,
    pub runtime_name: String,
    pub runtime_version: String,
    pub runtime_api_version: String,
}

/// Single readiness condition in RuntimeStatus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeCondition {
    pub kind: String,
    pub status: bool,
    pub reason: String,
    pub message: String,
}

/// Runtime readiness (mirrors containerd Status RPC).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub conditions: Vec<RuntimeCondition>,
    /// Runtime handlers advertised to the kubelet (KEP-585). Empty when
    /// no handlers are registered.
    #[serde(default)]
    pub runtime_handlers: Vec<crate::runtime_handler::RuntimeHandler>,
}

/// Node-wide CPU stats.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CpuStats {
    pub usage_total_usec: u64,
    pub usage_percent: f64,
}

/// Node-wide memory stats.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryStats {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub usage_percent: f64,
}

/// Aggregate node resource stats across all containers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeStats {
    pub timestamp: DateTime<Utc>,
    pub cpu: CpuStats,
    pub memory: MemoryStats,
    pub container_count: usize,
}

/// Sandbox resource stats.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxStats {
    pub sandbox_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub cgroup: CgroupStats,
    pub container_count: usize,
}

/// Runtime event (create, start, stop, delete, …).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeEvent {
    pub id: String,
    pub kind: String,
    pub object_type: String,
    pub object_id: String,
    pub timestamp: DateTime<Utc>,
    pub attributes: HashMap<String, String>,
}

/// Partial update applied to a running container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerUpdate {
    pub resources: Option<ResourceLimits>,
    pub labels: Option<HashMap<String, String>>,
}

/// Result of exec-in-container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResult {
    /// What the command returned, or 128 and the number of the signal that
    /// ended it.
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    /// Whether there was more output than is kept.
    #[serde(default)]
    pub truncated: bool,
    pub duration_ms: u64,
}

/// Request to tag an image with a new reference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageTagRequest {
    pub target: String,
}

/// One layer in an image's build history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageHistoryEntry {
    pub digest: String,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub size_bytes: u64,
    pub comment: String,
}

/// Health check configuration (exec / http / tcp).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheck {
    pub kind: HealthCheckKind,
    pub interval_secs: u64,
    pub timeout_secs: u64,
    pub retries: u32,
    pub start_period_secs: u64,
}

impl Default for HealthCheck {
    fn default() -> Self {
        Self {
            kind: HealthCheckKind::Exec { command: vec![] },
            interval_secs: 30,
            timeout_secs: 30,
            retries: 3,
            start_period_secs: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HealthCheckKind {
    Exec { command: Vec<String> },
    Http { url: String, expected_status: u16 },
    Tcp { host: String, port: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HealthState {
    Starting,
    Healthy,
    Unhealthy,
}

/// Current health check status for a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthStatus {
    pub state: HealthState,
    pub failing_streak: u32,
    pub last_output: String,
    pub last_checked_at: Option<DateTime<Utc>>,
}

impl Default for HealthStatus {
    fn default() -> Self {
        Self {
            state: HealthState::Starting,
            failing_streak: 0,
            last_output: String::new(),
            last_checked_at: None,
        }
    }
}

/// Log rotation configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogConfig {
    pub max_size_bytes: u64,
    pub max_files: u32,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            max_size_bytes: 10 * 1024 * 1024,
            max_files: 5,
        }
    }
}

/// Extended cgroup v2 stats including io and throttling.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CgroupStatsV2 {
    pub cpu_usage_usec: u64,
    pub cpu_user_usec: u64,
    pub cpu_system_usec: u64,
    pub cpu_nr_throttled: u64,
    pub memory_current: u64,
    pub memory_peak: u64,
    pub memory_swap_current: u64,
    pub pids_current: u64,
    pub pids_max_reached: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_image() {
        let r = ImageReference::parse("nginx");
        assert_eq!(r.registry, "docker.io");
        assert_eq!(r.repository, "library/nginx");
        assert_eq!(r.tag, None);
    }

    #[test]
    fn test_parse_tagged_image() {
        let r = ImageReference::parse("nginx:1.25");
        assert_eq!(r.registry, "docker.io");
        assert_eq!(r.repository, "library/nginx");
        assert_eq!(r.tag, Some("1.25".into()));
    }

    #[test]
    fn test_parse_registry_image() {
        let r = ImageReference::parse("harbor.cave/library/app:v1");
        assert_eq!(r.registry, "harbor.cave");
        assert_eq!(r.repository, "library/app");
        assert_eq!(r.tag, Some("v1".into()));
    }

    #[test]
    fn test_parse_digest_image() {
        let r = ImageReference::parse("nginx@sha256:abc123");
        assert_eq!(r.registry, "docker.io");
        assert_eq!(r.repository, "library/nginx");
        assert_eq!(r.digest, Some("sha256:abc123".into()));
    }

    #[test]
    fn test_parse_full_reference() {
        let r = ImageReference::parse("ghcr.io/org/app:v2.0@sha256:def456");
        assert_eq!(r.registry, "ghcr.io");
        assert_eq!(r.repository, "org/app");
        assert_eq!(r.tag, Some("v2.0".into()));
        assert_eq!(r.digest, Some("sha256:def456".into()));
    }

    #[test]
    fn test_container_status_serialization() {
        let s = ContainerStatus::Failed("oom killed".into());
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("oom killed"));
    }

    #[test]
    fn test_resource_limits_default() {
        let r = ResourceLimits::default();
        assert!(r.cpu_shares.is_none());
        assert!(r.memory_limit.is_none());
    }

    // --- ImageReference edge cases ---

    #[test]
    fn test_parse_org_repo_no_registry() {
        let r = ImageReference::parse("myorg/myapp");
        assert_eq!(r.registry, "docker.io");
        assert_eq!(r.repository, "myorg/myapp");
        assert_eq!(r.tag, None);
        assert_eq!(r.digest, None);
    }

    #[test]
    fn test_parse_localhost_registry() {
        let r = ImageReference::parse("localhost/myapp:v1");
        assert_eq!(r.registry, "localhost");
        assert_eq!(r.repository, "myapp");
        assert_eq!(r.tag, Some("v1".into()));
    }

    #[test]
    fn test_parse_port_registry() {
        let r = ImageReference::parse("myregistry:5000/myapp:latest");
        assert_eq!(r.registry, "myregistry:5000");
        assert_eq!(r.tag, Some("latest".into()));
    }

    #[test]
    fn test_parse_digest_no_tag() {
        let r = ImageReference::parse("nginx@sha256:deadbeef");
        assert_eq!(r.tag, None);
        assert_eq!(r.digest, Some("sha256:deadbeef".into()));
        assert_eq!(r.registry, "docker.io");
    }

    #[test]
    fn test_parse_bare_name_no_tag() {
        let r = ImageReference::parse("ubuntu");
        assert_eq!(r.registry, "docker.io");
        assert_eq!(r.repository, "library/ubuntu");
        assert_eq!(r.tag, None);
    }

    // --- full_reference ---

    #[test]
    fn test_full_reference_no_tag_no_digest() {
        let r = ImageReference {
            registry: "docker.io".into(),
            repository: "library/nginx".into(),
            tag: None,
            digest: None,
        };
        assert_eq!(r.full_reference(), "docker.io/library/nginx");
    }

    #[test]
    fn test_full_reference_tag_only() {
        let r = ImageReference {
            registry: "docker.io".into(),
            repository: "library/nginx".into(),
            tag: Some("1.25".into()),
            digest: None,
        };
        assert_eq!(r.full_reference(), "docker.io/library/nginx:1.25");
    }

    #[test]
    fn test_full_reference_digest_only() {
        let r = ImageReference {
            registry: "docker.io".into(),
            repository: "library/nginx".into(),
            tag: None,
            digest: Some("sha256:abc".into()),
        };
        assert_eq!(r.full_reference(), "docker.io/library/nginx@sha256:abc");
    }

    /// distribution `reference/normalize.go`: on Docker Hub a name without
    /// an owner is one of the official images, with and without the host.
    #[test]
    fn a_short_name_on_docker_hub_is_an_official_image() {
        for (reference, name) in [
            ("busybox", "docker.io/library/busybox"),
            ("docker.io/busybox", "docker.io/library/busybox"),
            ("docker.io/busybox:1.36", "docker.io/library/busybox:1.36"),
            ("index.docker.io/busybox", "index.docker.io/library/busybox"),
            ("docker.io/library/busybox", "docker.io/library/busybox"),
            ("docker.io/example/busybox", "docker.io/example/busybox"),
            // Every other registry has the names it has.
            ("quay.io/busybox", "quay.io/busybox"),
            ("localhost:5000/busybox", "localhost:5000/busybox"),
        ] {
            let parsed = ImageReference::parse_checked(reference).unwrap();
            assert_eq!(parsed.full_reference(), name, "{reference}");
        }
        assert!(ImageReference::parse_checked("docker.io/").is_err());
    }

    // --- references from outside ---

    #[test]
    fn a_reference_that_follows_the_grammar_is_accepted() {
        let hex = "0123456789abcdef".repeat(4);
        for reference in [
            "busybox",
            "busybox:1.36",
            "library/busybox",
            "docker.io/library/busybox:latest",
            "quay.io/prometheus/node-exporter:v1.8.2",
            "ghcr.io/a/b_c/d--e/f.g:_tag.1-x",
            "localhost/app",
            "localhost:5000/app:v1",
            "127.0.0.1:5000/app",
            "[::1]:5000/app",
            "REGISTRY.example.com/app",
        ] {
            let parsed = ImageReference::parse_checked(reference)
                .unwrap_or_else(|e| panic!("{reference}: {e}"));
            assert_eq!(parsed.digest, None);
        }
        let parsed =
            ImageReference::parse_checked(&format!("quay.io/a/b:v1@sha256:{hex}")).unwrap();
        assert_eq!(parsed.registry, "quay.io");
        assert_eq!(parsed.repository, "a/b");
        assert_eq!(parsed.tag.as_deref(), Some("v1"));
        assert_eq!(parsed.digest, Some(format!("sha256:{hex}")));
    }

    #[test]
    fn a_reference_that_breaks_the_grammar_is_refused() {
        let long_tag = format!("a:{}", "t".repeat(129));
        let long_name = format!("quay.io/{}", "n/".repeat(130) + "n");
        for reference in [
            "",
            "Upper",
            "a/B",
            ".",
            "..",
            "a/..",
            "../a",
            "a//b",
            "/a",
            "a/",
            "a:",
            "a: b",
            "a b",
            "a\nb",
            "a\0b",
            "a?b",
            "a#b",
            "a%2fb",
            "a\\b",
            "-a",
            "a-",
            "a___b",
            "a..b",
            "a:.tag",
            "a:-tag",
            "a@b@c",
            "a@sha256:",
            "a@sha256:abc",
            "a@md5:0123",
            "registry.example.com:0/a",
            "registry.example.com:65536/a",
            "registry.example.com:x/a",
            "registry..example.com/a",
            "-registry.example.com/a",
            "user@registry.example.com/a",
            "https://registry.example.com/a",
            "[::1/a",
            "[nonsense]:5000/a",
            long_tag.as_str(),
            long_name.as_str(),
        ] {
            match ImageReference::parse_checked(reference) {
                Err(crate::error::CriError::Image(why)) => {
                    assert!(why.contains("not an image reference"), "{why}")
                }
                other => panic!("{reference:?} must be refused, got {other:?}"),
            }
        }
    }

    /// A reference is no address of a web page with a user in front of it. If
    /// somebody writes one, it is not repeated.
    #[test]
    fn a_user_in_a_reference_is_not_repeated() {
        let hex = "0123456789abcdef".repeat(4);
        for (reference, shown) in [
            (
                "alice:word@registry.example.com/a",
                "...@registry.example.com/a",
            ),
            (
                "alice:word@registry.example.com:5000",
                "...@registry.example.com:5000",
            ),
            (
                "https://alice:word@registry.example.com/a",
                "...@registry.example.com/a",
            ),
            (
                &format!("alice:word@registry.example.com/a@sha256:{hex}"),
                &format!("...@registry.example.com/a@sha256:{hex}"),
            ),
            (
                "alice:wo@rd@registry.example.com/a",
                "...@registry.example.com/a",
            ),
            // Nothing is hidden where nobody is named.
            ("registry.example.com/A", "registry.example.com/A"),
            ("a@sha256:abc", "a@sha256:abc"),
        ] {
            let why = ImageReference::parse_checked(reference)
                .unwrap_err()
                .to_string();
            assert!(
                why.contains(&format!("{shown:?} is not an image reference")),
                "{why}"
            );
        }
    }

    // --- Enum serialization round-trips ---

    #[test]
    fn test_network_mode_all_variants_roundtrip() {
        for json in [r#""Host""#, r#""Bridge""#, r#""None""#] {
            let _: NetworkMode = serde_json::from_str(json).unwrap();
        }
        let modes: Vec<NetworkMode> =
            vec![NetworkMode::Host, NetworkMode::Bridge, NetworkMode::None];
        for m in modes {
            let s = serde_json::to_string(&m).unwrap();
            let _: NetworkMode = serde_json::from_str(&s).unwrap();
        }
    }

    #[test]
    fn test_network_mode_default_is_bridge() {
        assert!(matches!(NetworkMode::default(), NetworkMode::Bridge));
    }

    #[test]
    fn test_restart_policy_all_variants_roundtrip() {
        let policies: Vec<RestartPolicy> = vec![
            RestartPolicy::Never,
            RestartPolicy::Always,
            RestartPolicy::OnFailure { max_retries: 5 },
        ];
        for p in policies {
            let s = serde_json::to_string(&p).unwrap();
            let _: RestartPolicy = serde_json::from_str(&s).unwrap();
        }
    }

    #[test]
    fn test_restart_policy_default_is_never() {
        assert!(matches!(RestartPolicy::default(), RestartPolicy::Never));
    }

    #[test]
    fn test_mount_type_all_variants_roundtrip() {
        for mt in [MountType::Bind, MountType::Volume, MountType::Tmpfs] {
            let s = serde_json::to_string(&mt).unwrap();
            let _: MountType = serde_json::from_str(&s).unwrap();
        }
    }

    #[test]
    fn test_container_status_all_variants_roundtrip() {
        let variants = vec![
            ContainerStatus::Created,
            ContainerStatus::Running,
            ContainerStatus::Paused,
            ContainerStatus::Stopped,
            ContainerStatus::Failed("oom killed".into()),
        ];
        for s in variants {
            let json = serde_json::to_string(&s).unwrap();
            let back: ContainerStatus = serde_json::from_str(&json).unwrap();
            assert_eq!(s, back);
        }
    }

    #[test]
    fn test_container_status_failed_preserves_message() {
        let s = ContainerStatus::Failed("exit code 137".into());
        let json = serde_json::to_string(&s).unwrap();
        let back: ContainerStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ContainerStatus::Failed("exit code 137".into()));
    }

    // --- ResourceLimits boundary values ---

    #[test]
    fn test_resource_limits_zero_values() {
        let r = ResourceLimits {
            cpu_shares: Some(0),
            cpu_quota: Some(0),
            memory_limit: Some(0),
            pids_limit: Some(0),
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: ResourceLimits = serde_json::from_str(&json).unwrap();
        assert_eq!(back.cpu_shares, Some(0));
        assert_eq!(back.memory_limit, Some(0));
        assert_eq!(back.pids_limit, Some(0));
    }

    #[test]
    fn test_resource_limits_max_values() {
        let r = ResourceLimits {
            cpu_shares: Some(u64::MAX),
            cpu_quota: Some(i64::MAX),
            memory_limit: Some(u64::MAX),
            pids_limit: Some(u64::MAX),
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: ResourceLimits = serde_json::from_str(&json).unwrap();
        assert_eq!(back.cpu_shares, Some(u64::MAX));
        assert_eq!(back.memory_limit, Some(u64::MAX));
    }

    // --- Mount struct ---

    #[test]
    fn test_mount_serialization() {
        let m = Mount {
            source: "/host/path".into(),
            destination: "/container/path".into(),
            read_only: true,
            mount_type: MountType::Bind,
            propagation: crate::models::MountPropagation::Private,
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("host/path"));
        assert!(json.contains("Bind"));
    }
}
