// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The work for a pod that takes time: making its sandbox, starting and
//! stopping its containers, giving everything back. The worker of the pod
//! (`worker.rs`) says what is to be done and hears what came of it.

use super::cluster::{Lookup, Problem};
use super::env::{self, Surroundings};
use super::images::{credentials, full_name, policy, PullPolicy};
use super::pods::Shared;
use super::probing::{self, Target};
use super::runtime::{labels, CreateError, HostPort, LookError, NetworkPod, Sandbox};
use super::state::{is_sidecar, Instance, InstanceState};
use super::worker::{Message, Step};
use super::{compute, names, record, request};
use crate::probe::{HttpScheme, ProbeAction, ProbeKind, ProbeResult, ProbeSpec};
use cave_cri::auth::AuthScheme;
use cave_cri::models::OciImage;
use cave_cri::pod_sandbox::SandboxRequest;
use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::{Container, HTTPGetAction, LifecycleHandler, Pod, Probe};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Everybody gets this long to end, however short the grace period is.
pub(super) const LEAST_GRACE: Duration = Duration::from_secs(2);
/// The pauses before something is tried again that has to be given back.
const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// One pod and everything its work needs.
#[derive(Clone)]
pub struct Site {
    pub shared: Arc<Shared>,
    pub pod: Arc<Pod>,
    pub uid: String,
    pub messages: mpsc::UnboundedSender<Message>,
}

impl Site {
    pub fn folder(&self) -> PathBuf {
        self.shared.volumes.folder(&self.uid)
    }

    pub fn say(&self, message: Message) {
        self.messages.send(message).ok();
    }

    /// Events are written by somebody else: the pod does not wait for them.
    pub fn event(&self, reason: &str, message: &str) {
        self.shared.event(&self.pod, false, reason, message);
    }

    pub fn warning(&self, reason: &str, message: &str) {
        tracing::warn!(pod = self.pod.metadata.name, "{reason}: {message}");
        self.shared.event(&self.pod, true, reason, message);
    }

    fn uses_host_network(&self) -> bool {
        self.pod.spec.as_ref().and_then(|spec| spec.host_network) == Some(true)
    }

    pub fn surroundings(&self, ips: &[IpAddr]) -> Surroundings {
        let host_ips = self.shared.addresses.get();
        Surroundings {
            pod_ips: match self.uses_host_network() {
                true => host_ips.clone(),
                false => ips.to_vec(),
            },
            host_ips,
            allocatable: self.shared.parts.config.allocatable(),
        }
    }

    pub fn network_pod(&self, sandbox: Uuid) -> NetworkPod {
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        NetworkPod {
            sandbox,
            namespace: text(&self.pod.metadata.namespace),
            name: text(&self.pod.metadata.name),
            uid: self.uid.clone(),
            ports: match self.uses_host_network() {
                true => vec![],
                false => host_ports(&self.pod),
            },
        }
    }

    pub fn target(&self, sandbox: &Sandbox, ips: &[IpAddr]) -> Target {
        Target {
            ip: self.surroundings(ips).pod_ips.first().copied(),
            netns: sandbox.netns.clone(),
        }
    }
}

/// The ports of the node a pod wants.
pub fn host_ports(pod: &Pod) -> Vec<HostPort> {
    let spec = pod.spec.iter();
    let containers = spec.flat_map(|s| {
        let init = s.init_containers.iter().flatten().filter(|c| is_sidecar(c));
        init.chain(&s.containers)
    });
    let ports = containers.flat_map(|c| c.ports.iter().flatten());
    let ports = ports.filter_map(|port| {
        Some(HostPort {
            host_ip: port.host_ip.as_ref().and_then(|ip| ip.parse().ok()),
            host_port: u16::try_from(port.host_port?)
                .ok()
                .filter(|port| *port > 0)?,
            container_port: u16::try_from(port.container_port).ok()?,
            protocol: port.protocol.clone().unwrap_or_else(|| "TCP".into()),
        })
    });
    ports.collect()
}

