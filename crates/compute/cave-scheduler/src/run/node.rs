// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the scheduler knows: the nodes, the pods on them and what is left.
//!
//! A pod that this scheduler has just given a node counts there at once
//! (*assumed*), long before the watch brings the binding back.

use crate::client::informer::Object;
use crate::client::quantity::Quantity;
use crate::client::selector::{Labels, Selector};
use k8s_openapi::api::core::v1::{Container, Node, Pod, PodAffinityTerm, PodSpec};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity as ApiQuantity;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

type ResourceList = BTreeMap<String, ApiQuantity>;

/// Amounts of resources: thousandths of a CPU, bytes, and the rest by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resource {
    pub cpu: i64,
    pub memory: i64,
    pub storage: i64,
    pub pods: i64,
    pub other: BTreeMap<String, i64>,
}

impl Resource {
    fn of(list: &ResourceList) -> Self {
        let mut r = Resource::default();
        for (k, q) in list {
            let q = Quantity::from_api(q);
            match k.as_str() {
                "cpu" => r.cpu = q.milli(),
                "memory" => r.memory = q.value(),
                "ephemeral-storage" => r.storage = q.value(),
                "pods" => r.pods = q.value(),
                _ => {
                    r.other.insert(k.clone(), q.value());
                }
            }
        }
        r
    }

    fn change(&mut self, o: &Resource, sign: i64) {
        self.cpu += sign * o.cpu;
        self.memory += sign * o.memory;
        self.storage += sign * o.storage;
        for (k, v) in &o.other {
            *self.other.entry(k.clone()).or_insert(0) += sign * v;
        }
    }

    fn add(&mut self, o: &Resource) {
        self.change(o, 1)
    }

    fn max(&mut self, o: &Resource) {
        self.cpu = self.cpu.max(o.cpu);
        self.memory = self.memory.max(o.memory);
        self.storage = self.storage.max(o.storage);
        for (k, v) in &o.other {
            let e = self.other.entry(k.clone()).or_insert(0);
            *e = (*e).max(*v);
        }
    }

    pub fn is_zero(&self) -> bool {
        self.cpu == 0
            && self.memory == 0
            && self.storage == 0
            && self.other.values().all(|v| *v == 0)
    }
}

/// What a container counts for in the scores when it asks for nothing.
const DEFAULT_CPU: i64 = 100;
const DEFAULT_MEMORY: i64 = 200 * 1024 * 1024;

fn is_sidecar(c: &Container) -> bool {
    c.restart_policy.as_deref() == Some("Always")
}

/// What a pod asks for: the sum of its containers, or the most that its init
/// containers need at one time, and its overhead. A pod that is being resized
/// counts with the larger of the old and the new size.
pub fn pod_requests(pod: &Pod, defaults: bool) -> Resource {
    let empty = PodSpec::default();
    let spec = pod.spec.as_ref().unwrap_or(&empty);
    let status = pod.status.as_ref();
    let infeasible = status.and_then(|s| s.conditions.as_ref()).is_some_and(|c| {
        c.iter()
            .any(|c| c.type_ == "PodResizePending" && c.reason.as_deref() == Some("Infeasible"))
    });
    let one = |c: &Container, resizable: bool| {
        let requests = c.resources.as_ref().and_then(|r| r.requests.as_ref());
        let mut r = requests.map(Resource::of).unwrap_or_default();
        let has = |k: &str| requests.is_some_and(|r| r.contains_key(k));
        let actual = status
            .into_iter()
            .flat_map(|s| {
                s.container_statuses
                    .iter()
                    .flatten()
                    .chain(s.init_container_statuses.iter().flatten())
            })
            .find(|s| resizable && s.name == c.name && s.resources.is_some());
        if let Some(s) = actual {
            if infeasible {
                r = Resource::default();
            }
            let now = s.resources.as_ref().and_then(|r| r.requests.as_ref());
            for l in [now, s.allocated_resources.as_ref()].into_iter().flatten() {
                r.max(&Resource::of(l));
            }
        }
        if defaults && !has("cpu") {
            r.cpu += DEFAULT_CPU;
        }
        if defaults && !has("memory") {
            r.memory += DEFAULT_MEMORY;
        }
        r
    };
    let mut sum = Resource::default();
    for c in &spec.containers {
        sum.add(&one(c, true));
    }
    let mut sidecars = Resource::default();
    let mut init = Resource::default();
    for c in spec.init_containers.iter().flatten() {
        let mut r = one(c, is_sidecar(c));
        if is_sidecar(c) {
            sum.add(&r);
            sidecars.add(&r);
            r = sidecars.clone();
        } else {
            r.add(&sidecars);
        }
        init.max(&r);
    }
    sum.max(&init);
    if let Some(list) = spec.resources.as_ref().and_then(|r| r.requests.as_ref()) {
        let whole = Resource::of(list);
        for k in list.keys() {
            match k.as_str() {
                "cpu" => sum.cpu = whole.cpu,
                "memory" => sum.memory = whole.memory,
                k if k.starts_with("hugepages-") => {
                    sum.other.insert(k.into(), whole.other[k]);
                }
                _ => {}
            }
        }
    }
    if let Some(o) = &spec.overhead {
        sum.add(&Resource::of(o));
    }
    sum
}

