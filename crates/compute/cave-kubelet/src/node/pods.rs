// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! All pods of this node, each with one worker and never with two.

use super::clock::Clock;
use super::cluster::Cluster;
use super::compute::{self, Amounts};
use super::config::NodeConfig;
use super::images::ImageSource;
use super::measure::{self, Addresses};
use super::record::Record;
use super::runtime::{labels, HostPort, PodNetwork, Runtime};
use super::state::{PodEnd, PodState};
use super::steps::host_ports;
use super::volumes::Volumes;
use super::worker::{Found, Message, Worker};
use dashmap::DashMap;
use k8s_openapi::api::core::v1::Pod;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;

/// Sysctls that change nothing outside of a pod
/// (`pkg/kubelet/sysctl/safe_sysctls.go`).
const SAFE_SYSCTLS: [&str; 12] = [
    "kernel.shm_rmid_forced",
    "net.ipv4.ip_local_port_range",
    "net.ipv4.tcp_syncookies",
    "net.ipv4.ping_group_range",
    "net.ipv4.ip_unprivileged_port_start",
    "net.ipv4.ip_local_reserved_ports",
    "net.ipv4.tcp_keepalive_time",
    "net.ipv4.tcp_fin_timeout",
    "net.ipv4.tcp_keepalive_intvl",
    "net.ipv4.tcp_keepalive_probes",
    "net.ipv4.tcp_rmem",
    "net.ipv4.tcp_wmem",
];

/// Events that wait to be written. More are left out.
const EVENTS: usize = 1000;

/// What the pods of a node are made with.
#[derive(Clone)]
pub struct Parts {
    pub config: Arc<NodeConfig>,
    pub clock: Clock,
    pub runtime: Arc<dyn Runtime>,
    pub images: Arc<dyn ImageSource>,
    pub network: Arc<dyn PodNetwork>,
    pub cluster: Arc<dyn Cluster>,
}

struct Event {
    pod: Arc<Pod>,
    is_warning: bool,
    reason: String,
    message: String,
}

/// A pod as it is now, for others to look at.
#[derive(Clone)]
pub struct View {
    pub pod: Arc<Pod>,
    pub state: PodState,
    pub status: Value,
}

/// What the workers have in common.
pub struct Shared {
    pub parts: Parts,
    pub volumes: Volumes,
    /// Held for reading from the moment an image is looked for until its
    /// container is made, and for writing while images are removed.
    pub images_used: RwLock<()>,
    pub addresses: Addresses,
    admitted: Mutex<BTreeMap<String, (Amounts, Vec<HostPort>)>>,
    events: mpsc::Sender<Event>,
    views: DashMap<String, View>,
    /// The conditions of the node as they were measured last.
    conditions: Mutex<Value>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    pub fn event(&self, pod: &Arc<Pod>, is_warning: bool, reason: &str, message: &str) {
        let event = Event {
            pod: pod.clone(),
            is_warning,
            reason: reason.into(),
            message: message.into(),
        };
        self.events.try_send(event).ok();
    }

    pub fn show(&self, uid: &str, pod: &Arc<Pod>, state: &PodState, status: &Value) {
        let view = View {
            pod: pod.clone(),
            state: state.clone(),
            status: status.clone(),
        };
        self.views.insert(uid.into(), view);
    }

    pub fn conditions(&self) -> Value {
        lock(&self.conditions).clone()
    }

    pub(super) fn show_conditions(&self, conditions: Value) {
        *lock(&self.conditions) = conditions;
    }

    /// What `uid` had is free for others.
    pub fn release(&self, uid: &str) {
        lock(&self.admitted).remove(uid);
    }

    /// Give a pod what it asks for. If that is not there, the reason why the
    /// pod is refused.
    fn admit(&self, uid: &str, pod: &Pod, was_here: bool) -> Option<PodEnd> {
        let (requests, ports) = (compute::requests(pod), host_ports(pod));
        let problem = invalid(pod);
        if problem.is_some() {
            return problem;
        }
        let mut admitted = lock(&self.admitted);
        if !was_here {
            let config = &self.parts.config;
            let problem = refused_sysctl(config, pod)
                .or_else(|| no_room(config, &admitted, &requests))
                .or_else(|| no_port(&admitted, &ports));
            if problem.is_some() {
                return problem;
            }
        }
        admitted.insert(uid.into(), (requests, ports));
        None
    }
}