// ── the sandbox ─────────────────────────────────────────────────────────────

/// What a pod asks for that is not there. Leaving it out would give the pod
/// something else than it relies on.
fn unsupported(pod: &Pod) -> Option<String> {
    let spec = pod.spec.as_ref()?;
    if spec.host_users == Some(false) {
        return Some("hostUsers: false needs user namespaces, which this node has not".into());
    }
    let class = spec
        .runtime_class_name
        .as_ref()
        .filter(|name| !name.is_empty());
    class.map(|name| format!("the runtime class {name:?} is not known on this node"))
}

/// Make everything the containers of the pod need: volumes, cgroup,
/// namespaces, network. Nothing of a try that failed is left but folders.
pub async fn set_up(site: Site, cancel: CancellationToken) {
    let made = set_up_or_say_why(&site, &cancel).await;
    if let Err(Some((reason, why))) = &made {
        site.warning(reason, why);
    }
    site.say(Message::SetUp(made.map_err(drop)));
}

async fn set_up_or_say_why(
    site: &Site,
    cancel: &CancellationToken,
) -> Result<(Sandbox, Vec<IpAddr>), Option<(&'static str, String)>> {
    const SANDBOX: &str = "FailedCreatePodSandBox";
    let parts = &site.shared.parts;
    let failed = |why: String| Some((SANDBOX, format!("Failed to create pod sandbox: {why}")));
    if let Some(why) = unsupported(&site.pod) {
        return Err(failed(why));
    }
    let folder = site.folder();
    record::private_folder(&folder).map_err(|e| failed(e.to_string()))?;
    let around = site.surroundings(&[]);
    let volumes = site.shared.volumes.prepare(&site.pod, &around);
    tokio::select! {
        done = volumes => done.map_err(|why| Some(("FailedMount", why)))?,
        () = cancel.cancelled() => return Err(None),
    }
    let cgroup = request::cgroup(&parts.config, &site.pod);
    let limits = compute::pod_limits(&site.pod);
    parts
        .runtime
        .make_cgroup(&cgroup, &limits)
        .await
        .map_err(failed)?;

    let request = sandbox_request(site, cgroup);
    let sandbox = parts
        .runtime
        .create_sandbox(request)
        .await
        .map_err(failed)?;
    let network = site.network_pod(sandbox.id);
    let attached = match &sandbox.netns {
        Some(netns) => parts.network.attach(&network, netns).await,
        None => Ok(vec![]),
    };
    let done = attached.and_then(|ips| {
        write_hosts(site, &ips).map_err(|e| format!("the hosts file: {e}"))?;
        Ok(ips)
    });
    match done {
        Ok(ips) => Ok((sandbox, ips)),
        Err(why) => {
            if let Err(why) = release_sandbox(site, sandbox.id).await {
                tracing::warn!(pod = %site.uid, "a sandbox stays: {why}");
                site.say(Message::SandboxStays(sandbox.id));
            }
            Err(failed(format!("failed to set up the network: {why}")))
        }
    }
}

fn sandbox_request(site: &Site, cgroup: String) -> SandboxRequest {
    let config = &site.shared.parts.config;
    let spec = site.pod.spec.clone().unwrap_or_default();
    let context = spec.security_context.unwrap_or_default();
    let sysctls = context.sysctls.into_iter().flatten();
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let labels = [
        (labels::POD_UID, site.uid.clone()),
        (labels::POD_NAME, text(&site.pod.metadata.name)),
        (labels::POD_NAMESPACE, text(&site.pod.metadata.namespace)),
    ];
    SandboxRequest {
        hostname: names::of_pod(&site.pod, &config.cluster_domain).host,
        host_network: spec.host_network == Some(true),
        host_ipc: spec.host_ipc == Some(true),
        host_pid: spec.host_pid == Some(true),
        share_process_namespace: spec.share_process_namespace == Some(true),
        sysctls: sysctls.map(|s| (s.name, s.value)).collect(),
        shm_bytes: None,
        cgroup_parent: Some(cgroup),
        labels: labels.map(|(name, value)| (name.to_string(), value)).into(),
    }
}

