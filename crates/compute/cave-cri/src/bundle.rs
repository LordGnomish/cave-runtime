// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From what a pod and an image say to the specification a container is
//! started with (`config.json`, runtime-spec, config.md).
//!
//! [`crate::oci_spec::generate`] makes the specification of an ordinary
//! container. Here it gets the command line of pod and image, the user from
//! the files of the image, the files every container has its own of
//! (`/etc/hosts`, `/etc/hostname`, `/etc/resolv.conf`), the mounts of the
//! pod and its security context. Everything that comes from outside is
//! checked before it is written down.

use crate::error::{CriError, CriResult};
use crate::image_user;
use crate::models::{
    is_host_label, ContainerSpec, DnsConfig, LogConfig, Mount, MountPropagation, MountType,
    NetworkMode, OciImage, ResourceLimits, SeccompProfile, SecurityContext, SelinuxLabel,
};
use crate::names;
use crate::oci_spec::{self, OciNamespace, OciResources, OciRlimit, OciSeccomp, OciSpec};
use crate::pod_sandbox::{Namespace, PodNamespaces};
use nix::sys::resource::{getrlimit, Resource};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

/// What a container is made from, besides its image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerRequest {
    pub spec: ContainerSpec,
    /// Note that `allow_privilege_escalation` is `false` here if nobody
    /// says otherwise, while Kubernetes takes it for `true`.
    #[serde(default)]
    pub security: SecurityContext,
    /// The name servers for `/etc/resolv.conf`; `None` for those of this
    /// computer.
    #[serde(default)]
    pub dns: Option<DnsConfig>,
    /// The file for the log, an absolute path. `None` for one that is
    /// removed together with the container.
    #[serde(default)]
    pub log_path: Option<PathBuf>,
    #[serde(default)]
    pub log: LogConfig,
    /// The cgroup below which the container gets its own, such as
    /// `/kubepods/burstable/pod…`.
    #[serde(default)]
    pub cgroup_parent: Option<String>,
    /// How early the kernel ends the container when the computer runs out
    /// of memory: from -1000, never, to 1000, first.
    #[serde(default)]
    pub oom_score_adj: i32,
    /// The pod sandbox the container belongs to.
    #[serde(default)]
    pub sandbox_id: Option<Uuid>,
    /// The namespaces it shares with others, see [`crate::pod_sandbox`].
    #[serde(default)]
    pub namespaces: PodNamespaces,
}

impl From<ContainerSpec> for ContainerRequest {
    fn from(spec: ContainerSpec) -> Self {
        Self {
            spec,
            security: SecurityContext::default(),
            dns: None,
            log_path: None,
            log: LogConfig::default(),
            cgroup_parent: None,
            oom_score_adj: 0,
            sandbox_id: None,
            namespaces: PodNamespaces::default(),
        }
    }
}

/// Where a container is made.
pub(crate) struct Place<'a> {
    pub id: &'a str,
    /// The folder of the container.
    pub dir: &'a Path,
    /// Its root file system, already in place.
    pub rootfs: &'a Path,
    pub cgroups_path: String,
}

fn invalid<T>(why: String) -> CriResult<T> {
    Err(CriError::Runtime(why))
}

