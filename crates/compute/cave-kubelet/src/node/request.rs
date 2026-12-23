// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From a container of a pod to what the engine makes it of
//! (`pkg/kubelet/kuberuntime/kuberuntime_container.go`,
//! `pkg/securitycontext`).

use super::config::NodeConfig;
use super::runtime::{labels, Sandbox};
use super::{compute, env, names, podcgroup};
use cave_cri::models::{
    ContainerSpec, Mount, MountPropagation, MountType, NetworkMode, OciImage, ResourceLimits,
    RestartPolicy, SeccompProfile, SecurityContext, SelinuxLabel,
};
use cave_cri::runtime::ContainerRequest;
use k8s_openapi::api::core::v1::{Container, Pod, SeccompProfile as Profile};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// Where a container writes why it ends.
const TERMINATION_LOG: &str = "/dev/termination-log";

/// What was found out for a container before it is made.
pub struct Prepared<'a> {
    pub pod: &'a Pod,
    pub container: &'a Container,
    pub attempt: u32,
    pub image: &'a OciImage,
    pub image_id: &'a str,
    pub sandbox: &'a Sandbox,
    pub env: HashMap<String, String>,
    pub mounts: Vec<Mount>,
    /// The folder of the pod.
    pub folder: &'a Path,
}

/// The cgroup of a pod.
pub fn cgroup(config: &NodeConfig, pod: &Pod) -> String {
    let uid = pod.metadata.uid.as_deref().unwrap_or_default();
    podcgroup::path(&config.cgroup_root, compute::qos_class(pod), uid)
}

/// The folder for the logs of a pod.
pub fn log_folder(config: &NodeConfig, pod: &Pod) -> PathBuf {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let meta = &pod.metadata;
    let (namespace, name, uid) = (text(&meta.namespace), text(&meta.name), text(&meta.uid));
    config.log_root.join(format!("{namespace}_{name}_{uid}"))
}

pub fn log_file(config: &NodeConfig, pod: &Pod, container: &str, attempt: u32) -> PathBuf {
    let folder = log_folder(config, pod).join(container);
    folder.join(format!("{attempt}.log"))
}

/// The file a container writes its last words to.
pub fn message_file(folder: &Path, container: &str, attempt: u32) -> PathBuf {
    folder
        .join("containers")
        .join(container)
        .join(format!("{attempt}.message"))
}

/// Remove what the container with the number `attempt` wrote: its log, with
/// the files it was rotated to, and its last words.
pub fn remove_files(log: &Path, message: &Path) -> std::io::Result<()> {
    let gone = |file: &Path| match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    gone(message)?;
    let name = log.file_name().unwrap_or_default().to_string_lossy();
    let older = format!("{name}.");
    let folder = log.parent().map(std::fs::read_dir);
    for entry in folder.into_iter().flatten().flatten() {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&older) {
            gone(&entry.path())?;
        }
    }
    gone(log)
}

fn bind(source: PathBuf, destination: &str) -> Mount {
    Mount {
        source,
        destination: destination.into(),
        read_only: false,
        mount_type: MountType::Bind,
        propagation: MountPropagation::Private,
    }
}

