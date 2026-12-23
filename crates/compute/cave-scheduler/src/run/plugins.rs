// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The plugins of the default profile of kube-scheduler 1.36: which nodes a
//! pod may use, and which of them suits it best.

use super::node::{image_name, NodeInfo, PodInfo, Resource, World};
use super::volumes::{Volumes, Wanted};
use super::Reject;
use crate::client::informer::Store;
use crate::client::selector::{
    node_term_matches, pod_wants_node, tolerates, untolerated, Labels, Selector,
};
use k8s_openapi::api::apps::v1::{ReplicaSet, StatefulSet};
use k8s_openapi::api::core::v1::{ReplicationController, Service, Taint};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

pub const UNSCHEDULABLE: &str = "NodeUnschedulable";
pub const NODE_NAME: &str = "NodeName";
pub const TAINTS: &str = "TaintToleration";
pub const NODE_AFFINITY: &str = "NodeAffinity";
pub const PORTS: &str = "NodePorts";
pub const FIT: &str = "NodeResourcesFit";
pub const BALANCED: &str = "NodeResourcesBalancedAllocation";
pub const SPREAD: &str = "PodTopologySpread";
pub const POD_AFFINITY: &str = "InterPodAffinity";
pub const IMAGES: &str = "ImageLocality";
pub const CLAIMS: &str = "DynamicResources";

const HOSTNAME: &str = "kubernetes.io/hostname";
const ZONE: &str = "topology.kubernetes.io/zone";
const UNSCHEDULABLE_TAINT: &str = "node.kubernetes.io/unschedulable";
const MAX: i64 = 100;

fn no(plugin: &'static str, reason: impl Into<String>) -> Reject {
    Reject {
        plugin,
        reasons: vec![reason.into()],
        unresolvable: false,
    }
}

fn never(plugin: &'static str, reason: impl Into<String>) -> Reject {
    Reject {
        plugin,
        reasons: vec![reason.into()],
        unresolvable: true,
    }
}

/// The objects that say which pods belong together.
#[derive(Default)]
pub struct Groups {
    pub services: Arc<Store<Service>>,
    pub replica_sets: Arc<Store<ReplicaSet>>,
    pub stateful_sets: Arc<Store<StatefulSet>>,
    pub controllers: Arc<Store<ReplicationController>>,
}