fn write_hosts(site: &Site, ips: &[IpAddr]) -> std::io::Result<()> {
    let config = &site.shared.parts.config;
    let names = names::of_pod(&site.pod, &config.cluster_domain);
    let of_host = site.uses_host_network().then(|| {
        let file = std::fs::read_to_string("/etc/hosts");
        file.unwrap_or_default()
    });
    let content = names::hosts_file(&site.pod, &names, ips, of_host.as_deref());
    let path = site.folder().join("etc-hosts");
    std::fs::write(&path, content)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
}

/// Give a sandbox back, with its network.
pub async fn release_sandbox(site: &Site, id: Uuid) -> Result<(), String> {
    let parts = &site.shared.parts;
    if !site.uses_host_network() {
        parts.network.detach(&site.network_pod(id)).await?;
    }
    parts.runtime.remove_sandbox(id).await
}

/// The same until it is done.
pub async fn release_in_the_end(site: Site, id: Uuid) {
    let mut pause = FIRST_PAUSE;
    while let Err(why) = release_sandbox(&site, id).await {
        tracing::warn!(pod = %site.uid, "an old sandbox stays: {why}");
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
    site.say(Message::SandboxReleased(id));
}

// ── a container ─────────────────────────────────────────────────────────────

/// Which container is to be started.
pub struct Start {
    pub name: String,
    pub attempt: u32,
    pub sandbox: Sandbox,
    pub ips: Vec<IpAddr>,
    /// The container before it.
    pub last: Option<Uuid>,
}

/// Start a container: its image, its configuration, itself, its hook. Every
/// step is told, and the last message is always [`Step::Over`].
pub async fn start(site: Site, start: Start, cancel: CancellationToken) {
    let name = start.name.clone();
    let tell = |step| site.say(Message::Step(name.clone(), step));
    if let Some(problem) = start_steps(&site, start, &cancel, &tell).await {
        if let Some((reason, why)) = problem.event() {
            site.warning(reason, &why);
        }
        tell(problem);
    }
    tell(Step::Over);
}

/// Remove a container nobody needs any more, and before it the files it
/// wrote: they are not found again without it.
pub async fn remove_container(
    site: &Site,
    name: &str,
    attempt: u32,
    id: Uuid,
) -> Result<(), String> {
    let parts = &site.shared.parts;
    let log = request::log_file(&parts.config, &site.pod, name, attempt);
    let message = request::message_file(&site.folder(), name, attempt);
    let files = tokio::task::spawn_blocking(move || request::remove_files(&log, &message));
    if let Ok(Err(why)) = files.await {
        tracing::warn!(container = %id, "its files stay: {why}");
    }
    parts.runtime.remove(id).await
}

/// Returns the step that could not be done.
async fn start_steps(
    site: &Site,
    start: Start,
    cancel: &CancellationToken,
    tell: &(impl Fn(Step) + Sync),
) -> Option<Step> {
    let parts = &site.shared.parts;
    let Start {
        name,
        attempt,
        sandbox,
        ips,
        last,
    } = start;
    let container = find(&site.pod, &name)?;
    // An image that was just found must not be removed before it is used.
    let images_stay = site.shared.images_used.read().await;
    let image = tokio::select! {
        image = image(site, container) => image,
        () = cancel.cancelled() => return None,
    };
    let image = match image {
        Ok(image) => image,
        Err(problem) => return Some(problem),
    };
    let around = site.surroundings(&ips);
    let env = tokio::select! {
        env = environment(site, container, &around, last) => env,
        () = cancel.cancelled() => return None,
    };
    let image_id = image_id(&image);
    let request = env.and_then(|env| {
        let mounts = site.shared.volumes.mounts(&site.pod, container, &env)?;
        let prepared = request::Prepared {
            pod: &site.pod,
            container,
            attempt,
            image: &image,
            image_id: &image_id,
            sandbox: &sandbox,
            env,
            mounts,
            folder: &site.folder(),
        };
        request::build(&parts.config, prepared)
    });
    let request = match request {
        Ok(request) => request,
        Err(why) => return Some(Step::BadConfig(why)),
    };
    if cancel.is_cancelled() {
        return None;
    }
    let id = match parts.runtime.create(request, &image).await {
        Ok(id) => id,
        Err(CreateError::Program(why)) => return Some(Step::NoProgram(why)),
        Err(CreateError::Other(why)) => return Some(Step::NotCreated(why)),
    };
    drop(images_stay);
    tell(Step::Created(Instance {
        id,
        attempt,
        sandbox: sandbox.id,
        image: container.image.clone().unwrap_or_default(),
        image_id,
        state: InstanceState::Created,
    }));
    site.event("Created", &format!("Container created: {name}"));
    if cancel.is_cancelled() {
        return None;
    }
    if let Err(why) = parts.runtime.start(id).await {
        return Some(Step::NotStarted(id, why));
    }
    tell(Step::Started(id, parts.clock.now()));
    site.event("Started", &format!("Container started: {name}"));
    let hook = container
        .lifecycle
        .as_ref()
        .and_then(|l| l.post_start.as_ref());
    if let Some(hook) = hook {
        let target = site.target(&sandbox, &ips);
        let done = tokio::select! {
            done = run_hook(site, container, id, hook, &target) => done,
            () = cancel.cancelled() => return None,
        };
        if let Err(why) = done {
            return Some(Step::HookFailed(id, why));
        }
    }
    tell(Step::Complete(id));
    None
}

/// The environment of a container. While the apiserver is away it is that of
/// the last one.
async fn environment(
    site: &Site,
    container: &Container,
    around: &Surroundings,
    last: Option<Uuid>,
) -> Result<HashMap<String, String>, String> {
    let parts = &site.shared.parts;
    match env::of_container(&site.pod, container, around, &*parts.cluster).await {
        Ok(env) => Ok(env),
        Err(Problem::Refused(why)) => Err(why),
        Err(Problem::Away(why)) => {
            let last = match last {
                Some(last) => parts.runtime.state(last).await.ok(),
                None => None,
            };
            last.map(|last| last.env).ok_or(why)
        }
    }
}

pub fn find<'a>(pod: &'a Pod, name: &str) -> Option<&'a Container> {
    let spec = pod.spec.as_ref()?;
    let mut all = spec
        .init_containers
        .iter()
        .flatten()
        .chain(&spec.containers);
    all.find(|container| container.name == name)
}

