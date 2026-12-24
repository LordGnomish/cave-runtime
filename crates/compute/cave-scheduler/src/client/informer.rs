// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A local copy of a resource, kept by a list and a watch.
//!
//! The store also takes the answers to the writes of this program
//! ([`Store::wrote`], [`Store::removed`]). A control loop that has just
//! created a pod therefore sees it at once and does not create it a second
//! time while the watch is behind; upstream has its expectations for that.
//! Resource versions decide what is newer, and an object that is gone does not
//! come back with an answer that arrives late.

use futures::StreamExt;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{ListParams, PartialObjectMeta, WatchEvent, WatchParams};
use kube::core::ObjectList;
use kube::Api;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// An object with metadata.
pub trait Object: Clone + Debug + Send + Sync + 'static {
    fn md(&self) -> &ObjectMeta;

    /// `namespace/name`, or the name alone.
    fn key(&self) -> String {
        key_of(self.md())
    }

    fn uid(&self) -> &str {
        self.md().uid.as_deref().unwrap_or("")
    }

    /// More keys under which [`Store::by`] finds the object.
    fn index(&self) -> Vec<String> {
        Vec::new()
    }
}

pub fn key_of(m: &ObjectMeta) -> String {
    let name = m.name.as_deref().unwrap_or("");
    match m.namespace.as_deref() {
        Some(ns) if !ns.is_empty() => format!("{ns}/{name}"),
        _ => name.to_string(),
    }
}

/// `namespace/name` in its two parts.
pub fn split_key(key: &str) -> (&str, &str) {
    key.split_once('/').unwrap_or(("", key))
}

macro_rules! objects {
    ($($t:ty),* $(,)?) => {$(
        impl Object for $t {
            fn md(&self) -> &ObjectMeta { &self.metadata }
        }
    )*};
}

use k8s_openapi::api::{
    apps::v1 as apps, batch::v1 as batch, coordination::v1 as coordination, core::v1 as core,
    discovery::v1 as discovery, policy::v1 as policy, scheduling::v1 as scheduling,
    storage::v1 as storage,
};

objects!(
    core::Node,
    core::Namespace,
    core::Service,
    core::ConfigMap,
    core::ServiceAccount,
    core::PersistentVolume,
    core::PersistentVolumeClaim,
    core::ResourceQuota,
    core::ReplicationController,
    apps::Deployment,
    apps::ReplicaSet,
    apps::StatefulSet,
    apps::DaemonSet,
    apps::ControllerRevision,
    batch::Job,
    batch::CronJob,
    coordination::Lease,
    discovery::EndpointSlice,
    policy::PodDisruptionBudget,
    scheduling::PriorityClass,
    storage::StorageClass,
    storage::CSINode,
);

impl Object for core::Pod {
    fn md(&self) -> &ObjectMeta {
        &self.metadata
    }

    fn index(&self) -> Vec<String> {
        match self.spec.as_ref().and_then(|s| s.node_name.as_deref()) {
            Some(n) if !n.is_empty() => vec![node_index(n)],
            _ => vec![],
        }
    }
}

impl<K: Clone + Debug + Send + Sync + 'static> Object for PartialObjectMeta<K> {
    fn md(&self) -> &ObjectMeta {
        &self.metadata
    }
}

/// The index of the pods of a node.
pub fn node_index(node: &str) -> String {
    format!("node:{node}")
}

/// The index of what an owner controls.
pub fn owner_index(uid: &str) -> String {
    format!("owner:{uid}")
}

/// The index of a namespace.
pub fn namespace_index(ns: &str) -> String {
    format!("ns:{ns}")
}

/// The index of the one object with a uid.
pub fn uid_index(uid: &str) -> String {
    format!("uid:{uid}")
}

/// What happened to an object.
#[derive(Clone, Debug)]
pub enum Delta<K> {
    Added(Arc<K>),
    /// The object before and after.
    Updated(Arc<K>, Arc<K>),
    Deleted(Arc<K>),
}