impl Groups {
    /// The selector of the services and the owner of a pod.
    fn selector(&self, pod: &PodInfo) -> Option<Selector> {
        let mut labels = Labels::new();
        for s in self.services.in_namespace(&pod.namespace) {
            let Some(sel) = s.spec.as_ref().and_then(|s| s.selector.as_ref()) else {
                continue;
            };
            if !sel.is_empty() && sel.iter().all(|(k, v)| pod.labels.get(k) == Some(v)) {
                labels.extend(sel.clone());
            }
        }
        let mut sel = Selector::of_labels(&labels);
        let owners = pod.pod.metadata.owner_references.iter().flatten();
        if let Some(o) = owners.into_iter().find(|o| o.controller == Some(true)) {
            let of = match o.kind.as_str() {
                "ReplicaSet" => self
                    .replica_sets
                    .get_in(&pod.namespace, &o.name)
                    .and_then(|r| r.spec.as_ref().map(|s| Selector::of(Some(&s.selector)))),
                "StatefulSet" => self
                    .stateful_sets
                    .get_in(&pod.namespace, &o.name)
                    .and_then(|r| r.spec.as_ref().map(|s| Selector::of(Some(&s.selector)))),
                "ReplicationController" => self
                    .controllers
                    .get_in(&pod.namespace, &o.name)
                    .and_then(|r| r.spec.as_ref()?.selector.as_ref().map(Selector::of_labels)),
                _ => None,
            };
            if let Some(of) = of {
                sel = sel.and(of);
            }
        }
        (!sel.is_empty()).then_some(sel)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Constraint {
    max_skew: i64,
    key: String,
    selector: Selector,
    min_domains: usize,
    honor_affinity: bool,
    honor_taints: bool,
}

fn constraints(pod: &PodInfo, hard: bool) -> Vec<Constraint> {
    let action = if hard {
        "DoNotSchedule"
    } else {
        "ScheduleAnyway"
    };
    let all = pod.spec().topology_spread_constraints.iter().flatten();
    all.filter(|c| c.when_unsatisfiable == action)
        .map(|c| {
            let mut selector = Selector::of(c.label_selector.as_ref());
            let same: Labels = c
                .match_label_keys
                .iter()
                .flatten()
                .filter_map(|k| Some((k.clone(), pod.labels.get(k)?.clone())))
                .collect();
            if !same.is_empty() {
                selector = selector.and(Selector::of_labels(&same));
            }
            Constraint {
                max_skew: c.max_skew.into(),
                key: c.topology_key.clone(),
                selector,
                min_domains: c.min_domains.unwrap_or(1).max(0) as usize,
                honor_affinity: c.node_affinity_policy.as_deref() != Some("Ignore"),
                honor_taints: c.node_taints_policy.as_deref() == Some("Honor"),
            }
        })
        .collect()
}

impl Constraint {
    fn counts(&self, pod: &PodInfo, n: &NodeInfo) -> bool {
        let Some(node) = n.node.as_deref() else {
            return false;
        };
        if self.honor_affinity && !pod_wants_node(pod.spec(), node) {
            return false;
        }
        !self.honor_taints || taint_against(pod, n).is_none()
    }
}

fn taint_against<'a>(pod: &PodInfo, n: &'a NodeInfo) -> Option<&'a Taint> {
    let taints = n.node.as_ref()?.spec.as_ref()?.taints.as_deref()?;
    let tolerations = pod.spec().tolerations.as_deref().unwrap_or_default();
    untolerated(taints, tolerations, &["NoSchedule", "NoExecute"])
}

fn has_all_keys(n: &NodeInfo, cs: &[Constraint]) -> bool {
    cs.iter().all(|c| n.label(&c.key).is_some())
}

fn matching(n: &NodeInfo, sel: &Selector, ns: &str) -> i64 {
    if sel.is_empty() {
        return 0;
    }
    let same = n
        .pods
        .values()
        .filter(|p| !p.is_going() && p.namespace == ns);
    same.filter(|p| sel.matches(&p.labels)).count() as i64
}

type Pairs = HashMap<(String, String), i64>;

fn count(pairs: &mut Pairs, key: &str, n: &NodeInfo, by: i64) {
    if let Some(v) = n.label(key) {
        let k = (key.to_string(), v.clone());
        let e = pairs.entry(k.clone()).or_insert(0);
        *e += by;
        if *e == 0 {
            pairs.remove(&k);
        }
    }
}

/// What is worked out once for a pod and then asked for every node. Pods can
/// be added to and taken from it, for the question what would be if.
#[derive(Clone)]
pub struct Cycle {
    pub pod: Arc<PodInfo>,
    /// Only these nodes come into question.
    pub only: Option<BTreeSet<String>>,
    spread: Vec<Constraint>,
    domains: Vec<HashMap<String, i64>>,
    existing_anti: Pairs,
    affinity: Pairs,
    anti: Pairs,
    pub volumes: Wanted,
}

impl Cycle {
    pub fn new(pod: Arc<PodInfo>, world: &World, volumes: &Volumes) -> Result<Self, Reject> {
        if pod
            .spec()
            .resource_claims
            .as_ref()
            .is_some_and(|c| !c.is_empty())
        {
            return Err(never(
                CLAIMS,
                "this scheduler does not allocate resource claims",
            ));
        }
        let mut c = Cycle {
            only: only_nodes(&pod),
            spread: constraints(&pod, true),
            domains: Vec::new(),
            existing_anti: Pairs::new(),
            affinity: Pairs::new(),
            anti: Pairs::new(),
            volumes: volumes.wanted(&pod, world)?,
            pod,
        };
        if c.only.as_ref().is_some_and(|o| o.is_empty()) {
            return Err(never(NODE_AFFINITY, "pod affinity terms conflict"));
        }
        c.domains = vec![HashMap::new(); c.spread.len()];
        let own_terms = !(c.pod.affinity.is_empty() && c.pod.anti_affinity.is_empty());
        for n in world.nodes() {
            if !c.spread.is_empty() && has_all_keys(n, &c.spread) {
                for (i, s) in c.spread.iter().enumerate() {
                    if s.counts(&c.pod, n) {
                        let v = n.label(&s.key).cloned().unwrap_or_default();
                        *c.domains[i].entry(v).or_insert(0) +=
                            matching(n, &s.selector, &c.pod.namespace);
                    }
                }
            }
            if own_terms || n.with_affinity > 0 {
                for p in n.pods.values() {
                    c.count_affinity(p, n, &world.namespaces, 1);
                }
            }
        }
        Ok(c)
    }