/// `name@digest`, as Kubernetes shows it.
fn image_id(image: &OciImage) -> String {
    let name = cave_cri::models::ImageReference::parse(&image.reference);
    let digest = image.manifest_digest.as_ref().unwrap_or(&image.digest);
    format!("{}/{}@{digest}", name.registry, name.repository)
}

async fn image(site: &Site, container: &Container) -> Result<OciImage, Step> {
    let parts = &site.shared.parts;
    let shown = container.image.as_deref().unwrap_or_default();
    let name = full_name(shown).map_err(|why| {
        let why = format!("Failed to apply default image tag {shown:?}: {why}");
        Step::NoImage("InvalidImageName", why)
    })?;
    let policy = policy(container.image_pull_policy.as_deref(), shown);
    let found = (policy != PullPolicy::Always).then(|| parts.images.find(&name));
    if let Some(image) = found.flatten() {
        let message = format!("Container image {shown:?} already present on machine");
        site.event("Pulled", &message);
        return Ok(image);
    }
    if policy == PullPolicy::Never {
        let why = format!("Container image {shown:?} is not present with pull policy of Never");
        return Err(Step::NoImage("ErrImageNeverPull", why));
    }
    site.event("Pulling", &format!("Pulling image {shown:?}"));
    let begin = parts.clock.now();
    let secrets = pull_secrets(site, shown).await;
    match parts.images.pull(&name, &secrets).await {
        Ok(image) => {
            let time = (parts.clock.now() - begin).num_milliseconds();
            let (time, size) = (time as f64 / 1000.0, image.size_bytes);
            let message = format!(
                "Successfully pulled image {shown:?} in {time}s. Image size: {size} bytes."
            );
            site.event("Pulled", &message);
            Ok(image)
        }
        Err(why) => {
            let why = format!("failed to pull image {shown:?}: {why}");
            Err(Step::NoImage("ErrImagePull", why))
        }
    }
}