/// A term of pod affinity, ready to match.
#[derive(Clone, Debug)]
pub struct Term {
    pub weight: i64,
    pub topology: String,
    namespaces: HashSet<String>,
    by_label: Selector,
    selector: Selector,
}

impl Term {
    fn new(pod: &Pod, t: &PodAffinityTerm, weight: i32) -> Self {
        let mut namespaces: HashSet<String> = t.namespaces.iter().flatten().cloned().collect();
        if namespaces.is_empty() && t.namespace_selector.is_none() {
            namespaces.insert(pod.metadata.namespace.clone().unwrap_or_default());
        }
        Term {
            weight: weight.into(),
            topology: t.topology_key.clone(),
            namespaces,
            by_label: Selector::of(t.namespace_selector.as_ref()),
            selector: Selector::of(t.label_selector.as_ref()),
        }
    }

    pub fn matches(&self, pod: &PodInfo, namespaces: &HashMap<String, Labels>) -> bool {
        let empty = Labels::new();
        let here = self.namespaces.contains(&pod.namespace)
            || self
                .by_label
                .matches(namespaces.get(&pod.namespace).unwrap_or(&empty));
        here && self.selector.matches(&pod.labels)
    }
}

/// A port on the address of a node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostPort {
    pub ip: String,
    pub protocol: String,
    pub port: i32,
}

impl HostPort {
    pub fn conflicts(&self, o: &HostPort) -> bool {
        const ANY: &str = "0.0.0.0";
        self.port == o.port
            && self.protocol == o.protocol
            && (self.ip == o.ip || self.ip == ANY || o.ip == ANY)
    }
}

/// A pod with what the plugins ask about it again and again.
#[derive(Debug)]
pub struct PodInfo {
    pub pod: Arc<Pod>,
    pub key: String,
    pub uid: String,
    pub namespace: String,
    pub labels: Labels,
    pub priority: i32,
    pub requests: Resource,
    pub scored: Resource,
    pub ports: Vec<HostPort>,
    pub affinity: Vec<Term>,
    pub anti_affinity: Vec<Term>,
    pub prefers: Vec<Term>,
    pub avoids: Vec<Term>,
    /// `namespace/name` of its claims.
    pub claims: Vec<String>,
}