/// Make the specification for a container and write the files it mounts.
pub(crate) fn prepare(
    request: &ContainerRequest,
    image: &OciImage,
    place: &Place<'_>,
) -> CriResult<OciSpec> {
    let spec = &request.spec;
    let security = &request.security;
    let hostname = hostname(request, place.id)?;
    let mut mounts = checked_mounts(&spec.mounts)?;
    let working_dir = spec
        .working_dir
        .as_deref()
        .or(image.config.working_dir.as_deref())
        .filter(|dir| !dir.is_empty())
        .unwrap_or("/");
    if working_dir.contains('\0') {
        return invalid("the working directory has a NUL byte".into());
    }
    let effective = ContainerSpec {
        command: command_line(spec, image)?,
        args: vec![],
        env: environment(spec, image, &hostname)?,
        mounts: vec![],
        resources: checked_limits(&spec.resources)?,
        working_dir: Some(Path::new("/").join(working_dir).display().to_string()),
        hostname: Some(hostname.clone()),
        ..spec.clone()
    };
    let mut made = oci_spec::generate(&effective, &place.rootfs.to_path_buf(), place.id);
    let capabilities = oci_spec::own_capabilities()?;
    oci_spec::apply_security_context_with(&mut made, security, &capabilities);

    let user = spec.user.as_deref().or(image.config.user.as_deref());
    made.process.user = image_user::resolve(place.rootfs, user, security)?;
    if !(-1000..=1000).contains(&request.oom_score_adj) {
        return invalid(format!(
            "oom_score_adj has to be from -1000 to 1000, not {}",
            request.oom_score_adj
        ));
    }
    made.process.oom_score_adj = Some(request.oom_score_adj);
    let (_, own) = getrlimit(Resource::RLIMIT_NOFILE)
        .map_err(|e| CriError::Runtime(format!("the limit for open files is unknown: {e}")))?;
    for limit in &mut made.process.rlimits {
        *limit = no_more_than(limit, own);
    }
    made.process.apparmor_profile = security.apparmor_profile.clone();
    made.process.selinux_label = match &security.selinux_label {
        Some(label) => Some(selinux_label(label)?),
        None => None,
    };
    if let (false, Some(SeccompProfile::Localhost(path))) =
        (security.privileged, &security.seccomp_profile)
    {
        made.linux.seccomp = Some(seccomp_from_file(Path::new(path))?);
    }
    made.linux.cgroups_path = place.cgroups_path.clone();
    share_namespaces(&mut made, &request.namespaces)?;
    if let Some(shm) = &request.namespaces.shm {
        let shm = Mount {
            source: shm.clone(),
            destination: "/dev/shm".into(),
            read_only: false,
            mount_type: MountType::Bind,
            propagation: MountPropagation::Private,
        };
        // What the pod itself mounts there counts more.
        if !mounts.iter().any(|m| m.destination == shm.destination) {
            mounts.push(shm);
        }
    }
    made.linux.resources.memory.swap = made
        .linux
        .resources
        .memory
        .limit
        .filter(|_| swap_can_be_limited());

    let own = own_files(request, &hostname, place.dir, security.readonly_rootfs)?;
    for file in own {
        // The pod counts more: the kubelet, for one, has its own hosts file.
        if !mounts.iter().any(|m| m.destination == file.destination) {
            mounts.push(file);
        }
    }
    if mounts
        .iter()
        .any(|m| m.propagation == MountPropagation::Bidirectional)
    {
        made.linux.rootfs_propagation = Some("rshared".into());
    }
    oci_spec::apply_volume_mounts(&mut made, &mounts);
    // What is mounted into another mount has to come after it.
    made.mounts
        .sort_by_key(|m| Path::new(&m.destination).components().count());
    Ok(made)
}

/// What the container runs: `command` and `args` of the pod and
/// `entrypoint` and `cmd` of the image, as in the table of the Kubernetes
/// documentation ("Define a Command and Arguments for a Container"). A
/// command of the pod stands alone, its arguments replace those of the
/// image.
fn command_line(spec: &ContainerSpec, image: &OciImage) -> CriResult<Vec<String>> {
    let (program, args) = match (spec.command.is_empty(), spec.args.is_empty()) {
        (false, _) => (&spec.command, &spec.args),
        (true, false) => (&image.config.entrypoint, &spec.args),
        (true, true) => (&image.config.entrypoint, &image.config.cmd),
    };
    let line: Vec<String> = program.iter().chain(args).cloned().collect();
    if line.first().is_none_or(|program| program.is_empty()) {
        return invalid(format!(
            "there is no command: neither the container nor the image {} has one",
            image.reference
        ));
    }
    if line.iter().any(|part| part.contains('\0')) {
        return invalid("an argument of the command has a NUL byte".into());
    }
    Ok(line)
}

fn environment(
    spec: &ContainerSpec,
    image: &OciImage,
    hostname: &str,
) -> CriResult<HashMap<String, String>> {
    let mut env: HashMap<String, String> = HashMap::new();
    env.insert("HOSTNAME".into(), hostname.into());
    for (name, value) in image.config.env.iter().chain(&spec.env) {
        names::variable(name, value)?;
        env.insert(name.clone(), value.clone());
    }
    Ok(env)
}

/// The name of the container: the one it is given, that of the computer if
/// it shares its network, or the start of its id.
fn hostname(request: &ContainerRequest, id: &str) -> CriResult<String> {
    let spec = &request.spec;
    match &spec.hostname {
        Some(name) if name.len() <= 64 && name.split('.').all(is_host_label) => Ok(name.clone()),
        Some(name) => invalid(format!("{name:?} is no host name")),
        None if shares_network(request) => nix::unistd::gethostname()
            .map(|name| name.to_string_lossy().into_owned())
            .map_err(|e| CriError::Runtime(format!("this computer has no name: {e}"))),
        None => Ok(id.chars().take(12).collect()),
    }
}