/// The passwords the pod has for the registry of `image`. A secret that is
/// missing is left out: the image may be for everybody.
async fn pull_secrets(site: &Site, image: &str) -> Vec<AuthScheme> {
    let spec = site.pod.spec.as_ref();
    let namespace = site.pod.metadata.namespace.as_deref().unwrap_or("default");
    let mut found = Vec::new();
    for secret in spec
        .iter()
        .flat_map(|spec| spec.image_pull_secrets.iter().flatten())
    {
        let name = &secret.name;
        let cluster = &site.shared.parts.cluster;
        let secret = match cluster.secret(namespace, name).await {
            Ok(Lookup::Found(secret)) => secret,
            Ok(Lookup::Missing(why)) | Err(why) => {
                let message = format!("Unable to retrieve the image pull secret {name}: {why}");
                site.warning("FailedToRetrieveImagePullSecret", &message);
                continue;
            }
        };
        let data = secret.data.unwrap_or_default();
        let forms = [(".dockerconfigjson", false), (".dockercfg", true)];
        for (key, is_old) in forms {
            let Some(content) = data.get(key) else {
                continue;
            };
            match credentials(&content.0, is_old, image) {
                Ok(more) => found.extend(more),
                Err(why) => tracing::warn!(secret = %name, "{why}"),
            }
        }
    }
    found
}

// ── hooks and probes ────────────────────────────────────────────────────────

fn port(container: &Container, port: &IntOrString) -> Option<u16> {
    let number = match port {
        IntOrString::Int(number) => *number,
        IntOrString::String(name) => {
            let mut ports = container.ports.iter().flatten();
            match ports.find(|port| port.name.as_ref() == Some(name)) {
                Some(port) => port.container_port,
                None => name.parse().ok()?,
            }
        }
    };
    u16::try_from(number).ok().filter(|port| *port > 0)
}

fn http_action(container: &Container, get: &HTTPGetAction) -> Option<ProbeAction> {
    let headers = get.http_headers.iter().flatten();
    Some(ProbeAction::HttpGet {
        scheme: match get.scheme.as_deref() {
            Some("HTTPS") => HttpScheme::Https,
            _ => HttpScheme::Http,
        },
        host: get.host.clone(),
        port: port(container, &get.port)?,
        path: get.path.clone().unwrap_or_else(|| "/".into()),
        http_headers: headers.map(|h| (h.name.clone(), h.value.clone())).collect(),
    })
}

/// What a probe of a container is in numbers. `None` if it names a port that
/// is not there.
pub fn probe_spec(container: &Container, kind: ProbeKind, probe: &Probe) -> Option<ProbeSpec> {
    let action = if let Some(exec) = &probe.exec {
        ProbeAction::Exec {
            command: exec.command.clone().unwrap_or_default(),
        }
    } else if let Some(get) = &probe.http_get {
        http_action(container, get)?
    } else if let Some(tcp) = &probe.tcp_socket {
        ProbeAction::TcpSocket {
            host: tcp.host.clone(),
            port: port(container, &tcp.port)?,
        }
    } else if let Some(grpc) = &probe.grpc {
        ProbeAction::Grpc {
            port: u16::try_from(grpc.port).ok()?,
            service: grpc.service.clone(),
        }
    } else {
        return None;
    };
    let number = |value: Option<i32>, usual: u32| {
        let value = value.and_then(|value| u32::try_from(value).ok());
        value.filter(|value| *value > 0).unwrap_or(usual)
    };
    let grace = probe.termination_grace_period_seconds;
    Some(ProbeSpec {
        kind,
        action,
        initial_delay_seconds: number(probe.initial_delay_seconds, 0),
        period_seconds: number(probe.period_seconds, 10),
        timeout_seconds: number(probe.timeout_seconds, 1),
        success_threshold: number(probe.success_threshold, 1),
        failure_threshold: number(probe.failure_threshold, 3),
        termination_grace_period_seconds: grace.and_then(|grace| u32::try_from(grace).ok()),
    })
}