    fn count_affinity(&mut self, p: &PodInfo, n: &NodeInfo, ns: &HashMap<String, Labels>, by: i64) {
        for t in &p.anti_affinity {
            if t.matches(&self.pod, ns) {
                count(&mut self.existing_anti, &t.topology, n, by);
            }
        }
        if !self.pod.affinity.is_empty() && self.pod.affinity.iter().all(|t| t.matches(p, ns)) {
            for t in &self.pod.affinity {
                count(&mut self.affinity, &t.topology, n, by);
            }
        }
        for t in &self.pod.anti_affinity {
            if t.matches(p, ns) {
                count(&mut self.anti, &t.topology, n, by);
            }
        }
    }

    /// As if `p` came to (`by` 1) or left (`by` -1) the node.
    pub fn change(&mut self, p: &PodInfo, n: &NodeInfo, world: &World, by: i64) {
        self.count_affinity(p, n, &world.namespaces, by);
        if !self.spread.is_empty()
            && p.namespace == self.pod.namespace
            && has_all_keys(n, &self.spread)
        {
            for (i, s) in self.spread.iter().enumerate() {
                if s.selector.matches(&p.labels) && s.counts(&self.pod, n) {
                    let v = n.label(&s.key).cloned().unwrap_or_default();
                    *self.domains[i].entry(v).or_insert(0) += by;
                }
            }
        }
        if by < 0 {
            self.volumes.rivals.remove(&p.uid);
        } else if self.pod.claims.iter().any(|c| p.claims.contains(c))
            && !self.volumes.rivals.is_empty()
        {
            self.volumes.rivals.insert(p.uid.clone());
        }
    }

    /// Whether the pod may run on the node, asked in the order of upstream:
    /// the first plugin that says no gives the reason.
    pub fn filter(&self, n: &NodeInfo, volumes: &Volumes) -> Result<(), Reject> {
        let Some(node) = n.node.as_deref() else {
            return Err(never(NODE_NAME, "node not found"));
        };
        let spec = self.pod.spec();
        let tolerations = spec.tolerations.as_deref().unwrap_or_default();
        if node.spec.as_ref().and_then(|s| s.unschedulable) == Some(true) {
            let taint = Taint {
                key: UNSCHEDULABLE_TAINT.into(),
                effect: "NoSchedule".into(),
                ..Default::default()
            };
            if !tolerations.iter().any(|t| tolerates(t, &taint)) {
                return Err(never(UNSCHEDULABLE, "node(s) were unschedulable"));
            }
        }
        if spec
            .node_name
            .as_deref()
            .is_some_and(|w| !w.is_empty() && w != n.name())
        {
            return Err(never(
                NODE_NAME,
                "node(s) didn't match the requested node name",
            ));
        }
        if taint_against(&self.pod, n).is_some() {
            return Err(never(TAINTS, "node(s) had untolerated taint(s)"));
        }
        if !pod_wants_node(spec, node) {
            return Err(never(
                NODE_AFFINITY,
                "node(s) didn't match Pod's node affinity/selector",
            ));
        }
        if !self.pod.ports.is_empty() {
            let mut used = n.pods.values().flat_map(|p| &p.ports);
            if used.any(|u| self.pod.ports.iter().any(|p| p.conflicts(u))) {
                return Err(no(
                    PORTS,
                    "node(s) didn't have free ports for the requested pod ports",
                ));
            }
        }
        fit(&self.pod.requests, n)?;
        volumes.filter(&self.volumes, n)?;
        self.filter_spread(n)?;
        self.filter_affinity(n)
    }