impl<K> Delta<K> {
    /// The object as it is now, or was last.
    pub fn object(&self) -> &Arc<K> {
        match self {
            Delta::Added(o) | Delta::Updated(_, o) | Delta::Deleted(o) => o,
        }
    }
}

type Handler<K> = Arc<dyn Fn(&Delta<K>) + Send + Sync>;

struct Inner<K> {
    objects: HashMap<String, Arc<K>>,
    index: HashMap<String, HashSet<String>>,
    /// The uids that were deleted last.
    gone: HashSet<String>,
    gone_order: VecDeque<String>,
    /// The newest version the server told on its own.
    seen: u64,
}

/// How many deleted uids are remembered.
const GONE: usize = 20_000;

/// The local copy.
pub struct Store<K> {
    inner: RwLock<Inner<K>>,
    /// One change at a time, so that the handlers see them in order.
    order: std::sync::Mutex<()>,
    handlers: RwLock<Vec<Handler<K>>>,
    synced: watch::Sender<bool>,
}

fn version(m: &ObjectMeta) -> u64 {
    m.resource_version
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

impl<K: Object> Default for Store<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Object> Store<K> {
    pub fn new() -> Self {
        Store {
            inner: RwLock::new(Inner {
                objects: HashMap::new(),
                index: HashMap::new(),
                gone: HashSet::new(),
                gone_order: VecDeque::new(),
                seen: 0,
            }),
            order: std::sync::Mutex::new(()),
            handlers: RwLock::new(Vec::new()),
            synced: watch::channel(false).0,
        }
    }

    /// Calls `f` for every change from now on. `f` must not wait and must not
    /// write to this store.
    pub fn on_change(&self, f: impl Fn(&Delta<K>) + Send + Sync + 'static) {
        self.handlers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(f));
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner<K>> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner<K>> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    fn tell(&self, deltas: Vec<Delta<K>>) {
        let handlers = self
            .handlers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for d in &deltas {
            for h in &handlers {
                h(d);
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<Arc<K>> {
        self.read().objects.get(key).cloned()
    }

    pub fn get_in(&self, namespace: &str, name: &str) -> Option<Arc<K>> {
        self.get(&format!("{namespace}/{name}"))
    }

    pub fn list(&self) -> Vec<Arc<K>> {
        self.read().objects.values().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.read().objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The objects under a key of an index.
    pub fn by(&self, index: &str) -> Vec<Arc<K>> {
        let g = self.read();
        let keys = g.index.get(index);
        keys.into_iter()
            .flatten()
            .filter_map(|k| g.objects.get(k).cloned())
            .collect()
    }

    pub fn in_namespace(&self, ns: &str) -> Vec<Arc<K>> {
        self.by(&namespace_index(ns))
    }

    /// What this owner controls.
    pub fn owned_by(&self, uid: &str) -> Vec<Arc<K>> {
        self.by(&owner_index(uid))
    }

    /// The object with this uid.
    pub fn by_uid(&self, uid: &str) -> Option<Arc<K>> {
        self.by(&uid_index(uid)).into_iter().next()
    }

    /// The first list is in the store.
    pub fn is_synced(&self) -> bool {
        *self.synced.borrow()
    }

    pub async fn synced(&self) {
        let mut rx = self.synced.subscribe();
        let _ = rx.wait_for(|s| *s).await;
    }

    /// An object as the watch brings it.
    pub fn apply(&self, obj: K) {
        let _order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let deltas = {
            let mut g = self.write();
            g.seen = g.seen.max(version(obj.md()));
            g.put(obj)
        };
        self.tell(deltas);
    }

    /// The answer to a write of this program.
    pub fn wrote(&self, obj: K) {
        let _order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let deltas = self.write().put(obj);
        self.tell(deltas);
    }

    /// The answer to a deletion by this program: an object that still waits
    /// for its finalizers or its grace period stays, any other is gone.
    pub fn removed(&self, obj: K) {
        let m = obj.md();
        let waits = m.finalizers.as_ref().is_some_and(|f| !f.is_empty())
            || m.deletion_grace_period_seconds.unwrap_or(0) > 0;
        if waits {
            self.wrote(obj)
        } else {
            self.drop_uid(&obj.key(), obj.uid())
        }
    }

    /// The server says that this object is not there any more.
    pub fn drop_uid(&self, key: &str, uid: &str) {
        let _order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let deltas = {
            let mut g = self.write();
            g.bury(uid);
            let same = g.objects.get(key).is_some_and(|o| o.uid() == uid);
            if same {
                g.take(key).into_iter().map(Delta::Deleted).collect()
            } else {
                vec![]
            }
        };
        self.tell(deltas);
    }

    /// The watch says that the object was deleted.
    pub fn delete(&self, obj: K) {
        {
            let mut g = self.write();
            g.seen = g.seen.max(version(obj.md()));
        }
        self.drop_uid(&obj.key(), obj.uid());
    }

    /// A new list, read at version `at`.
    pub fn replace(&self, list: Vec<K>, at: u64) {
        let _order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let deltas = {
            let mut g = self.write();
            // A server that went back in time (a restored store) is right about
            // everything, also about what looks newer here.
            let back = at != 0 && at < g.seen;
            g.seen = at;
            let keep: HashSet<String> = list.iter().map(|o| o.key()).collect();
            let old: Vec<String> = g
                .objects
                .iter()
                .filter(|(k, o)| !keep.contains(*k) && (back || version(o.md()) <= at || at == 0))
                .map(|(k, _)| k.clone())
                .collect();
            let mut deltas = Vec::new();
            for k in old {
                if let Some(o) = g.take(&k) {
                    g.bury(o.uid());
                    deltas.push(Delta::Deleted(o));
                }
            }
            for o in list {
                if back {
                    if let Some(old) = g.objects.get(&o.key()).filter(|x| x.uid() == o.uid()) {
                        let old = old.clone();
                        g.take(&o.key());
                        let new = Arc::new(o);
                        g.insert(new.clone());
                        deltas.push(Delta::Updated(old, new));
                        continue;
                    }
                    g.gone.remove(o.uid());
                }
                deltas.extend(g.put(o));
            }
            deltas
        };
        self.tell(deltas);
        self.synced.send_replace(true);
    }
}

impl<K: Object> Inner<K> {
    fn keys_of(o: &K) -> Vec<String> {
        let m = o.md();
        let mut keys = o.index();
        if let Some(uid) = &m.uid {
            keys.push(uid_index(uid));
        }
        if let Some(ns) = &m.namespace {
            keys.push(namespace_index(ns));
        }
        let owner = m
            .owner_references
            .iter()
            .flatten()
            .find(|r| r.controller == Some(true));
        keys.extend(owner.map(|r| owner_index(&r.uid)));
        keys
    }

    fn insert(&mut self, o: Arc<K>) {
        let key = o.key();
        for i in Self::keys_of(&o) {
            self.index.entry(i).or_default().insert(key.clone());
        }
        self.objects.insert(key, o);
    }

    fn take(&mut self, key: &str) -> Option<Arc<K>> {
        let o = self.objects.remove(key)?;
        for i in Self::keys_of(&o) {
            if let Some(s) = self.index.get_mut(&i) {
                s.remove(key);
                if s.is_empty() {
                    self.index.remove(&i);
                }
            }
        }
        Some(o)
    }

    fn bury(&mut self, uid: &str) {
        if self.gone.insert(uid.to_string()) {
            self.gone_order.push_back(uid.to_string());
            if self.gone_order.len() > GONE {
                if let Some(u) = self.gone_order.pop_front() {
                    self.gone.remove(&u);
                }
            }
        }
    }

    fn put(&mut self, obj: K) -> Vec<Delta<K>> {
        if !obj.uid().is_empty() && self.gone.contains(obj.uid()) {
            return vec![];
        }
        let key = obj.key();
        let new = Arc::new(obj);
        match self.objects.get(&key).cloned() {
            None => {
                self.insert(new.clone());
                vec![Delta::Added(new)]
            }
            Some(old) => {
                let (a, b) = (version(old.md()), version(new.md()));
                if b != 0 && b <= a {
                    return vec![];
                }
                self.take(&key);
                self.insert(new.clone());
                if old.uid() == new.uid() {
                    vec![Delta::Updated(old, new)]
                } else {
                    self.bury(old.uid());
                    vec![Delta::Deleted(old), Delta::Added(new)]
                }
            }
        }
    }
}

type Listed<K> = Pin<Box<dyn Future<Output = kube::Result<ObjectList<K>>> + Send>>;
type Events<K> = Pin<Box<dyn futures::Stream<Item = kube::Result<WatchEvent<K>>> + Send>>;
type Watched<K> = Pin<Box<dyn Future<Output = kube::Result<Events<K>>> + Send>>;

/// Where an informer reads: whole objects or only their metadata.
pub trait Source<K: Clone>: Send + Sync + 'static {
    /// What is read, for the log.
    fn name(&self) -> String {
        std::any::type_name::<K>().into()
    }
    fn list(&self, p: ListParams) -> Listed<K>;
    fn watch(&self, p: WatchParams, from: String) -> Watched<K>;
}

impl<K: Object + DeserializeOwned> Source<K> for Api<K> {
    fn name(&self) -> String {
        format!("{self:?}")
    }

    fn list(&self, p: ListParams) -> Listed<K> {
        let api = self.clone();
        Box::pin(async move { Api::list(&api, &p).await })
    }

    fn watch(&self, p: WatchParams, from: String) -> Watched<K> {
        let api = self.clone();
        Box::pin(async move { Ok(Api::watch(&api, &p, &from).await?.boxed()) })
    }
}

/// Reads only the metadata of the objects.
pub struct MetadataOf<K>(pub Api<K>);

impl<K> Source<PartialObjectMeta<K>> for MetadataOf<K>
where
    K: Clone + DeserializeOwned + Debug + Send + Sync + 'static,
{
    fn name(&self) -> String {
        format!("{:?}", self.0)
    }

    fn list(&self, p: ListParams) -> Listed<PartialObjectMeta<K>> {
        let api = self.0.clone();
        Box::pin(async move { api.list_metadata(&p).await })
    }

    fn watch(&self, p: WatchParams, from: String) -> Watched<PartialObjectMeta<K>> {
        let api = self.0.clone();
        Box::pin(async move { Ok(api.watch_metadata(&p, &from).await?.boxed()) })
    }
}

/// Objects of one page of a list.
const PAGE: u32 = 500;
/// How long a page may take.
const LIST: Duration = Duration::from_secs(120);
/// How long the server is asked to keep a watch open, in seconds. When it has
/// not ended a little later, the connection leads nowhere any more.
const WATCH: u32 = 290;
const SILENT: Duration = Duration::from_secs(WATCH as u64 + 5);

/// Without rights nothing gets better by itself, so that is a warning.
fn tell(name: &str, what: &str, e: &kube::Error) {
    if matches!(super::code(e), Some(401 | 403)) {
        tracing::warn!(resource = %name, error = %e, "{what} was refused");
    } else {
        tracing::debug!(resource = %name, error = %e, "{what} failed");
    }
}

impl<K: Object> Store<K> {
    /// Keeps the store true until `stop`. A watch that ends is continued where
    /// it was; one whose place is no longer in the history starts with a new
    /// list.
    pub fn spawn(
        self: Arc<Self>,
        source: impl Source<K>,
        params: ListParams,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            tokio::select! {
                _ = stop.cancelled() => {}
                _ = self.follow(source, params) => {}
            }
        })
    }

    async fn follow(&self, source: impl Source<K>, params: ListParams) {
        let mut pause = Pause::default();
        loop {
            let from = match self.read_all(&source, &params).await {
                Ok(v) => v,
                Err(e) => {
                    tell(&source.name(), "the list", &e);
                    if super::is_not_found(&e) && !self.is_synced() {
                        // The server does not have this resource, or not yet.
                        // Nobody has to wait for it; it is asked for again.
                        self.synced.send_replace(true);
                    }
                    pause.wait().await;
                    continue;
                }
            };
            self.watch_from(&source, &params, from, &mut pause).await;
        }
    }

    async fn read_all(&self, source: &impl Source<K>, params: &ListParams) -> kube::Result<String> {
        let mut p = params.clone().limit(PAGE);
        let mut items = Vec::new();
        let mut at = String::new();
        loop {
            let page = tokio::time::timeout(LIST, source.list(p.clone()))
                .await
                .map_err(|e| kube::Error::Service(e.into()))??;
            items.extend(page.items);
            // All pages are one snapshot, the version of the first counts.
            if at.is_empty() {
                at = page.metadata.resource_version.unwrap_or_default();
            }
            match page.metadata.continue_.filter(|c| !c.is_empty()) {
                Some(c) => p = p.continue_token(&c),
                None => break,
            }
        }
        self.replace(items, at.parse().unwrap_or(0));
        Ok(at)
    }

    /// Follows the watch until a new list is needed.
    async fn watch_from(
        &self,
        source: &impl Source<K>,
        params: &ListParams,
        mut at: String,
        pause: &mut Pause,
    ) {
        let mut wp = WatchParams::default().timeout(WATCH);
        wp.label_selector = params.label_selector.clone();
        wp.field_selector = params.field_selector.clone();
        loop {
            let end = tokio::time::Instant::now() + SILENT;
            let asked = tokio::time::timeout_at(end, source.watch(wp.clone(), at.clone()));
            let asked = asked.await.map_err(|e| kube::Error::Service(e.into()));
            let mut stream = match asked.and_then(|r| r) {
                Ok(s) => s,
                Err(e) => {
                    tell(&source.name(), "the watch", &e);
                    pause.wait().await;
                    if super::code(&e).is_some_and(|c| c == 410 || c == 400 || c == 504) {
                        return;
                    }
                    continue;
                }
            };
            let mut quiet = true;
            loop {
                let ev = match tokio::time::timeout_at(end, stream.next()).await {
                    Ok(Some(ev)) => ev,
                    Ok(None) => break,
                    Err(_) => {
                        tracing::debug!(resource = %source.name(), "the watch is silent");
                        break;
                    }
                };
                let ev = match ev {
                    Ok(ev) => ev,
                    Err(e) => {
                        tracing::debug!(error = %e, "watch ended");
                        break;
                    }
                };
                quiet = false;
                pause.reset();
                let version = match &ev {
                    WatchEvent::Added(o) | WatchEvent::Modified(o) | WatchEvent::Deleted(o) => {
                        o.md().resource_version.clone()
                    }
                    WatchEvent::Bookmark(b) => Some(b.metadata.resource_version.clone()),
                    WatchEvent::Error(e) => {
                        tracing::debug!(error = %e.message, code = e.code, "watch refused");
                        if e.code != 410 {
                            pause.wait().await;
                        }
                        return;
                    }
                };
                if let Some(v) = version.filter(|v| !v.is_empty()) {
                    at = v;
                }
                match ev {
                    WatchEvent::Added(o) | WatchEvent::Modified(o) => self.apply(o),
                    WatchEvent::Deleted(o) => self.delete(o),
                    WatchEvent::Bookmark(_) | WatchEvent::Error(_) => {}
                }
            }
            if quiet {
                pause.wait().await;
            }
        }
    }
}

/// Pauses that grow to 30 seconds.
#[derive(Default)]
struct Pause(u32);

impl Pause {
    async fn wait(&mut self) {
        let ms = (100u64 << self.0.min(9)).min(30_000);
        self.0 += 1;
        let ms = ms / 2 + rand::random::<u64>() % (ms / 2 + 1);
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    fn reset(&mut self) {
        self.0 = 0;
    }
}