/// Ask a container again and again until somebody ends this.
pub async fn probe(
    site: Site,
    name: String,
    id: Uuid,
    spec: ProbeSpec,
    target: Target,
    since: DateTime<Utc>,
) {
    let clock = &site.shared.parts.clock;
    // The clock may have been set back since then.
    let first =
        since.min(clock.now()) + chrono::Duration::seconds(spec.initial_delay_seconds.into());
    clock.until(Some(first)).await;
    let period = Duration::from_secs(spec.period_seconds.into());
    let mut ticks = tokio::time::interval(period);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let (result, text) = match &spec.action {
            ProbeAction::Exec { command } => {
                let patience = Duration::from_secs(spec.timeout_seconds.into());
                let done = site.shared.parts.runtime.exec(id, command);
                match tokio::time::timeout(patience, done).await {
                    Ok(Ok(done)) if done.exit_code == 0 => (ProbeResult::Success, done.text),
                    Ok(Ok(done)) => (ProbeResult::Failure, done.text),
                    Ok(Err(why)) => (ProbeResult::Unknown, why),
                    Err(_) => {
                        let why = format!("command timed out after {}s", patience.as_secs());
                        (ProbeResult::Failure, why)
                    }
                }
            }
            _ => probing::ask(&spec, &target).await,
        };
        site.say(Message::Probed {
            name: name.clone(),
            id,
            kind: spec.kind,
            result,
            text,
        });
    }
}

/// Run a hook of a container. The error says why it failed.
async fn run_hook(
    site: &Site,
    container: &Container,
    id: Uuid,
    hook: &LifecycleHandler,
    target: &Target,
) -> Result<(), String> {
    if let Some(exec) = &hook.exec {
        let command = exec.command.clone().unwrap_or_default();
        let done = site.shared.parts.runtime.exec(id, &command).await?;
        return match done.exit_code {
            0 => Ok(()),
            code => Err(format!(
                "{command:?} exited with {code}: {}",
                done.text.trim()
            )),
        };
    }
    if let Some(sleep) = &hook.sleep {
        let seconds = u64::try_from(sleep.seconds).unwrap_or(0);
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        return Ok(());
    }
    let action = match (&hook.http_get, &hook.tcp_socket) {
        (Some(get), _) => http_action(container, get),
        // Kubernetes keeps it in its format and has never run it.
        (None, Some(_)) => return Err("a hook with tcpSocket cannot be run".into()),
        (None, None) => return Ok(()),
    };
    let mut spec = ProbeSpec::tcp(1);
    spec.action = action.ok_or("the hook names a port that is not there")?;
    spec.timeout_seconds = 30;
    match probing::ask(&spec, target).await {
        (ProbeResult::Success, _) => Ok(()),
        (_, why) => Err(why),
    }
}

// ── ending ──────────────────────────────────────────────────────────────────

/// A container that is to be stopped.
#[derive(Debug, Clone)]
pub struct Stop {
    pub name: String,
    pub id: Uuid,
}