    fn filter_spread(&self, n: &NodeInfo) -> Result<(), Reject> {
        const WHY: &str = "node(s) didn't match pod topology spread constraints";
        for (i, c) in self.spread.iter().enumerate() {
            let Some(v) = n.label(&c.key) else {
                return Err(never(SPREAD, format!("{WHY} (missing required label)")));
            };
            let d = &self.domains[i];
            let least = match d.values().min() {
                Some(m) if d.len() >= c.min_domains => *m,
                Some(_) => 0,
                None if c.min_domains > 0 => 0,
                None => i64::from(i32::MAX),
            };
            let own = i64::from(c.selector.matches(&self.pod.labels));
            if d.get(v).copied().unwrap_or(0) + own - least > c.max_skew {
                return Err(no(SPREAD, WHY));
            }
        }
        Ok(())
    }

    fn filter_affinity(&self, n: &NodeInfo) -> Result<(), Reject> {
        let at = |pairs: &Pairs, key: &str| {
            let v = n.label(key)?;
            Some(
                pairs
                    .get(&(key.to_string(), v.clone()))
                    .copied()
                    .unwrap_or(0),
            )
        };
        const NEAR: &str = "node(s) didn't match pod affinity rules";
        let mut found = true;
        for t in &self.pod.affinity {
            match at(&self.affinity, &t.topology) {
                None => return Err(never(POD_AFFINITY, NEAR)),
                Some(c) => found &= c > 0,
            }
        }
        if !found {
            // The first pod of a group that wants to be near itself.
            let none = HashMap::new();
            let first = self.affinity.is_empty()
                && self
                    .pod
                    .affinity
                    .iter()
                    .all(|t| t.matches(&self.pod, &none));
            if !first {
                return Err(never(POD_AFFINITY, NEAR));
            }
        }
        if self
            .pod
            .anti_affinity
            .iter()
            .any(|t| at(&self.anti, &t.topology).unwrap_or(0) > 0)
        {
            return Err(no(
                POD_AFFINITY,
                "node(s) didn't match pod anti-affinity rules",
            ));
        }
        let labels = n
            .node
            .iter()
            .flat_map(|n| n.metadata.labels.iter().flatten());
        if !self.existing_anti.is_empty()
            && labels.into_iter().any(|(k, v)| {
                self.existing_anti
                    .get(&(k.clone(), v.clone()))
                    .copied()
                    .unwrap_or(0)
                    > 0
            })
        {
            return Err(no(
                POD_AFFINITY,
                "node(s) didn't satisfy existing pods anti-affinity rules",
            ));
        }
        Ok(())
    }
}

/// The nodes a pod names by itself in every term, as those of a DaemonSet do.
fn only_nodes(pod: &PodInfo) -> Option<BTreeSet<String>> {
    let terms = &pod
        .spec()
        .affinity
        .as_ref()?
        .node_affinity
        .as_ref()?
        .required_during_scheduling_ignored_during_execution
        .as_ref()?
        .node_selector_terms;
    let mut all = BTreeSet::new();
    for t in terms {
        let mut here: Option<BTreeSet<String>> = None;
        for r in t.match_fields.iter().flatten() {
            if r.key == "metadata.name" && r.operator == "In" {
                let names: BTreeSet<String> = r.values.iter().flatten().cloned().collect();
                here = Some(match here {
                    Some(h) => h.intersection(&names).cloned().collect(),
                    None => names,
                });
            }
        }
        all.extend(here?);
    }
    Some(all)
}