impl PodInfo {
    pub fn new(pod: Arc<Pod>) -> Self {
        let empty = PodSpec::default();
        let spec = pod.spec.as_ref().unwrap_or(&empty);
        let mut ports = Vec::new();
        let sidecars = spec
            .init_containers
            .iter()
            .flatten()
            .filter(|c| is_sidecar(c));
        for p in spec
            .containers
            .iter()
            .chain(sidecars)
            .flat_map(|c| c.ports.iter().flatten())
        {
            if let Some(port) = p.host_port.filter(|p| *p > 0) {
                ports.push(HostPort {
                    ip: p
                        .host_ip
                        .clone()
                        .filter(|i| !i.is_empty())
                        .unwrap_or("0.0.0.0".into()),
                    protocol: p.protocol.clone().unwrap_or("TCP".into()),
                    port,
                });
            }
        }
        let aff = spec.affinity.as_ref();
        let (near, far) = (
            aff.and_then(|a| a.pod_affinity.as_ref()),
            aff.and_then(|a| a.pod_anti_affinity.as_ref()),
        );
        let hard = |t: Option<&Vec<PodAffinityTerm>>| {
            t.into_iter()
                .flatten()
                .map(|t| Term::new(&pod, t, 0))
                .collect::<Vec<_>>()
        };
        let namespace = pod.metadata.namespace.clone().unwrap_or_default();
        let name = pod.metadata.name.clone().unwrap_or_default();
        let claims = spec
            .volumes
            .iter()
            .flatten()
            .filter_map(|v| match (&v.persistent_volume_claim, &v.ephemeral) {
                (Some(c), _) => Some(format!("{namespace}/{}", c.claim_name)),
                (_, Some(_)) => Some(format!("{namespace}/{name}-{}", v.name)),
                _ => None,
            })
            .collect();
        PodInfo {
            key: pod.key(),
            uid: pod.uid().to_string(),
            labels: pod.metadata.labels.clone().unwrap_or_default(),
            priority: spec.priority.unwrap_or(0),
            requests: pod_requests(&pod, false),
            scored: pod_requests(&pod, true),
            ports,
            affinity: hard(near.and_then(|a| {
                a.required_during_scheduling_ignored_during_execution
                    .as_ref()
            })),
            anti_affinity: hard(far.and_then(|a| {
                a.required_during_scheduling_ignored_during_execution
                    .as_ref()
            })),
            prefers: near
                .and_then(|a| {
                    a.preferred_during_scheduling_ignored_during_execution
                        .as_ref()
                })
                .into_iter()
                .flatten()
                .map(|t| Term::new(&pod, &t.pod_affinity_term, t.weight))
                .collect(),
            avoids: far
                .and_then(|a| {
                    a.preferred_during_scheduling_ignored_during_execution
                        .as_ref()
                })
                .into_iter()
                .flatten()
                .map(|t| Term::new(&pod, &t.pod_affinity_term, t.weight))
                .collect(),
            claims,
            namespace,
            pod,
        }
    }

    pub fn spec(&self) -> &PodSpec {
        static EMPTY: std::sync::OnceLock<PodSpec> = std::sync::OnceLock::new();
        self.pod
            .spec
            .as_ref()
            .unwrap_or_else(|| EMPTY.get_or_init(PodSpec::default))
    }

    pub fn has_affinity(&self) -> bool {
        !(self.affinity.is_empty()
            && self.anti_affinity.is_empty()
            && self.prefers.is_empty()
            && self.avoids.is_empty())
    }

    pub fn is_going(&self) -> bool {
        self.pod.metadata.deletion_timestamp.is_some()
    }

    pub fn nominated(&self) -> Option<&str> {
        let n = self.pod.status.as_ref()?.nominated_node_name.as_deref()?;
        (!n.is_empty()).then_some(n)
    }
}

/// The name of an image as nodes report it.
pub fn image_name(name: &str) -> String {
    let after = name.rfind('/').map_or(0, |i| i + 1);
    if name[after..].contains(':') {
        name.into()
    } else {
        format!("{name}:latest")
    }
}

/// A node with its pods.
#[derive(Clone, Debug, Default)]
pub struct NodeInfo {
    /// `None` when pods are known before their node, or after it has gone.
    pub node: Option<Arc<Node>>,
    pub pods: HashMap<String, Arc<PodInfo>>,
    pub requested: Resource,
    pub scored: Resource,
    pub allocatable: Resource,
    /// How many of its pods have terms of affinity.
    pub with_affinity: usize,
}

impl NodeInfo {
    pub fn name(&self) -> &str {
        self.node
            .as_ref()
            .and_then(|n| n.metadata.name.as_deref())
            .unwrap_or("")
    }

    pub fn label(&self, key: &str) -> Option<&String> {
        self.node.as_ref()?.metadata.labels.as_ref()?.get(key)
    }

    pub fn add(&mut self, p: Arc<PodInfo>) {
        self.requested.add(&p.requests);
        self.scored.add(&p.scored);
        self.with_affinity += usize::from(p.has_affinity());
        if let Some(old) = self.pods.insert(p.uid.clone(), p) {
            self.forget(&old);
        }
    }

    fn forget(&mut self, p: &PodInfo) {
        self.requested.change(&p.requests, -1);
        self.scored.change(&p.scored, -1);
        self.with_affinity -= usize::from(p.has_affinity());
    }

