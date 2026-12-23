// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the controllers have in common: writing through the local copy,
//! owners, adoption, pods from a template and what a pod is up to.

use super::Ctx;
use cave_scheduler::client::events::reference;
use cave_scheduler::client::informer::{Object, Store, namespace_index};
use cave_scheduler::client::selector::Selector;
use cave_scheduler::client::{is_not_found, now};
use futures::future::join_all;
use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::core::v1::{ObjectReference, Pod, PodCondition, PodTemplateSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference, Time};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Api;
use kube::api::{DeleteParams, Patch, PatchParams, PostParams, Preconditions, PropagationPolicy};
use kube::core::Resource;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// Why a piece of work was not finished. It is tried again.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Kube(#[from] kube::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn kube(&self) -> Option<&kube::Error> {
        match self {
            Error::Kube(e) => Some(e),
            Error::Other(_) => None,
        }
    }
}

pub type Result<T = ()> = std::result::Result<T, Error>;

/// An object in a namespace that the controllers write.
pub trait Kind:
    Object
    + Serialize
    + DeserializeOwned
    + Resource<DynamicType = (), Scope = NamespaceResourceScope>
    + k8s_openapi::Resource
{
}
impl<K> Kind for K where
    K: Object
        + Serialize
        + DeserializeOwned
        + Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + k8s_openapi::Resource
{
}

impl Ctx {
    pub fn api<K: Kind>(&self, ns: &str) -> Api<K> {
        Api::namespaced(self.client.clone(), ns)
    }

    pub async fn create<K: Kind>(&self, store: &Store<K>, o: &K) -> kube::Result<K> {
        let ns = o.md().namespace.as_deref().unwrap_or("");
        let new = self.api::<K>(ns).create(&PostParams::default(), o).await?;
        store.wrote(new.clone());
        Ok(new)
    }

    pub async fn replace<K: Kind>(&self, store: &Store<K>, o: &K) -> kube::Result<K> {
        let m = o.md();
        let api = self.api::<K>(m.namespace.as_deref().unwrap_or(""));
        let r = api
            .replace(m.name.as_deref().unwrap_or(""), &PostParams::default(), o)
            .await;
        self.note(store, o, r)
    }

    pub async fn replace_status<K: Kind>(&self, store: &Store<K>, o: &K) -> kube::Result<K> {
        let m = o.md();
        let api = self.api::<K>(m.namespace.as_deref().unwrap_or(""));
        let name = m.name.as_deref().unwrap_or("");
        let r = api.replace_status(name, &PostParams::default(), o).await;
        self.note(store, o, r)
    }

    /// A strategic merge patch, only for the object with this uid.
    pub async fn patch<K: Kind>(&self, store: &Store<K>, o: &K, mut p: Value) -> kube::Result<K> {
        let m = o.md();
        p["metadata"]["uid"] = json!(m.uid);
        let api = self.api::<K>(m.namespace.as_deref().unwrap_or(""));
        let name = m.name.as_deref().unwrap_or("");
        let r = api
            .patch(name, &PatchParams::default(), &Patch::Strategic(p))
            .await;
        self.note(store, o, r)
    }

    /// The same for the status.
    pub async fn patch_status<K: Kind>(
        &self,
        store: &Store<K>,
        o: &K,
        mut p: Value,
    ) -> kube::Result<K> {
        let m = o.md();
        p["metadata"]["uid"] = json!(m.uid);
        let api = self.api::<K>(m.namespace.as_deref().unwrap_or(""));
        let name = m.name.as_deref().unwrap_or("");
        let r = api
            .patch_status(name, &PatchParams::default(), &Patch::Strategic(p))
            .await;
        self.note(store, o, r)
    }

    fn note<K: Kind>(&self, store: &Store<K>, o: &K, r: kube::Result<K>) -> kube::Result<K> {
        match r {
            Ok(new) => {
                // A write that takes the last finalizer away ends the object.
                let m = new.md();
                let ended = m.deletion_timestamp.is_some()
                    && m.finalizers.as_ref().is_none_or(|f| f.is_empty())
                    && m.deletion_grace_period_seconds == Some(0);
                if ended {
                    store.drop_uid(&new.key(), new.uid());
                } else {
                    store.wrote(new.clone());
                }
                Ok(new)
            }
            Err(e) => {
                if is_not_found(&e) {
                    store.drop_uid(&o.key(), o.uid());
                }
                Err(e)
            }
        }
    }