fn fit(r: &Resource, n: &NodeInfo) -> Result<(), Reject> {
    let (have, used) = (&n.allocatable, &n.requested);
    let mut reasons = Vec::new();
    let mut unresolvable = false;
    if n.pods.len() as i64 + 1 > have.pods {
        reasons.push("Too many pods".to_string());
    }
    let mut check = |name: &str, want: i64, have: i64, used: i64| {
        if want > 0 && want > have - used {
            reasons.push(format!("Insufficient {name}"));
            unresolvable |= want > have;
        }
    };
    check("cpu", r.cpu, have.cpu, used.cpu);
    check("memory", r.memory, have.memory, used.memory);
    check("ephemeral-storage", r.storage, have.storage, used.storage);
    for (k, v) in &r.other {
        let of = |m: &BTreeMap<String, i64>| m.get(k).copied().unwrap_or(0);
        check(k, *v, of(&have.other), of(&used.other));
    }
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(Reject {
            plugin: FIT,
            reasons,
            unresolvable,
        })
    }
}

/// The room of an empty node of this size would do for the pod.
pub fn could_fit(r: &Resource, n: &NodeInfo) -> bool {
    let have = &n.allocatable;
    r.cpu <= have.cpu
        && r.memory <= have.memory
        && r.storage <= have.storage
        && r.other
            .iter()
            .all(|(k, v)| *v <= have.other.get(k).copied().unwrap_or(0))
}

/// The score of each node by plugin, with the weight of the plugin in it.
pub fn scores(
    pod: &PodInfo,
    nodes: &[&NodeInfo],
    world: &World,
    groups: &Groups,
) -> Vec<BTreeMap<&'static str, i64>> {
    let mut out = vec![BTreeMap::new(); nodes.len()];
    let mut set = |plugin: &'static str, weight: i64, s: Vec<i64>| {
        for (o, v) in out.iter_mut().zip(s) {
            o.insert(plugin, v * weight);
        }
    };
    set(
        TAINTS,
        3,
        normalize(nodes.iter().map(|n| disliked(pod, n)).collect(), true),
    );
    set(
        NODE_AFFINITY,
        2,
        normalize(nodes.iter().map(|n| liked(pod, n)).collect(), false),
    );
    set(FIT, 1, nodes.iter().map(|n| least_used(pod, n)).collect());
    set(
        BALANCED,
        1,
        nodes.iter().map(|n| balanced(pod, n)).collect(),
    );
    set(SPREAD, 2, spread(pod, nodes, world, groups));
    set(POD_AFFINITY, 2, near(pod, nodes, world));
    let total = world.nodes().count() as i64;
    set(
        IMAGES,
        1,
        nodes.iter().map(|n| images(pod, n, world, total)).collect(),
    );
    out
}

fn normalize(mut s: Vec<i64>, reverse: bool) -> Vec<i64> {
    let most = s.iter().copied().max().unwrap_or(0);
    for v in &mut s {
        let share = if most == 0 { 0 } else { MAX * *v / most };
        *v = if reverse { MAX - share } else { share };
    }
    s
}

fn disliked(pod: &PodInfo, n: &NodeInfo) -> i64 {
    let taints = n
        .node
        .iter()
        .flat_map(|n| n.spec.iter().flat_map(|s| s.taints.iter().flatten()));
    let tolerations = pod.spec().tolerations.as_deref().unwrap_or_default();
    taints
        .filter(|t| t.effect == "PreferNoSchedule")
        .filter(|t| !tolerations.iter().any(|x| tolerates(x, t)))
        .count() as i64
}

fn liked(pod: &PodInfo, n: &NodeInfo) -> i64 {
    let (Some(node), Some(a)) = (n.node.as_deref(), pod.spec().affinity.as_ref()) else {
        return 0;
    };
    let Some(a) = &a.node_affinity else { return 0 };
    let terms = a
        .preferred_during_scheduling_ignored_during_execution
        .iter()
        .flatten();
    terms
        .filter(|t| node_term_matches(&t.preference, node))
        .map(|t| i64::from(t.weight))
        .sum()
}