/// `[a-z0-9]([-a-z0-9]*[a-z0-9])?`, and with `dots` several of them.
fn is_name(name: &str, dots: bool) -> bool {
    let is_word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let is_label = |label: &str| {
        let bytes = label.as_bytes();
        let ends = bytes.first().zip(bytes.last());
        ends.is_some_and(|(first, last)| is_word(*first) && is_word(*last))
            && bytes.iter().all(|b| is_word(*b) || *b == b'-')
    };
    match dots {
        true => name.len() <= 253 && name.split('.').all(is_label),
        false => name.len() <= 63 && is_label(name),
    }
}

/// Names of containers and volumes become those of folders. The apiserver
/// has looked at them, and it is looked at here again.
pub(super) fn invalid(pod: &Pod) -> Option<PodEnd> {
    let spec = pod.spec.as_ref()?;
    let init = spec.init_containers.iter().flatten();
    let containers = init.chain(&spec.containers).map(|c| &c.name);
    let mut seen = BTreeSet::new();
    let bad = { containers }.find(|name| !is_name(name, false) || !seen.insert(*name));
    let volumes = spec.volumes.iter().flatten().map(|volume| &volume.name);
    let bad = bad.or_else(|| { volumes }.find(|name| !is_name(name, false)));
    let why = match (bad, spec.containers.is_empty()) {
        (Some(name), _) => format!("{name:?} is no name for a container or volume, or used twice"),
        (None, true) => "the pod has no containers".into(),
        (None, false) => return None,
    };
    Some(PodEnd::new("InvalidPod", &why))
}

fn refused_sysctl(config: &NodeConfig, pod: &Pod) -> Option<PodEnd> {
    let context = pod.spec.as_ref()?.security_context.as_ref()?;
    let is_allowed = |name: &str| {
        let own = config.allowed_sysctls.iter().any(|allowed| {
            let start = allowed.strip_suffix('*');
            start.map_or(allowed == name, |start| name.starts_with(start))
        });
        own || SAFE_SYSCTLS.contains(&name)
    };
    let mut names = context.sysctls.iter().flatten().map(|sysctl| {
        // `net/ipv4/…` is the other way to write it.
        sysctl.name.replace('/', ".")
    });
    let name = names.find(|name| !is_allowed(name))?;
    let why = format!("forbidden sysctl: {name:?} not allowlisted");
    Some(PodEnd::new("SysctlForbidden", &why))
}

fn no_room(
    config: &NodeConfig,
    admitted: &BTreeMap<String, (Amounts, Vec<HostPort>)>,
    wanted: &Amounts,
) -> Option<PodEnd> {
    let there = config.allocatable();
    let refuse = |name: &str, wanted: i64, used: i64, there: i64| {
        let why = format!(
            "Pod was rejected: Node didn't have enough resource: {name}, requested: {wanted}, \
             used: {used}, capacity: {there}"
        );
        Some(PodEnd::new(&format!("OutOf{name}"), &why))
    };
    let pods = there.get("pods").copied().unwrap_or(config.max_pods);
    if admitted.len() as i64 >= pods {
        return refuse("pods", 1, admitted.len() as i64, pods);
    }
    for (name, wanted) in wanted.iter().filter(|(_, wanted)| **wanted > 0) {
        let used = admitted.values().filter_map(|(used, _)| used.get(name));
        let used: i64 = used.sum();
        let there = there.get(name).copied().unwrap_or(0);
        if used.saturating_add(*wanted) > there {
            return refuse(name, *wanted, used, there);
        }
    }
    None
}

fn no_port(
    admitted: &BTreeMap<String, (Amounts, Vec<HostPort>)>,
    wanted: &[HostPort],
) -> Option<PodEnd> {
    let everywhere = |port: &HostPort| port.host_ip.is_none_or(|ip| ip.is_unspecified());
    let clash = |a: &HostPort, b: &HostPort| {
        let place = a.host_ip == b.host_ip || everywhere(a) || everywhere(b);
        place && a.host_port == b.host_port && a.protocol == b.protocol
    };
    let mut taken = admitted.values().flat_map(|(_, ports)| ports);
    taken.find(|taken| wanted.iter().any(|port| clash(taken, port)))?;
    let why = "Pod was rejected: node(s) didn't have free ports for the requested pod ports";
    Some(PodEnd::new("NodePorts", why))
}

struct Handle {
    messages: mpsc::UnboundedSender<Message>,
    task: JoinHandle<()>,
}

/// The pods of this node.
pub struct Pods {
    shared: Arc<Shared>,
    workers: Arc<Mutex<HashMap<String, Handle>>>,
    /// What is there of pods nobody has named yet.
    found: Mutex<HashMap<String, Found>>,
    events: JoinHandle<()>,
}