/// Whether the container has the network of the computer.
fn shares_network(request: &ContainerRequest) -> bool {
    matches!(request.spec.network_mode, NetworkMode::Host)
        || request.namespaces.network == Namespace::Host
}

/// Put the container into the namespaces its pod has already.
fn share_namespaces(made: &mut OciSpec, shared: &PodNamespaces) -> CriResult<()> {
    for (kind, namespace) in [
        ("network", &shared.network),
        ("ipc", &shared.ipc),
        ("uts", &shared.uts),
        ("pid", &shared.pid),
    ] {
        let namespaces = &mut made.linux.namespaces;
        match namespace {
            Namespace::Own => {}
            Namespace::Host => namespaces.retain(|n| n.kind != kind),
            Namespace::At(path) => {
                let Some(path) = path.to_str().filter(|path| path.starts_with('/')) else {
                    return invalid(format!("{path:?} is no namespace"));
                };
                namespaces.retain(|n| n.kind != kind);
                namespaces.push(OciNamespace {
                    kind: kind.into(),
                    path: Some(path.into()),
                });
            }
        }
    }
    if shared.uts != Namespace::Own {
        // The computer or the pod has its name already.
        made.hostname.clear();
    }
    Ok(())
}

/// Write the files a container has its own of, and return the mounts for
/// them.
fn own_files(
    request: &ContainerRequest,
    hostname: &str,
    dir: &Path,
    read_only: bool,
) -> CriResult<Vec<Mount>> {
    let shares_network = shares_network(request);
    let of_this_computer = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let hosts = if shares_network {
        of_this_computer("/etc/hosts")
    } else {
        // There is no address the container has besides loopback.
        format!(
            "127.0.0.1\tlocalhost\n\
             ::1\tlocalhost ip6-localhost ip6-loopback\n\
             fe00::\tip6-localnet\n\
             ff00::\tip6-mcastprefix\n\
             ff02::1\tip6-allnodes\n\
             ff02::2\tip6-allrouters\n\
             127.0.1.1\t{hostname}\n"
        )
    };
    let resolv_conf = match &request.dns {
        Some(dns) => resolv_conf(dns)?,
        None => of_this_computer("/etc/resolv.conf"),
    };
    let folder = dir.join("etc");
    std::fs::create_dir_all(&folder)?;
    let mut mounts = Vec::new();
    for (name, content) in [
        ("hosts", hosts),
        ("hostname", format!("{hostname}\n")),
        ("resolv.conf", resolv_conf),
    ] {
        use std::os::unix::fs::PermissionsExt;
        let path = folder.join(name);
        std::fs::write(&path, content)?;
        // Whoever the container runs as has to be able to read it.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
        mounts.push(Mount {
            source: path,
            destination: Path::new("/etc").join(name),
            read_only,
            mount_type: MountType::Bind,
            propagation: MountPropagation::Private,
        });
    }
    Ok(mounts)
}

fn resolv_conf(dns: &DnsConfig) -> CriResult<String> {
    let word = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic());
    let mut text = String::new();
    if let Some(bad) = dns.searches.iter().find(|s| !word(s) || s.len() > 253) {
        return invalid(format!("{bad:?} is no search domain"));
    }
    if !dns.searches.is_empty() {
        text.push_str(&format!("search {}\n", dns.searches.join(" ")));
    }
    for server in &dns.servers {
        if server.parse::<std::net::IpAddr>().is_err() {
            return invalid(format!("{server:?} is no address of a name server"));
        }
        text.push_str(&format!("nameserver {server}\n"));
    }
    if let Some(bad) = dns.options.iter().find(|o| !word(o)) {
        return invalid(format!("{bad:?} is no option for resolv.conf"));
    }
    if !dns.options.is_empty() {
        text.push_str(&format!("options {}\n", dns.options.join(" ")));
    }
    Ok(text)
}

/// Files below `/proc` that may be mounted over: they only show numbers.
/// The OCI runtimes refuse all others.
const PROC_FILES: [&str; 8] = [
    "cpuinfo",
    "diskstats",
    "loadavg",
    "meminfo",
    "slabinfo",
    "stat",
    "swaps",
    "uptime",
];