    pub fn remove(&mut self, uid: &str) -> Option<Arc<PodInfo>> {
        let p = self.pods.remove(uid)?;
        self.forget(&p);
        Some(p)
    }
}

/// Everything about the cluster that a decision needs, except the volumes.
#[derive(Default)]
pub struct World {
    nodes: BTreeMap<String, NodeInfo>,
    /// The node of every pod that has one, and whether it is only assumed.
    placed: HashMap<String, (String, bool)>,
    pub namespaces: HashMap<String, Labels>,
    /// On how many nodes an image is.
    pub images: HashMap<String, i64>,
    /// Pods for which a place is kept, by node.
    pub nominated: HashMap<String, HashMap<String, Arc<PodInfo>>>,
}

impl World {
    /// The nodes that are there.
    pub fn nodes(&self) -> impl Iterator<Item = &NodeInfo> {
        self.nodes.values().filter(|n| n.node.is_some())
    }

    pub fn node(&self, name: &str) -> Option<&NodeInfo> {
        self.nodes.get(name).filter(|n| n.node.is_some())
    }

    fn count_images(&mut self, node: &Node, by: i64) {
        let images = node.status.iter().flat_map(|s| s.images.iter().flatten());
        let names: HashSet<&String> = images.flat_map(|i| i.names.iter().flatten()).collect();
        for n in names {
            let e = self.images.entry(n.clone()).or_insert(0);
            *e += by;
            if *e <= 0 {
                self.images.remove(n);
            }
        }
    }

    pub fn set_node(&mut self, node: Arc<Node>) {
        let name = node.metadata.name.clone().unwrap_or_default();
        self.count_images(&node, 1);
        let entry = self.nodes.entry(name).or_default();
        let list = node.status.as_ref().and_then(|s| s.allocatable.as_ref());
        entry.allocatable = list.map(Resource::of).unwrap_or_default();
        if let Some(old) = entry.node.replace(node) {
            self.count_images(&old, -1);
        }
    }

    pub fn remove_node(&mut self, name: &str) {
        let Some(n) = self.nodes.get_mut(name) else {
            return;
        };
        let old = n.node.take();
        if n.pods.is_empty() {
            self.nodes.remove(name);
        }
        if let Some(old) = old {
            self.count_images(&old, -1);
        }
    }

    /// Puts a pod on a node, as the server says it is.
    pub fn place(&mut self, p: Arc<PodInfo>, node: &str) {
        self.put(p, node, false)
    }

    /// Puts a pod on a node before the server has said so.
    pub fn assume(&mut self, p: Arc<PodInfo>, node: &str) {
        self.put(p, node, true)
    }

    fn put(&mut self, p: Arc<PodInfo>, node: &str, assumed: bool) {
        self.displace(&p.uid);
        self.forget_nomination(&p.uid);
        self.placed
            .insert(p.uid.clone(), (node.to_string(), assumed));
        self.nodes.entry(node.to_string()).or_default().add(p);
    }

    /// Takes a pod away from its node.
    pub fn displace(&mut self, uid: &str) -> Option<Arc<PodInfo>> {
        let (node, _) = self.placed.remove(uid)?;
        let n = self.nodes.get_mut(&node)?;
        let p = n.remove(uid);
        if n.node.is_none() && n.pods.is_empty() {
            self.nodes.remove(&node);
        }
        p
    }

    /// Takes back what was assumed, unless the server has confirmed it.
    pub fn unassume(&mut self, uid: &str) -> bool {
        let assumed = self.placed.get(uid).is_some_and(|p| p.1);
        assumed && self.displace(uid).is_some()
    }

    pub fn is_placed(&self, uid: &str) -> bool {
        self.placed.contains_key(uid)
    }

    pub fn nominate(&mut self, p: Arc<PodInfo>, node: &str) {
        self.forget_nomination(&p.uid);
        self.nominated
            .entry(node.to_string())
            .or_default()
            .insert(p.uid.clone(), p);
    }

    pub fn forget_nomination(&mut self, uid: &str) {
        self.nominated.retain(|_, m| {
            m.remove(uid);
            !m.is_empty()
        });
    }

    pub fn nomination(&self, uid: &str) -> Option<&str> {
        self.nominated
            .iter()
            .find(|(_, m)| m.contains_key(uid))
            .map(|(n, _)| n.as_str())
    }
}
