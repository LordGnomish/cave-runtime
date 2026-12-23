// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Volumes: where a claim that is bound may be used, and the binding of
//! claims that wait for their first pod.

use super::node::{NodeInfo, PodInfo, World};
use super::Reject;
use crate::client::informer::{split_key, Store};
use crate::client::quantity::Quantity;
use crate::client::selector::{node_selector_matches, Selector};
use k8s_openapi::api::core::v1::{
    Node, ObjectReference, PersistentVolume, PersistentVolumeClaim, TypedLocalObjectReference,
    Volume,
};
use k8s_openapi::api::storage::v1::{CSINode, StorageClass};
use kube::api::PostParams;
use kube::{Api, Client};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const BINDING: &str = "VolumeBinding";
pub const ZONE: &str = "VolumeZone";
pub const RESTRICTIONS: &str = "VolumeRestrictions";
pub const LIMITS: &str = "NodeVolumeLimits";

const COMPLETED: &str = "pv.kubernetes.io/bind-completed";
const BY_CONTROLLER: &str = "pv.kubernetes.io/bound-by-controller";
const SELECTED_NODE: &str = "volume.kubernetes.io/selected-node";
const ZONES: [&str; 4] = [
    "topology.kubernetes.io/zone",
    "topology.kubernetes.io/region",
    "failure-domain.beta.kubernetes.io/zone",
    "failure-domain.beta.kubernetes.io/region",
];

/// The objects about volumes.
pub struct Volumes {
    pub claims: Arc<Store<PersistentVolumeClaim>>,
    pub volumes: Arc<Store<PersistentVolume>>,
    pub classes: Arc<Store<StorageClass>>,
    pub csi_nodes: Arc<Store<CSINode>>,
    /// Volumes that are given to a claim while the server does not know yet.
    reserved: Mutex<HashMap<String, String>>,
}

/// What the volumes of one pod mean for its scheduling.
#[derive(Clone, Default)]
pub struct Wanted {
    bound: Vec<Arc<PersistentVolumeClaim>>,
    waiting: Vec<Arc<PersistentVolumeClaim>>,
    /// Pods that use a claim only one pod may use.
    pub rivals: HashSet<String>,
    disks: Vec<Volume>,
}

impl Wanted {
    pub fn is_empty(&self) -> bool {
        self.bound.is_empty() && self.waiting.is_empty() && self.disks.is_empty()
    }
}

/// How the claims that wait are served on one node.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// Claim and the volume it gets.
    fixed: Vec<(String, String)>,
    /// Claims for which a volume is made on the node.
    made: Vec<String>,
}

fn reject(plugin: &'static str, reason: impl Into<String>, final_: bool) -> Reject {
    Reject {
        plugin,
        reasons: vec![reason.into()],
        unresolvable: final_,
    }
}

fn annotation<'a>(m: &'a kube::api::ObjectMeta, key: &str) -> Option<&'a String> {
    m.annotations.as_ref()?.get(key)
}

/// The class of a claim; the annotation is older than the field.
fn class_of(m: &kube::api::ObjectMeta, field: Option<&String>) -> String {
    annotation(m, "volume.beta.kubernetes.io/storage-class")
        .or(field)
        .cloned()
        .unwrap_or_default()
}

fn same_disk(a: &Volume, b: &Volume) -> bool {
    if let (Some(a), Some(b)) = (&a.gce_persistent_disk, &b.gce_persistent_disk) {
        return a.pd_name == b.pd_name && !(a.read_only == Some(true) && b.read_only == Some(true));
    }
    if let (Some(a), Some(b)) = (&a.aws_elastic_block_store, &b.aws_elastic_block_store) {
        return a.volume_id == b.volume_id;
    }
    if let (Some(a), Some(b)) = (&a.iscsi, &b.iscsi) {
        return a.iqn == b.iqn && !(a.read_only == Some(true) && b.read_only == Some(true));
    }
    if let (Some(a), Some(b)) = (&a.rbd, &b.rbd) {
        return a.monitors.iter().any(|m| b.monitors.contains(m))
            && a.pool == b.pool
            && a.image == b.image
            && !(a.read_only == Some(true) && b.read_only == Some(true));
    }
    false
}

impl Volumes {
    pub fn new() -> Self {
        Volumes {
            claims: Arc::default(),
            volumes: Arc::default(),
            classes: Arc::default(),
            csi_nodes: Arc::default(),
            reserved: Mutex::default(),
        }
    }