/// The mounts of the pod with destinations in one form: absolute, and
/// without anything that leads up.
fn checked_mounts(mounts: &[Mount]) -> CriResult<Vec<Mount>> {
    let mut checked = Vec::new();
    for mount in mounts {
        let refuse = |why: &str| {
            invalid(format!(
                "the mount of {:?} at {:?} is refused: {why}",
                mount.source, mount.destination
            ))
        };
        let mut destination = PathBuf::from("/");
        let mut parts = Vec::new();
        for component in mount.destination.components() {
            match component {
                Component::Normal(part) => {
                    destination.push(part);
                    parts.push(part);
                }
                Component::RootDir | Component::CurDir => {}
                _ => return refuse("the destination leads up"),
            }
        }
        let Some(name) = destination.to_str().filter(|name| !name.contains('\0')) else {
            return refuse("the destination is no text");
        };
        if parts.is_empty() {
            return refuse("nothing can be mounted over the whole root file system");
        }
        if let Some(below) = name.strip_prefix("/proc") {
            let file = below.strip_prefix('/').unwrap_or(below);
            let is_below = below.is_empty() || below.starts_with('/');
            if is_below && !PROC_FILES.contains(&file) {
                return refuse("/proc belongs to the container");
            }
        }
        let mut mount = Mount {
            destination: destination.clone(),
            ..mount.clone()
        };
        if matches!(mount.mount_type, MountType::Tmpfs) {
            mount.source = "tmpfs".into();
        } else {
            let source = &mount.source;
            let leads_up = source.components().any(|c| c == Component::ParentDir);
            if !source.is_absolute() || leads_up {
                return refuse("the source has to be an absolute path without `..`");
            }
            if source.to_str().is_none() {
                return refuse("the source is no text");
            }
            if let Err(e) = std::fs::metadata(source) {
                return refuse(&format!("the source cannot be used: {e}"));
            }
        }
        checked.push(mount);
    }
    Ok(checked)
}

/// `limit` for open files if this program may have `own` itself. Raising it
/// takes a right that not every root has (`CAP_SYS_RESOURCE`).
fn no_more_than(limit: &OciRlimit, own: u64) -> OciRlimit {
    let hard = limit.hard.min(own);
    OciRlimit {
        kind: limit.kind.clone(),
        hard,
        soft: limit.soft.min(hard),
    }
}

/// Zero means "not limited" in a pod and would mean "nothing at all" or an
/// error further down.
fn checked_limits(limits: &ResourceLimits) -> CriResult<ResourceLimits> {
    let largest = i64::MAX as u64;
    for (name, value) in [("memory", limits.memory_limit), ("pids", limits.pids_limit)] {
        if value.is_some_and(|v| v > largest) {
            return invalid(format!("the limit for {name} is larger than {largest}"));
        }
    }
    Ok(ResourceLimits {
        // The range of the kernel.
        cpu_shares: limits
            .cpu_shares
            .filter(|v| *v != 0)
            .map(|v| v.clamp(2, 262_144)),
        cpu_quota: limits.cpu_quota.filter(|v| *v > 0),
        memory_limit: limits.memory_limit.filter(|v| *v != 0),
        pids_limit: limits.pids_limit.filter(|v| *v != 0),
    })
}

/// The limits for a container that is there already.
pub(crate) fn resources(limits: &ResourceLimits) -> CriResult<OciResources> {
    let mut resources = oci_spec::limits(&checked_limits(limits)?);
    resources.memory.swap = resources.memory.limit.filter(|_| swap_can_be_limited());
    Ok(resources)
}

/// A container at its memory limit does not go on in the swap space, so the
/// limit is set for both together. On cgroup v1 that takes a kernel that
/// counts it; on v2 the runtimes leave it out where it is missing.
fn swap_can_be_limited() -> bool {
    crate::cgroup::is_unified()
        || Path::new("/sys/fs/cgroup/memory/memory.memsw.limit_in_bytes").exists()
}

fn selinux_label(label: &SelinuxLabel) -> CriResult<String> {
    let parts = [&label.user, &label.role, &label.kind, &label.level];
    let parts: Vec<&str> = parts.into_iter().flatten().map(String::as_str).collect();
    if parts.len() != 4 || parts.iter().any(|part| part.is_empty()) {
        return invalid("an SELinux label needs user, role, type and level".into());
    }
    Ok(parts.join(":"))
}