/// Stop a container by `until` at the latest: its hook, its signal, and its
/// end. `until` can come closer meanwhile.
pub async fn stop(
    site: &Site,
    stop: &Stop,
    why: &str,
    mut until: watch::Receiver<DateTime<Utc>>,
    target: &Target,
) {
    let parts = &site.shared.parts;
    let left = |until: &watch::Receiver<DateTime<Utc>>| {
        let left = (*until.borrow() - parts.clock.now()).to_std();
        // Whole seconds, so that nothing is lost by a moment.
        let left = left.unwrap_or_default().as_millis().div_ceil(1000);
        Duration::from_secs(left as u64)
    };
    site.event("Killing", why);
    let container = find(&site.pod, &stop.name);
    let hook = container.and_then(|c| Some((c, c.lifecycle.as_ref()?.pre_stop.as_ref()?)));
    let mut is_over = false;
    if let Some((container, hook)) = hook {
        let mut can_change = true;
        let work = run_hook(site, container, stop.id, hook, target);
        tokio::pin!(work);
        let done = loop {
            let limit = *until.borrow_and_update();
            tokio::select! {
                done = &mut work => break done,
                () = parts.clock.until(Some(limit)) => {
                    is_over = true;
                    break Err("the grace period is over".into());
                }
                changed = until.changed(), if can_change => can_change = changed.is_ok(),
            }
        };
        if let Err(why) = done {
            let message = format!("PreStopHook failed: {why}");
            site.warning("FailedPreStopHook", &message);
        }
    }
    let mut tries = 0;
    loop {
        until.borrow_and_update();
        let grace = match is_over {
            true => LEAST_GRACE,
            false => left(&until).max(LEAST_GRACE),
        };
        let done = tokio::select! {
            done = parts.runtime.stop(stop.id, grace) => done,
            Ok(()) = until.changed() => continue,
        };
        match done {
            Ok(()) => return,
            Err(e) => {
                // One that has ended or is gone needs no stopping.
                match parts.runtime.state(stop.id).await {
                    Ok(seen) if has_ended(&seen) => return,
                    Err(LookError::NotFound(_)) => return,
                    // It runs, or nobody can say.
                    _ => {}
                }
                tries += 1;
                tracing::warn!(container = %stop.name, "cannot be stopped: {e}");
                tokio::time::sleep(Duration::from_secs(tries.min(30))).await;
            }
        }
    }
}

fn has_ended(seen: &super::runtime::Seen) -> bool {
    matches!(seen.phase, super::runtime::SeenPhase::Ended { .. })
}

/// Stop all containers of a pod: those of each group together, one group
/// after the other.
pub async fn stop_all(
    site: Site,
    groups: Vec<Vec<Stop>>,
    until: watch::Receiver<DateTime<Utc>>,
    target: Target,
) {
    for group in groups {
        let stops = group.iter().map(|one| {
            let why = format!("Stopping container {}", one.name);
            let (site, until, target) = (&site, until.clone(), &target);
            async move { stop(site, one, &why, until, target).await }
        });
        futures::future::join_all(stops).await;
    }
    site.say(Message::AllStopped);
}

/// Give back what the pod used, and its containers too if `all`. It goes on
/// until that is done.
pub async fn give_back(site: Site, sandboxes: Vec<Uuid>, containers: Vec<Uuid>, all: bool) {
    let mut pause = FIRST_PAUSE;
    while let Err(why) = give_back_once(&site, &sandboxes, &containers, all).await {
        tracing::warn!(pod = %site.uid, "something of it is still there: {why}");
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
    site.say(Message::GivenBack);
}

async fn give_back_once(
    site: &Site,
    sandboxes: &[Uuid],
    containers: &[Uuid],
    all: bool,
) -> Result<(), String> {
    let parts = &site.shared.parts;
    if all {
        for id in containers {
            parts.runtime.remove(*id).await?;
        }
    }
    for id in sandboxes {
        release_sandbox(site, *id).await?;
    }
    site.shared.volumes.clear(&site.uid).await?;
    // The cgroups of containers that are kept are empty and can go as well.
    let cgroup = request::cgroup(&parts.config, &site.pod);
    parts.runtime.remove_cgroup(&cgroup).await
}