fn least_used(pod: &PodInfo, n: &NodeInfo) -> i64 {
    let one = |have: i64, used: i64| {
        (have != 0).then(|| {
            if used > have {
                0
            } else {
                (have - used) * MAX / have
            }
        })
    };
    let s: Vec<i64> = [
        one(n.allocatable.cpu, n.scored.cpu + pod.scored.cpu),
        one(n.allocatable.memory, n.scored.memory + pod.scored.memory),
    ]
    .into_iter()
    .flatten()
    .collect();
    if s.is_empty() {
        0
    } else {
        s.iter().sum::<i64>() / s.len() as i64
    }
}

fn balanced(pod: &PodInfo, n: &NodeInfo) -> i64 {
    let r = &pod.requests;
    if r.cpu == 0 && r.memory == 0 {
        return 0;
    }
    let score = |cpu: i64, memory: i64| {
        let f: Vec<f64> = [(cpu, n.allocatable.cpu), (memory, n.allocatable.memory)]
            .into_iter()
            .filter(|(_, have)| *have != 0)
            .map(|(used, have)| (used as f64 / have as f64).min(1.0))
            .collect();
        let apart = if f.len() == 2 {
            ((f[0] - f[1]) / 2.0).abs()
        } else {
            0.0
        };
        ((1.0 - apart) * MAX as f64) as i64
    };
    let before = score(n.requested.cpu, n.requested.memory);
    let after = score(n.requested.cpu + r.cpu, n.requested.memory + r.memory);
    MAX / 2 + (MAX / 2 + after - before) / 2
}

fn images(pod: &PodInfo, n: &NodeInfo, world: &World, total: i64) -> i64 {
    const MB: i64 = 1024 * 1024;
    let spec = pod.spec();
    let containers: Vec<_> = spec
        .init_containers
        .iter()
        .flatten()
        .chain(&spec.containers)
        .collect();
    let of_volumes = spec
        .volumes
        .iter()
        .flatten()
        .filter_map(|v| v.image.as_ref()?.reference.as_ref());
    let wanted = containers
        .iter()
        .filter_map(|c| c.image.as_ref())
        .chain(of_volumes);
    let have = n
        .node
        .iter()
        .flat_map(|n| n.status.iter().flat_map(|s| s.images.iter().flatten()));
    let sizes: HashMap<&str, i64> = have
        .flat_map(|i| {
            i.names
                .iter()
                .flatten()
                .map(|x| (x.as_str(), i.size_bytes.unwrap_or(0)))
        })
        .collect();
    if sizes.is_empty() {
        return 0;
    }
    let sum: i64 = wanted
        .map(|w| {
            let w = image_name(w);
            let size = sizes.get(w.as_str()).copied().unwrap_or(0);
            let on = world.images.get(&w).copied().unwrap_or(0);
            (size as f64 * (on as f64 / total.max(1) as f64)) as i64
        })
        .sum();
    let (low, high) = (23 * MB, 1000 * MB * containers.len() as i64);
    if high <= low {
        return 0;
    }
    MAX * (sum.clamp(low, high) - low) / (high - low)
}