/// A seccomp profile in the form of the runtime specification.
fn seccomp_from_file(path: &Path) -> CriResult<OciSeccomp> {
    let failed = |why: String| {
        CriError::Runtime(format!(
            "the seccomp profile {} cannot be used: {why}",
            path.display()
        ))
    };
    if !path.is_absolute() {
        return Err(failed("its path has to be absolute".into()));
    }
    let content = std::fs::read(path).map_err(|e| failed(e.to_string()))?;
    serde_json::from_slice(&content).map_err(|e| failed(e.to_string()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::models::{
        ImageConfig, MountPropagation, MountType, ResourceLimits, RestartPolicy, SeccompProfile,
    };
    use std::collections::HashMap;

    fn spec() -> ContainerSpec {
        ContainerSpec {
            name: "web".into(),
            image: "example.org/web:v1".into(),
            command: vec![],
            args: vec![],
            env: HashMap::new(),
            mounts: vec![],
            resources: ResourceLimits::default(),
            labels: HashMap::new(),
            working_dir: None,
            user: None,
            hostname: Some("web-0".into()),
            network_mode: NetworkMode::Bridge,
            restart_policy: RestartPolicy::Never,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    fn image(entrypoint: &[&str], cmd: &[&str]) -> OciImage {
        OciImage {
            reference: "example.org/web:v1".into(),
            digest: "sha256:x".into(),
            manifest_digest: None,
            layers: vec![],
            config: ImageConfig {
                entrypoint: strings(entrypoint),
                cmd: strings(cmd),
                ..Default::default()
            },
            size_bytes: 0,
            pulled_at: chrono::Utc::now(),
        }
    }

    /// A container's folder with an empty root file system.
    struct Scene(tempfile::TempDir);

    impl Scene {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("merged")).unwrap();
            Self(dir)
        }

        fn prepare(&self, request: &ContainerRequest, image: &OciImage) -> CriResult<OciSpec> {
            prepare(
                request,
                image,
                &Place {
                    id: "0f0e0d0c-0000-4000-8000-000000000001",
                    dir: self.0.path(),
                    rootfs: &self.0.path().join("merged"),
                    cgroups_path: "/cave/default/x".into(),
                },
            )
        }

        fn file(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.path().join("etc").join(name)).unwrap()
        }
    }

    fn prepared(request: impl Into<ContainerRequest>) -> OciSpec {
        Scene::new()
            .prepare(&request.into(), &image(&["/bin/web"], &[]))
            .unwrap()
    }

    fn refused(request: impl Into<ContainerRequest>) -> String {
        Scene::new()
            .prepare(&request.into(), &image(&["/bin/web"], &[]))
            .expect_err("has to be refused")
            .to_string()
    }

    /// The table of the Kubernetes documentation, "Define a Command and
    /// Arguments for a Container".
    #[test]
    fn nobody_gives_more_open_files_than_it_has() {
        let limit = OciRlimit {
            kind: "RLIMIT_NOFILE".into(),
            hard: 524_288,
            soft: 1024,
        };
        for (own, hard, soft) in [
            (u64::MAX, 524_288, 1024),
            (524_288, 524_288, 1024),
            (20_000, 20_000, 1024),
            (256, 256, 256),
        ] {
            let given = no_more_than(&limit, own);
            assert_eq!((given.hard, given.soft), (hard, soft), "{own}");
        }
    }

    #[test]
    fn command_and_args_go_with_entrypoint_and_cmd() {
        let from_image = image(&["/ep-1"], &["foo", "bar"]);
        for (command, args, expected) in [
            (&[][..], &[][..], &["/ep-1", "foo", "bar"][..]),
            (&["/ep-2"], &[], &["/ep-2"]),
            (&[], &["zoo", "boo"], &["/ep-1", "zoo", "boo"]),
            (&["/ep-2"], &["zoo", "boo"], &["/ep-2", "zoo", "boo"]),
        ] {
            let mut spec = spec();
            spec.command = strings(command);
            spec.args = strings(args);
            let made = Scene::new().prepare(&spec.into(), &from_image).unwrap();
            assert_eq!(made.process.args, expected);
        }
    }

    #[test]
    fn an_image_without_a_command_needs_one_from_the_pod() {
        let why = Scene::new()
            .prepare(&spec().into(), &image(&[], &[]))
            .unwrap_err()
            .to_string();
        assert!(why.contains("no command"), "{why}");
        let made = Scene::new()
            .prepare(&spec().into(), &image(&[], &["sh"]))
            .unwrap();
        assert_eq!(made.process.args, ["sh"]);
    }

    #[test]
    fn the_environment_of_the_pod_overrides_that_of_the_image() {
        let mut from_image = image(&["/bin/web"], &[]);
        from_image.config.env = [("PATH", "/opt/bin"), ("LANG", "C"), ("MODE", "image")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let mut spec = spec();
        spec.env = [("MODE", "pod"), ("EMPTY", ""), ("LIST", "a=b=c")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let made = Scene::new().prepare(&spec.into(), &from_image).unwrap();
        assert_eq!(
            made.process.env,
            [
                "EMPTY=",
                "HOSTNAME=web-0",
                "LANG=C",
                "LIST=a=b=c",
                "MODE=pod",
                "PATH=/opt/bin"
            ]
        );
        assert!(prepared(super::tests::spec())
            .process
            .env
            .iter()
            .any(|e| e.starts_with("PATH=/usr/local/sbin:")));
    }

    #[test]
    fn what_cannot_be_an_environment_variable_or_argument_is_refused() {
        for name in ["", "A=B", "A\0B"] {
            let mut spec = spec();
            spec.env.insert(name.into(), "x".into());
            let why = refused(spec);
            assert!(why.contains("environment"), "{name:?}: {why}");
            // What is behind the `=` was meant to be the value.
            assert!(!why.contains('B'), "{why}");
        }
        let mut with_nul = spec();
        with_nul.env.insert("A".into(), "x\0y".into());
        assert!(refused(with_nul).contains("environment"));
        let mut with_nul = spec();
        with_nul.args = strings(&["a\0b"]);
        assert!(refused(with_nul).contains("argument"));
    }

    #[test]
    fn the_working_directory_comes_from_the_pod_or_the_image() {
        let mut from_image = image(&["/bin/web"], &[]);
        let cwd = |spec: ContainerSpec, image: &OciImage| {
            Scene::new()
                .prepare(&spec.into(), image)
                .unwrap()
                .process
                .cwd
        };
        assert_eq!(cwd(spec(), &from_image), "/");
        from_image.config.working_dir = Some("srv".into());
        assert_eq!(cwd(spec(), &from_image), "/srv", "relative to the top");
        let mut own = spec();
        own.working_dir = Some("/data".into());
        assert_eq!(cwd(own, &from_image), "/data");
    }

    /// Nothing but the own network of the container, which has a loopback
    /// interface, or that of the computer.
    #[test]
    fn the_network_is_its_own_or_that_of_the_computer() {
        let kinds = |spec: ContainerSpec| -> Vec<String> {
            let made = prepared(spec);
            made.linux.namespaces.into_iter().map(|n| n.kind).collect()
        };
        assert!(kinds(spec()).contains(&"network".to_string()));
        let mut host = spec();
        host.network_mode = NetworkMode::Host;
        let host = kinds(host);
        assert!(!host.contains(&"network".to_string()));
        for kind in ["pid", "ipc", "uts", "mount"] {
            assert!(host.contains(&kind.to_string()), "{kind}");
        }
    }

    #[test]
    fn a_container_gets_its_own_hosts_hostname_and_resolv_conf() {
        let scene = Scene::new();
        let mut request = ContainerRequest::from(spec());
        request.dns = Some(DnsConfig {
            servers: strings(&["192.0.2.53", "2001:db8::53"]),
            searches: strings(&["ns.svc.cluster.local", "example.org"]),
            options: strings(&["ndots:5", "edns0"]),
        });
        let made = scene.prepare(&request, &image(&["/bin/web"], &[])).unwrap();

        assert_eq!(made.hostname, "web-0");
        assert_eq!(scene.file("hostname"), "web-0\n");
        assert_eq!(
            scene.file("resolv.conf"),
            "search ns.svc.cluster.local example.org\n\
             nameserver 192.0.2.53\nnameserver 2001:db8::53\n\
             options ndots:5 edns0\n"
        );
        let hosts = scene.file("hosts");
        assert!(hosts.contains("127.0.0.1\tlocalhost\n"), "{hosts}");
        assert!(hosts.contains("\tweb-0\n"), "{hosts}");
        for name in ["hosts", "hostname", "resolv.conf"] {
            let mount = made
                .mounts
                .iter()
                .find(|m| m.destination == format!("/etc/{name}"))
                .unwrap();
            assert_eq!(mount.mount_type, "bind");
            assert_eq!(
                Path::new(&mount.source),
                scene.0.path().join("etc").join(name)
            );
            assert!(!mount.options.contains(&"ro".to_string()));
        }
    }

    /// With the network of the computer its files are the right ones.
    #[test]
    fn with_the_network_of_the_computer_come_its_names() {
        let scene = Scene::new();
        let mut spec = spec();
        spec.hostname = None;
        spec.network_mode = NetworkMode::Host;
        let made = scene
            .prepare(&spec.into(), &image(&["/bin/web"], &[]))
            .unwrap();
        let here = nix::unistd::gethostname().unwrap().into_string().unwrap();
        assert_eq!(made.hostname, here);
        let own = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
        assert_eq!(scene.file("hosts"), own);
    }

    #[test]
    fn a_mount_of_the_pod_replaces_a_file_of_the_container() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hosts");
        std::fs::write(&hosts, "").unwrap();
        let mut spec = spec();
        spec.mounts = vec![bind(&hosts, "/etc/hosts")];
        let made = prepared(spec);
        let sources: Vec<&str> = made
            .mounts
            .iter()
            .filter(|m| m.destination == "/etc/hosts")
            .map(|m| m.source.as_str())
            .collect();
        assert_eq!(sources, [hosts.to_str().unwrap()]);
    }

    #[test]
    fn names_and_servers_that_are_none_are_refused() {
        let long = "x".repeat(65);
        for hostname in ["", "a b", "a\nb", "-a", "a..b", long.as_str()] {
            let mut spec = spec();
            spec.hostname = Some(hostname.into());
            let why = refused(spec);
            assert!(why.contains("host name"), "{hostname:?}: {why}");
        }
        let dns = |servers: &[&str], searches: &[&str], options: &[&str]| {
            let mut request = ContainerRequest::from(spec());
            request.dns = Some(DnsConfig {
                servers: strings(servers),
                searches: strings(searches),
                options: strings(options),
            });
            refused(request)
        };
        assert!(dns(&["192.0.2.1\nnameserver 192.0.2.2"], &[], &[]).contains("name server"));
        assert!(dns(&["ns.example.org"], &[], &[]).contains("name server"));
        assert!(dns(&[], &["a b"], &[]).contains("search domain"));
        assert!(dns(&[], &[], &["ndots:5\nnameserver"]).contains("option"));
    }

    fn bind(source: &Path, destination: &str) -> Mount {
        Mount {
            source: source.into(),
            destination: destination.into(),
            read_only: false,
            mount_type: MountType::Bind,
            propagation: MountPropagation::Private,
        }
    }

    #[test]
    fn mounts_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path();
        let refused_mount = |mount: Mount| {
            let mut spec = spec();
            spec.mounts = vec![mount];
            refused(spec)
        };
        for destination in ["", "/", "data/../..", "/a/../b", "/./", "/a\0b", "."] {
            let why = refused_mount(bind(there, destination));
            assert!(why.contains("mount"), "{destination:?}: {why}");
        }
        for source in [
            PathBuf::from("relative"),
            PathBuf::from(""),
            there.join("../x"),
            there.join("missing"),
        ] {
            let why = refused_mount(bind(&source, "/data"));
            assert!(why.contains("mount"), "{source:?}: {why}");
        }
        // Everything of the computer that is under /proc changes when it is
        // mounted over; the runtime allows it for a few files only.
        assert!(refused_mount(bind(there, "/proc/sys")).contains("/proc"));

        let mut spec = spec();
        spec.mounts = vec![bind(there, "data//x/"), bind(there, "/srv")];
        let made = prepared(spec);
        let own: Vec<&str> = made
            .mounts
            .iter()
            .filter(|m| Path::new(&m.source) == there)
            .map(|m| m.destination.as_str())
            .collect();
        assert_eq!(own, ["/srv", "/data/x"]);
    }

    /// A mount into another one has to come after it.
    #[test]
    fn mounts_are_in_the_order_of_their_depth() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec();
        spec.mounts = vec![
            bind(dir.path(), "/data/inner/deep"),
            bind(dir.path(), "/data"),
            bind(dir.path(), "/data/inner"),
        ];
        let made = prepared(spec);
        let own: Vec<&str> = made
            .mounts
            .iter()
            .map(|m| m.destination.as_str())
            .filter(|d| d.starts_with("/data"))
            .collect();
        assert_eq!(own, ["/data", "/data/inner", "/data/inner/deep"]);
        assert_eq!(made.mounts[0].destination, "/proc");
    }

    /// Mounts that the container makes and the computer should see need a
    /// root file system that passes them on.
    #[test]
    fn a_mount_that_goes_both_ways_is_passed_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec();
        spec.mounts = vec![bind(dir.path(), "/data")];
        assert_eq!(prepared(spec.clone()).linux.rootfs_propagation, None);
        spec.mounts[0].propagation = MountPropagation::Bidirectional;
        assert_eq!(
            prepared(spec).linux.rootfs_propagation.as_deref(),
            Some("rshared")
        );
    }

    #[test]
    fn limits_of_zero_are_none() {
        let mut spec = spec();
        spec.resources = ResourceLimits {
            cpu_shares: Some(0),
            cpu_quota: Some(0),
            memory_limit: Some(0),
            pids_limit: Some(0),
        };
        let made = serde_json::to_value(prepared(spec)).unwrap();
        let resources = &made["linux"]["resources"];
        for kind in ["cpu", "memory", "pids"] {
            assert!(resources.get(kind).is_none(), "{kind}: {resources}");
        }
        let mut large = super::tests::spec();
        large.resources.memory_limit = Some(u64::MAX);
        assert!(refused(large).contains("memory"));
    }

    #[test]
    fn the_seccomp_profile_of_a_file_is_the_one_that_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("strict.json");
        let mut request = ContainerRequest::from(spec());
        request.security.seccomp_profile =
            Some(SeccompProfile::Localhost(profile.display().to_string()));
        assert!(refused(request.clone()).contains("strict.json"));

        std::fs::write(
            &profile,
            r#"{ "defaultAction": "SCMP_ACT_KILL", "defaultErrnoRet": 1, "flags": ["SECCOMP_FILTER_FLAG_LOG"],
                 "syscalls": [{ "names": ["read"], "action": "SCMP_ACT_ALLOW", "errnoRet": 5 }] }"#,
        )
        .unwrap();
        let made = serde_json::to_value(prepared(request.clone())).unwrap();
        let used = &made["linux"]["seccomp"];
        assert_eq!(used["defaultAction"], "SCMP_ACT_KILL");
        assert_eq!(used["defaultErrnoRet"], 1);
        assert_eq!(used["flags"][0], "SECCOMP_FILTER_FLAG_LOG");
        assert_eq!(used["syscalls"][0]["errnoRet"], 5);

        std::fs::write(&profile, "{}").unwrap();
        assert!(refused(request).contains("strict.json"));
    }

    #[test]
    fn a_host_with_an_own_order_of_death_passes_none_of_it_on() {
        assert_eq!(prepared(spec()).process.oom_score_adj, Some(0));
        let mut request = ContainerRequest::from(spec());
        request.oom_score_adj = 1000;
        assert_eq!(prepared(request.clone()).process.oom_score_adj, Some(1000));
        request.oom_score_adj = 1001;
        assert!(refused(request).contains("oom_score_adj"));
    }

    #[test]
    fn a_label_or_profile_of_a_security_module_is_passed_on() {
        let mut request = ContainerRequest::from(spec());
        request.security.apparmor_profile = Some("cave-default".into());
        request.security.selinux_label = Some(crate::models::SelinuxLabel {
            user: Some("system_u".into()),
            role: Some("system_r".into()),
            kind: Some("container_t".into()),
            level: Some("s0:c1,c2".into()),
        });
        let made = serde_json::to_value(prepared(request.clone())).unwrap();
        assert_eq!(made["process"]["apparmorProfile"], "cave-default");
        assert_eq!(
            made["process"]["selinuxLabel"],
            "system_u:system_r:container_t:s0:c1,c2"
        );
        request.security.selinux_label.as_mut().unwrap().kind = None;
        assert!(refused(request).contains("SELinux"));
    }

    /// The volumes an image declares are left to the caller, who learns
    /// about them from the configuration of the image.
    #[test]
    fn the_cgroup_and_the_root_are_where_the_caller_says() {
        let made = prepared(spec());
        assert_eq!(made.linux.cgroups_path, "/cave/default/x");
        assert!(made.root.path.ends_with("/merged"));
        assert!(!made.root.readonly);
        let mut request = ContainerRequest::from(spec());
        request.security.readonly_rootfs = true;
        let made = prepared(request);
        assert!(made.root.readonly);
        let hosts = made.mounts.iter().find(|m| m.destination == "/etc/hosts");
        assert!(hosts.unwrap().options.contains(&"ro".to_string()));
    }
}