impl Drop for Pods {
    fn drop(&mut self) {
        self.events.abort();
        for (_, handle) in lock(&self.workers).drain() {
            handle.task.abort();
        }
    }
}

fn uid(pod: &Pod) -> String {
    pod.metadata.uid.clone().unwrap_or_default()
}

/// The id of a pod becomes the name of a folder and of a cgroup.
fn is_uid(uid: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    !uid.is_empty() && uid.len() <= 128 && uid.bytes().all(plain)
}

impl Pods {
    pub fn new(parts: Parts) -> Self {
        let (events, mut inbox) = mpsc::channel::<Event>(EVENTS);
        let cluster = parts.cluster.clone();
        let events_task = tokio::spawn(async move {
            while let Some(event) = inbox.recv().await {
                let Event {
                    pod,
                    is_warning,
                    reason,
                    message,
                } = event;
                cluster.event(&pod, is_warning, &reason, &message).await;
            }
        });
        let given = parts.config.host_ips.clone();
        let addresses = Addresses::new(given, measure::addresses);
        let shared = Shared {
            volumes: Volumes::new(parts.config.root.join("pods"), parts.cluster.clone()),
            parts,
            images_used: RwLock::new(()),
            addresses,
            admitted: Mutex::default(),
            events,
            views: DashMap::new(),
            conditions: Mutex::default(),
        };
        Self {
            shared: Arc::new(shared),
            workers: Arc::default(),
            found: Mutex::default(),
            events: events_task,
        }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The pods as they are now.
    pub fn views(&self) -> Vec<View> {
        let views = self.shared.views.iter();
        views.map(|view| view.value().clone()).collect()
    }

    pub fn view(&self, namespace: &str, name: &str) -> Option<View> {
        let views = self.shared.views.iter();
        let found = views.filter(|view| {
            let meta = &view.pod.metadata;
            meta.namespace.as_deref() == Some(namespace) && meta.name.as_deref() == Some(name)
        });
        // An older one with this name can still be ending.
        let found = found.max_by_key(|view| view.state.started_at);
        found.map(|view| view.value().clone())
    }

    /// Find what an earlier kubelet left, and go on with the pods that are
    /// written down. Nothing is ended that is only not known.
    pub async fn recover(&self) -> Result<(), String> {
        let runtime = &self.shared.parts.runtime;
        let mut found: HashMap<String, Found> = HashMap::new();
        for seen in runtime.list().await? {
            if let Some(uid) = seen.labels.get(labels::POD_UID).cloned() {
                found.entry(uid).or_default().containers.push(seen);
            }
        }
        for sandbox in runtime.sandboxes().await? {
            if let Some(uid) = sandbox.labels.get(labels::POD_UID).cloned() {
                found.entry(uid).or_default().sandboxes.push(sandbox);
            }
        }
        let root = self.shared.parts.config.root.join("pods");
        for folder in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let uid = folder.file_name().to_string_lossy().into_owned();
            if is_uid(&uid) {
                found.entry(uid).or_default().record = Record::read(&folder.path());
            }
        }
        for (uid, found) in found {
            match found.record.as_ref().map(|record| record.pod.clone()) {
                Some(pod) => self.begin(uid, pod, found),
                None => {
                    lock(&self.found).insert(uid, found);
                }
            }
        }
        Ok(())
    }

    /// A pod is new or was changed.
    pub async fn update(&self, pod: Pod) {
        let uid = uid(&pod);
        let node = pod.spec.as_ref().and_then(|spec| spec.node_name.as_ref());
        if node != Some(&self.shared.parts.config.node_name) {
            return;
        }
        let meta = &pod.metadata;
        let names = [&meta.namespace, &meta.name];
        let is_named =
            |name: &Option<String>| name.as_ref().is_some_and(|name| is_name(name, true));
        if !is_uid(&uid) || !names.into_iter().all(is_named) {
            tracing::error!("a pod is left out: {names:?} and {uid:?} are not all names");
            return;
        }
        if let Some(handle) = lock(&self.workers).get(&uid) {
            handle.messages.send(Message::Pod(Box::new(pod))).ok();
            return;
        }
        let found = lock(&self.found).remove(&uid).unwrap_or_default();
        self.begin(uid, pod, found);
    }

    /// A pod is gone from the apiserver.
    pub async fn remove(&self, pod: &Pod) {
        let grace = pod.metadata.deletion_grace_period_seconds;
        if let Some(handle) = lock(&self.workers).get(&uid(pod)) {
            handle.messages.send(Message::Gone(grace)).ok();
        }
    }