/// The request for the engine. An error is one of the pod
/// (`CreateContainerConfigError`).
pub fn build(config: &NodeConfig, prepared: Prepared<'_>) -> Result<ContainerRequest, String> {
    let Prepared {
        pod,
        container,
        attempt,
        image,
        image_id,
        sandbox,
        env,
        mut mounts,
        folder,
    } = prepared;
    let spec = pod.spec.clone().unwrap_or_default();
    if container
        .volume_devices
        .as_ref()
        .is_some_and(|d| !d.is_empty())
    {
        return Err("volumeDevices are not supported on this node".into());
    }
    let expanded = |list: &Option<Vec<String>>| -> Vec<String> {
        let list = list.iter().flatten();
        list.map(|text| env::expand(text, |name| env.get(name).cloned()))
            .collect()
    };
    let (command, args) = (expanded(&container.command), expanded(&container.args));

    // What the pod mounts itself counts more.
    let is_free = |mounts: &[Mount], path: &str| {
        !mounts
            .iter()
            .any(|mount| mount.destination == Path::new(path))
    };
    if is_free(&mounts, "/etc/hosts") {
        mounts.push(bind(folder.join("etc-hosts"), "/etc/hosts"));
    }
    let path = container.termination_message_path.as_deref();
    let path = path
        .filter(|path| !path.is_empty())
        .unwrap_or(TERMINATION_LOG);
    if is_free(&mounts, path) {
        let file = message_file(folder, &container.name, attempt);
        write_message_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        mounts.push(bind(file, path));
    }

    let of_node = std::fs::read_to_string(&config.resolv_conf).unwrap_or_default();
    let dns = names::dns(pod, &config.cluster_dns, &config.cluster_domain, &of_node)?;
    let host_network = spec.host_network == Some(true);
    let names = names::of_pod(pod, &config.cluster_domain);
    let limits = compute::container_limits(container);
    let memory = config.capacity.get("memory").copied().unwrap_or(0);
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let labels = [
        (labels::POD_UID, text(&pod.metadata.uid)),
        (labels::POD_NAME, text(&pod.metadata.name)),
        (labels::POD_NAMESPACE, text(&pod.metadata.namespace)),
        (labels::CONTAINER, container.name.clone()),
        (labels::ATTEMPT, attempt.to_string()),
        (labels::IMAGE_ID, image_id.to_string()),
    ];
    let log_path = log_file(config, pod, &container.name, attempt);
    if let Some(folder) = log_path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    Ok(ContainerRequest {
        security: security(config, pod, container, image)?,
        spec: ContainerSpec {
            name: container.name.clone(),
            image: text(&container.image),
            command,
            args,
            env,
            mounts,
            resources: ResourceLimits {
                cpu_shares: Some(limits.cpu_shares),
                cpu_quota: limits.cpu_quota,
                memory_limit: limits.memory.map(|memory| memory as u64),
                pids_limit: None,
            },
            labels: labels.map(|(name, value)| (name.to_string(), value)).into(),
            working_dir: container.working_dir.clone().filter(|dir| !dir.is_empty()),
            user: None,
            hostname: (!host_network).then_some(names.host),
            network_mode: match host_network {
                true => NetworkMode::Host,
                false => NetworkMode::Bridge,
            },
            restart_policy: RestartPolicy::Never,
        },
        dns: Some(dns),
        log_path: Some(log_path),
        log: config.log.clone(),
        cgroup_parent: Some(cgroup(config, pod)),
        oom_score_adj: compute::oom_score_adj(pod, container, memory),
        sandbox_id: Some(sandbox.id),
        namespaces: sandbox.namespaces.clone(),
    })
}

fn write_message_file(file: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(file, "")?;
    // Whoever the container runs as writes to it.
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o666))
}