    /// Looks at the volumes of a pod before any node is looked at.
    pub fn wanted(&self, pod: &PodInfo, world: &World) -> Result<Wanted, Reject> {
        let mut w = Wanted::default();
        for v in pod.spec().volumes.iter().flatten() {
            if v.gce_persistent_disk.is_some()
                || v.aws_elastic_block_store.is_some()
                || v.iscsi.is_some()
                || v.rbd.is_some()
            {
                w.disks.push(v.clone());
            }
        }
        for key in &pod.claims {
            let name = split_key(key).1;
            let Some(c) = self.claims.get(key) else {
                let inline = pod.spec().volumes.iter().flatten().any(|v| {
                    v.ephemeral.is_some()
                        && name.strip_suffix(&v.name).is_some_and(|p| p.ends_with('-'))
                });
                return Err(reject(
                    BINDING,
                    if inline {
                        format!("waiting for ephemeral volume controller to create the persistentvolumeclaim \"{name}\"")
                    } else {
                        format!("persistentvolumeclaim \"{name}\" not found")
                    },
                    true,
                ));
            };
            if c.metadata.deletion_timestamp.is_some() {
                return Err(reject(
                    BINDING,
                    format!("persistentvolumeclaim \"{name}\" is being deleted"),
                    true,
                ));
            }
            let spec = c.spec.clone().unwrap_or_default();
            if spec
                .access_modes
                .iter()
                .flatten()
                .any(|m| m == "ReadWriteOncePod")
            {
                let users = world.nodes().flat_map(|n| n.pods.values());
                w.rivals.extend(
                    users
                        .filter(|p| p.claims.contains(key))
                        .map(|p| p.uid.clone()),
                );
            }
            let has_volume = spec.volume_name.as_ref().is_some_and(|v| !v.is_empty());
            if has_volume && annotation(&c.metadata, COMPLETED).is_some() {
                w.bound.push(c);
                continue;
            }
            let class = self
                .classes
                .get(&class_of(&c.metadata, spec.storage_class_name.as_ref()));
            let waits = class
                .is_some_and(|s| s.volume_binding_mode.as_deref() == Some("WaitForFirstConsumer"));
            if waits && !has_volume {
                w.waiting.push(c);
            } else {
                return Err(reject(
                    BINDING,
                    "pod has unbound immediate PersistentVolumeClaims",
                    true,
                ));
            }
        }
        Ok(w)
    }

    fn volume_of(&self, c: &PersistentVolumeClaim) -> Option<Arc<PersistentVolume>> {
        self.volumes.get(c.spec.as_ref()?.volume_name.as_deref()?)
    }

    /// Whether the node can give the pod its volumes.
    pub fn filter(&self, w: &Wanted, node: &NodeInfo) -> Result<(), Reject> {
        if !w.rivals.is_empty() {
            return Err(reject(
                RESTRICTIONS,
                "node(s) unavailable due to PersistentVolumeClaim with \
                ReadWriteOncePod access mode already in-use by another pod",
                false,
            ));
        }
        for d in &w.disks {
            let others = node
                .pods
                .values()
                .flat_map(|p| p.spec().volumes.iter().flatten());
            if others.into_iter().any(|o| same_disk(d, o)) {
                return Err(reject(RESTRICTIONS, "node(s) had no available disk", false));
            }
        }
        if w.bound.is_empty() && w.waiting.is_empty() {
            return Ok(());
        }
        let Some(n) = node.node.as_deref() else {
            return Ok(());
        };
        self.within_limits(w, node, n)?;
        for c in &w.bound {
            let Some(pv) = self.volume_of(c) else {
                return Err(reject(
                    BINDING,
                    "node(s) unavailable due to one or more pvc(s) bound to non-existent pv(s)",
                    true,
                ));
            };
            if !fits(&pv, n) {
                return Err(reject(
                    BINDING,
                    "node(s) didn't match PersistentVolume's node affinity",
                    true,
                ));
            }
        }
        if !w.waiting.is_empty() {
            self.plan(w, n)?;
        }
        let zoned = ZONES.iter().any(|z| node.label(z).is_some());
        for c in w.bound.iter().filter(|_| zoned) {
            let Some(pv) = self.volume_of(c) else {
                continue;
            };
            for (k, v) in pv
                .metadata
                .labels
                .iter()
                .flatten()
                .filter(|(k, _)| ZONES.contains(&k.as_str()))
            {
                if !node
                    .label(k)
                    .is_some_and(|have| v.split("__").any(|z| z == have))
                {
                    return Err(reject(ZONE, "node(s) had no available volume zone", true));
                }
            }
        }
        Ok(())
    }