    /// These are all pods of this node: every other one that is here ends.
    pub async fn synced(&self, pods: &[Pod]) {
        let named: BTreeSet<String> = pods.iter().map(uid).collect();
        for pod in pods {
            self.update(pod.clone()).await;
        }
        let left: Vec<(String, Found)> = {
            let mut found = lock(&self.found);
            let left: Vec<String> = found
                .keys()
                .filter(|u| !named.contains(*u))
                .cloned()
                .collect();
            let left = left.into_iter();
            left.filter_map(|uid| found.remove_entry(&uid)).collect()
        };
        for (uid, found) in left {
            let pod = unnamed(&uid, &found);
            self.begin(uid, pod, found);
        }
        for (uid, handle) in lock(&self.workers).iter() {
            if !named.contains(uid) {
                handle.messages.send(Message::Gone(None)).ok();
            }
        }
    }

    fn begin(&self, uid: String, pod: Pod, found: Found) {
        let status = pod
            .status
            .as_ref()
            .and_then(|status| status.phase.as_deref());
        let is_over = matches!(status, Some("Failed" | "Succeeded"))
            || found
                .record
                .as_ref()
                .is_some_and(|r| r.done || r.end.is_some());
        let was_here = found.record.is_some() || !found.containers.is_empty();
        let refused = match is_over {
            true => None,
            false => self.shared.admit(&uid, &pod, was_here),
        };
        let mut workers = lock(&self.workers);
        if workers.contains_key(&uid) {
            return;
        }
        let (messages, inbox) = mpsc::unbounded_channel();
        let worker = Worker::new(self.shared.clone(), pod, messages.clone(), inbox);
        let (all, shared, key) = (self.workers.clone(), self.shared.clone(), uid.clone());
        let task = tokio::spawn(async move {
            worker.run(found, refused).await;
            shared.release(&key);
            shared.views.remove(&key);
            lock(&all).remove(&key);
        });
        workers.insert(uid, Handle { messages, task });
    }

    /// End the workers and leave the pods as they are.
    pub async fn close(&self) {
        let handles: Vec<Handle> = {
            let mut workers = lock(&self.workers);
            workers.drain().map(|(_, handle)| handle).collect()
        };
        for handle in &handles {
            handle.task.abort();
        }
        for handle in handles {
            handle.task.await.ok();
        }
    }

    /// Remove images when the disk they are on is too full. `used` and
    /// `size` are the bytes of that disk.
    pub async fn collect_images(&self, used: u64, size: u64) -> Result<(), String> {
        let Parts {
            config,
            runtime,
            images,
            clock,
            ..
        } = &self.shared.parts;
        let limits = config.images;
        let part = |percent: u8| (u128::from(size) * u128::from(percent) / 100) as u64;
        if size == 0 || used < part(limits.high_percent) {
            return Ok(());
        }
        // While a container is being made it is not the time.
        let Ok(_nobody_uses_one) = self.shared.images_used.try_write() else {
            return Ok(());
        };
        let containers = runtime.list().await?;
        let ids: Vec<&String> = containers
            .iter()
            .filter_map(|seen| seen.labels.get(labels::IMAGE_ID))
            .collect();
        let is_used = |digest: &str| ids.iter().any(|id| id.ends_with(&format!("@{digest}")));
        let known = images.list().into_iter().filter(|known| {
            let digest = known.image.manifest_digest.as_ref();
            is_used(digest.unwrap_or(&known.image.digest))
        });
        let needed: BTreeSet<String> = known.map(|known| known.image.digest).collect();
        let free = used - part(limits.low_percent);
        let left = images.forget(&needed, &limits, free, clock.now());
        runtime.keep_only(&left.map_err(|e| e.to_string())?).await
    }
}

/// A pod of which only its containers are left.
fn unnamed(uid: &str, found: &Found) -> Pod {
    let of_containers = found.containers.iter().map(|seen| &seen.labels);
    let of_sandboxes = found.sandboxes.iter().map(|sandbox| &sandbox.labels);
    let labels = of_containers.chain(of_sandboxes).next();
    let label = |name: &str| labels.and_then(|labels| labels.get(name).cloned());
    let mut pod = Pod::default();
    pod.metadata.uid = Some(uid.into());
    pod.metadata.name = label(labels::POD_NAME).or_else(|| Some(uid.into()));
    pod.metadata.namespace = label(labels::POD_NAMESPACE).or_else(|| Some("default".into()));
    pod.spec = Some(Default::default());
    pod
}