fn security(
    config: &NodeConfig,
    pod: &Pod,
    container: &Container,
    image: &OciImage,
) -> Result<SecurityContext, String> {
    let nothing = Default::default();
    let own = container.security_context.as_ref().unwrap_or(&nothing);
    let nothing = Default::default();
    let spec = pod.spec.as_ref();
    let whole = spec
        .and_then(|s| s.security_context.as_ref())
        .unwrap_or(&nothing);
    let number = |what: &str, id: Option<i64>| -> Result<Option<u32>, String> {
        let id = id.map(|id| u32::try_from(id).map_err(|_| format!("{what} {id} is out of range")));
        id.transpose()
    };
    if own
        .proc_mount
        .as_deref()
        .is_some_and(|kind| kind != "Default")
    {
        return Err("procMount: Unmasked is not supported on this node".into());
    }
    let user = number("runAsUser", own.run_as_user.or(whole.run_as_user))?;
    let non_root = own.run_as_non_root.or(whole.run_as_non_root) == Some(true);
    if non_root {
        check_non_root(user, image.config.user.as_deref())?;
    }
    let mut groups = Vec::new();
    let more = whole.supplemental_groups.iter().flatten().copied();
    for group in more.chain(whole.fs_group) {
        groups.extend(number("the group", Some(group))?);
    }
    let caps = own.capabilities.clone().unwrap_or_default();
    let privileged = own.privileged == Some(true);
    let profile = own
        .seccomp_profile
        .as_ref()
        .or(whole.seccomp_profile.as_ref());
    let apparmor = own
        .app_armor_profile
        .as_ref()
        .or(whole.app_armor_profile.as_ref());
    let has_apparmor = std::fs::read("/sys/module/apparmor/parameters/enabled");
    let has_apparmor = has_apparmor.is_ok_and(|enabled| enabled.starts_with(b"Y"));
    let apparmor = match apparmor.map(|profile| profile.type_.as_str()) {
        Some("Localhost") if !has_apparmor => {
            return Err("AppArmor is not enabled on this node".into());
        }
        Some("Localhost") => apparmor.and_then(|profile| profile.localhost_profile.clone()),
        Some("Unconfined") if has_apparmor => Some("unconfined".into()),
        _ => None,
    };
    let selinux = own
        .se_linux_options
        .as_ref()
        .or(whole.se_linux_options.as_ref());
    let has_selinux = Path::new("/sys/fs/selinux/enforce").exists();
    Ok(SecurityContext {
        run_as_user: user,
        run_as_group: number("runAsGroup", own.run_as_group.or(whole.run_as_group))?,
        supplemental_groups: groups,
        run_as_non_root: non_root,
        readonly_rootfs: own.read_only_root_filesystem == Some(true),
        allow_privilege_escalation: own.allow_privilege_escalation != Some(false),
        privileged,
        capabilities_add: caps.add.unwrap_or_default(),
        capabilities_drop: caps.drop.unwrap_or_default(),
        seccomp_profile: Some(seccomp(config, profile)?),
        apparmor_profile: apparmor,
        selinux_label: selinux.filter(|_| has_selinux).map(|label| SelinuxLabel {
            user: label.user.clone(),
            role: label.role.clone(),
            kind: label.type_.clone(),
            level: label.level.clone(),
        }),
    })
}

/// `verifyRunAsNonRoot` of
/// `pkg/kubelet/kuberuntime/security_context_others.go`.
fn check_non_root(user: Option<u32>, of_image: Option<&str>) -> Result<(), String> {
    match user {
        Some(0) => return Err("container's runAsUser breaks non-root policy".into()),
        Some(_) => return Ok(()),
        None => {}
    }
    let name = of_image.unwrap_or("").split(':').next().unwrap_or("");
    match name.parse::<u32>() {
        Ok(0) => Err("container has runAsNonRoot and image will run as root".into()),
        Ok(_) => Ok(()),
        Err(_) if name.is_empty() => {
            Err("container has runAsNonRoot and image will run as root".into())
        }
        Err(_) => Err(format!(
            "container has runAsNonRoot and image has non-numeric user ({name}), cannot verify \
             user is non-root"
        )),
    }
}

fn seccomp(config: &NodeConfig, profile: Option<&Profile>) -> Result<SeccompProfile, String> {
    let Some(profile) = profile else {
        return Ok(match config.seccomp_default {
            true => SeccompProfile::RuntimeDefault,
            false => SeccompProfile::Unconfined,
        });
    };
    match profile.type_.as_str() {
        "RuntimeDefault" => Ok(SeccompProfile::RuntimeDefault),
        "Unconfined" => Ok(SeccompProfile::Unconfined),
        "Localhost" => {
            let name = profile.localhost_profile.as_deref().unwrap_or_default();
            let plain = |part| matches!(part, Component::Normal(_));
            if name.is_empty() || !Path::new(name).components().all(plain) {
                return Err(format!(
                    "{name:?} is no seccomp profile below the folder for them"
                ));
            }
            let path = config.root.join("seccomp").join(name);
            Ok(SeccompProfile::Localhost(path.display().to_string()))
        }
        other => Err(format!("the seccomp profile type {other:?} is unknown")),
    }
}