    /// The driver of a claim and the name of its volume there.
    fn handle(&self, claim: &str) -> Option<(String, String)> {
        let c = self.claims.get(claim)?;
        if let Some(pv) = self.volume_of(&c) {
            let csi = pv.spec.as_ref()?.csi.as_ref()?;
            return Some((csi.driver.clone(), csi.volume_handle.clone()));
        }
        let class = class_of(&c.metadata, c.spec.as_ref()?.storage_class_name.as_ref());
        Some((
            self.classes.get(&class)?.provisioner.clone(),
            format!("claim {claim}"),
        ))
    }

    fn within_limits(&self, w: &Wanted, node: &NodeInfo, n: &Node) -> Result<(), Reject> {
        let Some(csi) = self.csi_nodes.get(n.metadata.name.as_deref().unwrap_or("")) else {
            return Ok(());
        };
        let limits: HashMap<&str, i32> = csi
            .spec
            .drivers
            .iter()
            .filter_map(|d| Some((d.name.as_str(), d.allocatable.as_ref()?.count?)))
            .collect();
        if limits.is_empty() {
            return Ok(());
        }
        let mut used: HashMap<String, HashSet<String>> = HashMap::new();
        for c in node.pods.values().flat_map(|p| &p.claims) {
            if let Some((d, v)) = self.handle(c) {
                used.entry(d).or_default().insert(v);
            }
        }
        for c in w.bound.iter().chain(&w.waiting) {
            use crate::client::informer::Object;
            let Some((d, v)) = self.handle(&c.key()) else {
                continue;
            };
            let Some(limit) = limits.get(d.as_str()) else {
                continue;
            };
            let set = used.entry(d).or_default();
            if set.insert(v) && set.len() > *limit as usize {
                return Err(reject(LIMITS, "node(s) exceed max volume count", false));
            }
        }
        Ok(())
    }

    /// Which volumes the waiting claims get on this node.
    pub fn plan(&self, w: &Wanted, node: &Node) -> Result<Plan, Reject> {
        use crate::client::informer::Object;
        let mut plan = Plan::default();
        let reserved = self.reserved.lock().unwrap_or_else(|e| e.into_inner());
        let mut taken: HashSet<String> = HashSet::new();
        for c in &w.waiting {
            let key = c.key();
            let mut found: Option<(Quantity, String)> = None;
            for pv in self.volumes.list() {
                let name = pv.key();
                let free = !taken.contains(&name) && reserved.get(&name).is_none_or(|k| *k == key);
                if !free || !serves(&pv, c) || !fits(&pv, node) {
                    continue;
                }
                let size = capacity(pv.spec.as_ref().and_then(|s| s.capacity.as_ref()));
                if found
                    .as_ref()
                    .is_none_or(|(s, _)| size.cmp_amount(s).is_lt())
                {
                    found = Some((size, name));
                }
            }
            if let Some((_, name)) = found {
                taken.insert(name.clone());
                plan.fixed.push((key, name));
                continue;
            }
            let field = c.spec.as_ref().and_then(|s| s.storage_class_name.as_ref());
            let class = self.classes.get(&class_of(&c.metadata, field));
            let possible = class.is_some_and(|s| {
                let topologies = s.allowed_topologies.as_deref().unwrap_or_default();
                s.provisioner != "kubernetes.io/no-provisioner"
                    && (topologies.is_empty()
                        || topologies.iter().any(|t| {
                            t.match_label_expressions.iter().flatten().all(|e| {
                                let have =
                                    node.metadata.labels.as_ref().and_then(|l| l.get(&e.key));
                                have.is_some_and(|v| e.values.contains(v))
                            })
                        }))
            });
            if !possible {
                return Err(reject(
                    BINDING,
                    "node(s) didn't find available persistent volumes to bind",
                    true,
                ));
            }
            plan.made.push(key);
        }
        Ok(plan)
    }

    /// Keeps the volumes of a plan for its claims.
    pub fn reserve(&self, plan: &Plan) {
        let mut r = self.reserved.lock().unwrap_or_else(|e| e.into_inner());
        for (claim, pv) in &plan.fixed {
            r.insert(pv.clone(), claim.clone());
        }
    }

    pub fn unreserve(&self, plan: &Plan) {
        let mut r = self.reserved.lock().unwrap_or_else(|e| e.into_inner());
        for (_, pv) in &plan.fixed {
            r.remove(pv);
        }
    }