fn spread(pod: &PodInfo, nodes: &[&NodeInfo], world: &World, groups: &Groups) -> Vec<i64> {
    let zero = vec![0; nodes.len()];
    let own = pod
        .spec()
        .topology_spread_constraints
        .as_ref()
        .is_some_and(|c| !c.is_empty());
    let cs = if own {
        constraints(pod, false)
    } else {
        let Some(selector) = groups.selector(pod) else {
            return zero;
        };
        [(HOSTNAME, 3), (ZONE, 5)]
            .map(|(key, max_skew)| Constraint {
                max_skew,
                key: key.into(),
                selector: selector.clone(),
                min_domains: 1,
                honor_affinity: true,
                honor_taints: false,
            })
            .into()
    };
    if cs.is_empty() {
        return zero;
    }
    let ignored: Vec<bool> = nodes.iter().map(|n| own && !has_all_keys(n, &cs)).collect();
    let mut domains: Vec<HashMap<String, i64>> = vec![HashMap::new(); cs.len()];
    for (n, _) in nodes.iter().zip(&ignored).filter(|(_, i)| !**i) {
        for (i, c) in cs.iter().enumerate().filter(|(_, c)| c.key != HOSTNAME) {
            domains[i].insert(n.label(&c.key).cloned().unwrap_or_default(), 0);
        }
    }
    let counted = nodes.len() - ignored.iter().filter(|i| **i).count();
    let weights: Vec<f64> = cs
        .iter()
        .zip(&domains)
        .map(|(c, d)| {
            let size = if c.key == HOSTNAME { counted } else { d.len() };
            ((size + 2) as f64).ln()
        })
        .collect();
    for n in world.nodes() {
        if own && !has_all_keys(n, &cs) {
            continue;
        }
        for (i, c) in cs.iter().enumerate().filter(|(_, c)| c.key != HOSTNAME) {
            let v = n.label(&c.key).cloned().unwrap_or_default();
            if let Some(d) = domains[i].get_mut(&v) {
                if c.counts(pod, n) {
                    *d += matching(n, &c.selector, &pod.namespace);
                }
            }
        }
    }
    let raw: Vec<Option<i64>> = nodes
        .iter()
        .zip(&ignored)
        .map(|(n, ignored)| {
            if *ignored {
                return None;
            }
            let mut s = 0.0;
            for (i, c) in cs.iter().enumerate() {
                let Some(v) = n.label(&c.key) else { continue };
                let cnt = if c.key == HOSTNAME {
                    matching(n, &c.selector, &pod.namespace)
                } else {
                    domains[i].get(v).copied().unwrap_or(0)
                };
                s += cnt as f64 * weights[i] + (c.max_skew - 1) as f64;
            }
            Some(s.round() as i64)
        })
        .collect();
    let most = raw.iter().flatten().copied().max().unwrap_or(0).max(0);
    let least = raw.iter().flatten().copied().min().unwrap_or(0);
    raw.into_iter()
        .map(|s| match s {
            None => 0,
            Some(_) if most == 0 => MAX,
            Some(s) => MAX * (most + least - s) / most,
        })
        .collect()
}

fn near(pod: &PodInfo, nodes: &[&NodeInfo], world: &World) -> Vec<i64> {
    let own = !(pod.prefers.is_empty() && pod.avoids.is_empty());
    let mut topology: HashMap<&str, HashMap<&str, i64>> = HashMap::new();
    for n in world.nodes() {
        if !own && n.with_affinity == 0 {
            continue;
        }
        for p in n.pods.values().filter(|p| own || p.has_affinity()) {
            let ns = &world.namespaces;
            let terms = pod
                .prefers
                .iter()
                .filter(|t| t.matches(p, ns))
                .map(|t| (t, t.weight))
                .chain(
                    pod.avoids
                        .iter()
                        .filter(|t| t.matches(p, ns))
                        .map(|t| (t, -t.weight)),
                )
                .chain(
                    p.affinity
                        .iter()
                        .filter(|t| t.matches(pod, ns))
                        .map(|t| (t, 1)),
                )
                .chain(
                    p.prefers
                        .iter()
                        .filter(|t| t.matches(pod, ns))
                        .map(|t| (t, t.weight)),
                )
                .chain(
                    p.avoids
                        .iter()
                        .filter(|t| t.matches(pod, ns))
                        .map(|t| (t, -t.weight)),
                );
            for (t, w) in terms {
                if let Some(v) = n.label(&t.topology) {
                    *topology
                        .entry(&t.topology)
                        .or_default()
                        .entry(v)
                        .or_insert(0) += w;
                }
            }
        }
    }
    let raw: Vec<i64> = nodes
        .iter()
        .map(|n| {
            topology
                .iter()
                .filter_map(|(k, vs)| vs.get(n.label(k)?.as_str()))
                .sum()
        })
        .collect();
    let most = raw.iter().copied().max().unwrap_or(0);
    let least = raw.iter().copied().min().unwrap_or(0);
    let apart = (most - least) as f64;
    raw.into_iter()
        .map(|s| {
            if apart > 0.0 {
                (MAX as f64 * ((s - least) as f64 / apart)) as i64
            } else {
                0
            }
        })
        .collect()
}