    /// Deletes exactly this object. That it is gone already is no error.
    pub async fn delete<K: Kind>(
        &self,
        store: &Store<K>,
        o: &K,
        policy: Option<PropagationPolicy>,
    ) -> kube::Result<bool> {
        let m = o.md();
        let dp = DeleteParams {
            propagation_policy: policy,
            preconditions: Some(Preconditions {
                uid: m.uid.clone(),
                resource_version: None,
            }),
            ..Default::default()
        };
        let api = self.api::<K>(m.namespace.as_deref().unwrap_or(""));
        match api.delete(m.name.as_deref().unwrap_or(""), &dp).await {
            Ok(e) => {
                match e.left() {
                    Some(o) => store.removed(o),
                    None => store.drop_uid(&o.key(), o.uid()),
                }
                Ok(true)
            }
            Err(e) if is_not_found(&e) => {
                store.drop_uid(&o.key(), o.uid());
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Creates a pod for `owner` and says so in an event.
    pub async fn create_pod<K: Kind>(
        &self,
        owner: &K,
        pod: &Pod,
        from: &'static str,
    ) -> Result<Pod> {
        match self.create(&self.s.pods, pod).await {
            Ok(p) => {
                let name = p.metadata.name.as_deref().unwrap_or("");
                self.events.named(from).normal(
                    reference(owner),
                    "SuccessfulCreate",
                    format!("Created pod: {name}"),
                );
                Ok(p)
            }
            Err(e) => {
                if !cave_scheduler::client::is_namespace_terminating(&e) {
                    self.events.named(from).warning(
                        reference(owner),
                        "FailedCreate",
                        format!("Error creating: {}", message(&e)),
                    );
                }
                Err(e.into())
            }
        }
    }

    pub async fn delete_pod<K: Kind>(&self, owner: &K, pod: &Pod, from: &'static str) -> Result {
        let name = pod.metadata.name.as_deref().unwrap_or("");
        match self.delete(&self.s.pods, pod, None).await {
            Ok(true) => {
                self.events.named(from).normal(
                    reference(owner),
                    "SuccessfulDelete",
                    format!("Deleted pod: {name}"),
                );
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(e) => {
                self.events.named(from).warning(
                    reference(owner),
                    "FailedDelete",
                    format!("Error deleting: {}", message(&e)),
                );
                Err(e.into())
            }
        }
    }

    /// The objects that `owner` controls, of those that `fits` lets through.
    /// One that has the labels and no controller is taken in, one that does
    /// not have the labels any more is let go.
    pub async fn claim<O: Kind, K: Kind>(
        &self,
        owner: &O,
        store: &Store<K>,
        selector: &Selector,
        fits: impl Fn(&K) -> bool,
    ) -> Result<Vec<Arc<K>>> {
        self.claim_and_hold(owner, store, selector, fits, None)
            .await
    }

    /// The same; what is taken in gets the finalizer `hold` with its owner.
    pub async fn claim_and_hold<O: Kind, K: Kind>(
        &self,
        owner: &O,
        store: &Store<K>,
        selector: &Selector,
        fits: impl Fn(&K) -> bool,
        hold: Option<&str>,
    ) -> Result<Vec<Arc<K>>> {
        let me = owner.md();
        let ns = me.namespace.as_deref().unwrap_or("");
        let going = me.deletion_timestamp.is_some();
        let mut mine = Vec::new();
        let mut may_adopt = false;
        for o in store.owned_by(owner.uid()).into_iter().filter(|o| fits(o)) {
            if selector.matches_opt(&o.md().labels) {
                mine.push(o);
            } else if !going {
                let p =
                    json!({"metadata": {"ownerReferences": [{"$patch": "delete", "uid": me.uid}]}});
                match self.patch(store, &*o, p).await {
                    Err(e)
                        if !is_not_found(&e) && cave_scheduler::client::code(&e) != Some(422) =>
                    {
                        return Err(e.into());
                    }
                    _ => {}
                }
            } else {
                mine.push(o);
            }
        }
        if going {
            return Ok(mine);
        }
        for o in store.by(&namespace_index(ns)) {
            let m = o.md();
            let free = controller_of(m).is_none() && m.deletion_timestamp.is_none();
            if !free || !selector.matches_opt(&m.labels) || !fits(&o) {
                continue;
            }
            if !may_adopt {
                // Asked at the server: the owner may be on its way out.
                let live = self
                    .api::<O>(ns)
                    .get(me.name.as_deref().unwrap_or(""))
                    .await?;
                if live.uid() != owner.uid() || live.md().deletion_timestamp.is_some() {
                    return Err(Error::Other(format!(
                        "{} is not there any more",
                        owner.key()
                    )));
                }
                may_adopt = true;
            }
            let mut p = json!({"metadata": {"ownerReferences": [controller_ref(owner)]}});
            if let Some(f) = hold {
                p["metadata"]["finalizers"] = json!([f]);
            }
            match self.patch(store, &*o, p).await {
                Ok(new) => mine.push(Arc::new(new)),
                Err(e) if is_not_found(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(mine)
    }
}

/// What the server said, without the words of the client around it.
pub fn message(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(s) => s.message.clone(),
        e => e.to_string(),
    }
}

/// The reference that makes `owner` the controller.
pub fn controller_ref<K: Kind>(owner: &K) -> OwnerReference {
    let m = owner.md();
    OwnerReference {
        api_version: K::API_VERSION.into(),
        kind: K::KIND.into(),
        name: m.name.clone().unwrap_or_default(),
        uid: m.uid.clone().unwrap_or_default(),
        controller: Some(true),
        block_owner_deletion: Some(true),
    }
}

pub fn controller_of(m: &ObjectMeta) -> Option<&OwnerReference> {
    m.owner_references
        .iter()
        .flatten()
        .find(|r| r.controller == Some(true))
}

/// The key of the controller of an object, if it is of the kind `K`.
pub fn owner_key<K: Kind>(m: &ObjectMeta) -> Option<String> {
    let r = controller_of(m)?;
    let group = |v: &str| {
        v.split_once('/')
            .map_or(String::new(), |(g, _)| g.to_string())
    };
    let same = r.kind == K::KIND && group(&r.api_version) == group(K::API_VERSION);
    same.then(|| format!("{}/{}", m.namespace.as_deref().unwrap_or(""), r.name))
}

/// The owner of this object in `store`, if it is still the same one.
pub fn owner_in<K: Kind>(store: &Store<K>, m: &ObjectMeta) -> Option<Arc<K>> {
    let o = store.get(&owner_key::<K>(m)?)?;
    (o.uid() == controller_of(m)?.uid).then_some(o)
}

/// A pod as the template describes it.
pub fn pod_from<K: Kind>(owner: &K, t: &PodTemplateSpec) -> Pod {
    let m = owner.md();
    let of = t.metadata.clone().unwrap_or_default();
    // A prefix that ends in a dash where the name allows it.
    let name = m.name.clone().unwrap_or_default();
    Pod {
        metadata: ObjectMeta {
            generate_name: Some(format!("{name}-")),
            namespace: m.namespace.clone(),
            labels: of.labels,
            annotations: of.annotations,
            finalizers: of.finalizers,
            owner_references: Some(vec![controller_ref(owner)]),
            ..Default::default()
        },
        spec: t.spec.clone(),
        status: None,
    }
}

pub fn phase(p: &Pod) -> &str {
    p.status
        .as_ref()
        .and_then(|s| s.phase.as_deref())
        .unwrap_or("")
}

pub fn has_ended(p: &Pod) -> bool {
    matches!(phase(p), "Succeeded" | "Failed")
}

pub fn is_going(p: &Pod) -> bool {
    p.metadata.deletion_timestamp.is_some()
}

pub fn is_active(p: &Pod) -> bool {
    !has_ended(p) && !is_going(p)
}

pub fn pod_condition<'a>(p: &'a Pod, kind: &str) -> Option<&'a PodCondition> {
    p.status
        .as_ref()?
        .conditions
        .as_ref()?
        .iter()
        .find(|c| c.type_ == kind)
}

pub fn is_ready(p: &Pod) -> bool {
    pod_condition(p, "Ready").is_some_and(|c| c.status == "True")
}

pub fn node_name(p: &Pod) -> &str {
    p.spec
        .as_ref()
        .and_then(|s| s.node_name.as_deref())
        .unwrap_or("")
}

/// How long ago that was; nothing for a time in the future.
pub fn since(t: &Time) -> Duration {
    let ms = now().0.as_millisecond() - t.0.as_millisecond();
    Duration::from_millis(ms.max(0) as u64)
}

/// How long the pod still has to stay ready until it counts as available.
/// `None`: it is not ready.
pub fn available_in(p: &Pod, min_ready: i32) -> Option<Duration> {
    let c = pod_condition(p, "Ready").filter(|c| c.status == "True")?;
    if min_ready <= 0 {
        return Some(Duration::ZERO);
    }
    let need = Duration::from_secs(min_ready as u64);
    let ready = c
        .last_transition_time
        .as_ref()
        .map_or(Duration::ZERO, since);
    Some(need.saturating_sub(ready))
}

pub fn is_available(p: &Pod, min_ready: i32) -> bool {
    available_in(p, min_ready) == Some(Duration::ZERO)
}

/// The soonest time at which one of the ready pods becomes available.
pub fn next_available<'a>(
    pods: impl IntoIterator<Item = &'a Pod>,
    min_ready: i32,
) -> Option<Duration> {
    let waits = pods.into_iter().filter_map(|p| available_in(p, min_ready));
    waits
        .filter(|d| !d.is_zero())
        .min()
        .map(|d| d.max(Duration::from_millis(200)))
}

fn restarts(p: &Pod) -> i32 {
    let all = p
        .status
        .iter()
        .flat_map(|s| s.container_statuses.iter().flatten());
    all.map(|c| c.restart_count).max().unwrap_or(0)
}

fn time(t: Option<&Time>) -> i64 {
    t.map_or(i64::MAX, |t| t.0.as_second())
}

/// The age in powers of two, so that pods of about the same age are equal.
fn age(t: i64) -> i64 {
    let s = now().0.as_second().saturating_sub(t);
    if s <= 0 {
        0
    } else {
        i64::from(64 - (s as u64).leading_zeros())
    }
}

/// Sorts pods so that those come first that are missed least. `near` says how
/// many pods of the same group are on the node of a pod.
pub fn sort_for_deletion(pods: &mut [Arc<Pod>], near: impl Fn(&Pod) -> usize) {
    pods.sort_by_cached_key(|p| {
        let phase = match phase(p) {
            "Pending" => 0,
            "Unknown" => 1,
            _ => 2,
        };
        let cost: i32 = p
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get("controller.kubernetes.io/pod-deletion-cost"))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let ready = is_ready(p);
        let since = pod_condition(p, "Ready").and_then(|c| c.last_transition_time.as_ref());
        let ready_age = if ready { age(time(since)) } else { 0 };
        (
            !node_name(p).is_empty(),
            phase,
            ready,
            cost,
            std::cmp::Reverse(near(p)),
            ready_age,
            std::cmp::Reverse(restarts(p)),
            age(time(p.metadata.creation_timestamp.as_ref())),
            p.metadata.uid.clone(),
        )
    });
}

/// Runs `f` `n` times, first once, then twice as often each time, and stops
/// after a round with a failure: a quota that is used up is not run against
/// hundreds of times. Gives the number of successes and the first failure.
pub async fn slow_start<F, Fut, T>(n: usize, f: F) -> (usize, Option<Error>)
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let (mut done, mut size, mut ok) = (0, 1, 0);
    while done < n {
        let size_now = size.min(n - done);
        let round = join_all((done..done + size_now).map(&f)).await;
        done += size_now;
        size *= 2;
        let mut failed = None;
        for r in round {
            match r {
                Ok(_) => ok += 1,
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        if failed.is_some() {
            return (ok, failed);
        }
    }
    (ok, None)
}

/// All of it, and the first failure.
pub async fn all_of<T>(work: impl IntoIterator<Item = impl Future<Output = Result<T>>>) -> Result {
    let mut first = Ok(());
    for r in join_all(work).await {
        if let Err(e) = r {
            first = first.and(Err(e));
        }
    }
    first
}

/// A number or a share of `all`.
pub fn scaled(v: Option<&IntOrString>, all: i32, up: bool) -> i32 {
    match v {
        None => 0,
        Some(IntOrString::Int(n)) => *n,
        Some(IntOrString::String(s)) => {
            let p: i64 = s.trim_end_matches('%').parse().unwrap_or(0);
            let n = p * i64::from(all);
            (if up {
                (n + 99).div_euclid(100)
            } else {
                n.div_euclid(100)
            }) as i32
        }
    }
}

/// The letters names of generated objects are made of: no vowels, so that no
/// words come out.
const LETTERS: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";

/// A short name for a template. Another `collision` gives another name for the
/// same template.
pub fn template_hash<T: Serialize>(t: &T, collision: Option<i32>) -> String {
    let text = serde_json::to_vec(t).unwrap_or_default();
    let mut h: u32 = 2_166_136_261;
    let more = collision.map(i32::to_le_bytes);
    for b in text.iter().chain(more.iter().flatten()) {
        h = (h ^ u32::from(*b)).wrapping_mul(16_777_619);
    }
    h.to_string()
        .bytes()
        .map(|b| LETTERS[b as usize % LETTERS.len()] as char)
        .collect()
}

/// A reference for events about an object that is only known by its owner.
pub fn node_reference(name: &str) -> ObjectReference {
    ObjectReference {
        kind: Some("Node".into()),
        name: Some(name.into()),
        // Events of nodes carry the name in the place of the uid.
        uid: Some(name.into()),
        ..Default::default()
    }
}