    /// Writes the plan down.
    pub async fn write(&self, client: &Client, plan: &Plan, node: &str) -> Result<(), String> {
        let pp = PostParams::default();
        for (claim, name) in &plan.fixed {
            let (Some(c), Some(pv)) = (self.claims.get(claim), self.volumes.get(name)) else {
                return Err(format!("the volume {name} or the claim {claim} has gone"));
            };
            let mut pv = (*pv).clone();
            let Some(spec) = pv.spec.as_mut() else {
                continue;
            };
            spec.claim_ref = Some(ObjectReference {
                api_version: Some("v1".into()),
                kind: Some("PersistentVolumeClaim".into()),
                namespace: c.metadata.namespace.clone(),
                name: c.metadata.name.clone(),
                uid: c.metadata.uid.clone(),
                resource_version: c.metadata.resource_version.clone(),
                field_path: None,
            });
            let notes = pv.metadata.annotations.get_or_insert_with(BTreeMap::new);
            notes.insert(BY_CONTROLLER.into(), "yes".into());
            let api: Api<PersistentVolume> = Api::all(client.clone());
            let new = api
                .replace(name, &pp, &pv)
                .await
                .map_err(|e| e.to_string())?;
            self.volumes.wrote(new);
        }
        for claim in &plan.made {
            let Some(c) = self.claims.get(claim) else {
                return Err(format!("the claim {claim} has gone"));
            };
            let mut c = (*c).clone();
            let notes = c.metadata.annotations.get_or_insert_with(BTreeMap::new);
            notes.insert(SELECTED_NODE.into(), node.into());
            let (ns, name) = split_key(claim);
            let api: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), ns);
            let new = api
                .replace(name, &pp, &c)
                .await
                .map_err(|e| e.to_string())?;
            self.claims.wrote(new);
        }
        Ok(())
    }

    /// Waits until every claim of the plan is bound.
    pub async fn wait(&self, plan: &Plan, node: &str, limit: Duration) -> Result<(), String> {
        let end = tokio::time::Instant::now() + limit;
        loop {
            let mut open = 0;
            for claim in plan.made.iter().chain(plan.fixed.iter().map(|(c, _)| c)) {
                let Some(c) = self.claims.get(claim) else {
                    return Err(format!("the claim {claim} has gone"));
                };
                let has = c.spec.as_ref().is_some_and(|s| s.volume_name.is_some());
                if has && annotation(&c.metadata, COMPLETED).is_some() {
                    continue;
                }
                open += 1;
                let made_here = plan.made.contains(claim);
                if made_here
                    && annotation(&c.metadata, SELECTED_NODE).map(String::as_str) != Some(node)
                {
                    return Err(format!(
                        "the volume for {claim} could not be made on {node}"
                    ));
                }
            }
            if open == 0 {
                return Ok(());
            }
            if tokio::time::Instant::now() > end {
                return Err("binding volumes: timed out waiting for the claims".into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

impl Default for Volumes {
    fn default() -> Self {
        Self::new()
    }
}

fn capacity(
    list: Option<&BTreeMap<String, k8s_openapi::apimachinery::pkg::api::resource::Quantity>>,
) -> Quantity {
    list.and_then(|l| l.get("storage"))
        .map(Quantity::from_api)
        .unwrap_or(Quantity::ZERO)
}

/// The volume may be used on the node.
fn fits(pv: &PersistentVolume, node: &Node) -> bool {
    let required = pv
        .spec
        .as_ref()
        .and_then(|s| s.node_affinity.as_ref())
        .and_then(|a| a.required.as_ref());
    required.is_none_or(|r| node_selector_matches(r, node))
}

/// The volume is free and is what the claim asks for.
fn serves(pv: &PersistentVolume, c: &PersistentVolumeClaim) -> bool {
    let (Some(v), Some(want)) = (&pv.spec, &c.spec) else {
        return false;
    };
    if pv.metadata.deletion_timestamp.is_some() {
        return false;
    }
    if let Some(r) = &v.claim_ref {
        let same = r.name == c.metadata.name && r.namespace == c.metadata.namespace;
        if !same
            || r.uid
                .as_ref()
                .is_some_and(|u| Some(u) != c.metadata.uid.as_ref())
        {
            return false;
        }
    }
    let requested = capacity(want.resources.as_ref().and_then(|r| r.requests.as_ref()));
    let block = |m: &Option<String>| m.as_deref() == Some("Block");
    let source: Option<&TypedLocalObjectReference> = want.data_source.as_ref();
    source.is_none()
        && class_of(&pv.metadata, v.storage_class_name.as_ref())
            == class_of(&c.metadata, want.storage_class_name.as_ref())
        && block(&v.volume_mode) == block(&want.volume_mode)
        && capacity(v.capacity.as_ref()).cmp_amount(&requested).is_ge()
        && want
            .access_modes
            .iter()
            .flatten()
            .all(|m| v.access_modes.iter().flatten().any(|x| x == m))
        && want
            .selector
            .as_ref()
            .is_none_or(|s| Selector::of(Some(s)).matches_opt(&pv.metadata.labels))
}
