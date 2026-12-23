// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The garbage collector: an object goes when none of its owners exists any
//! more (`pkg/controller/garbagecollector`).
//!
//! It watches the metadata of everything that can be deleted and keeps a graph
//! of who belongs to whom. The graph says where to look; before anything is
//! deleted or changed the server is asked about the object and its owners.

use super::common::{Error, Result};
use super::{Ctx, Work};
use cave_scheduler::client::informer::{Delta, MetadataOf, Object, Store};
use cave_scheduler::client::is_not_found;
use cave_scheduler::client::queue::WorkQueue;
use futures::FutureExt;
use futures::future::join_all;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{APIResourceList, ObjectMeta, OwnerReference};
use kube::api::{
    DeleteParams, DynamicObject, ListParams, PartialObjectMeta, Patch, PatchParams, Preconditions,
    PropagationPolicy,
};
use kube::core::ApiResource;
use kube::{Api, Client};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const FOREGROUND: &str = "foregroundDeletion";
const ORPHAN: &str = "orphan";

pub type Meta = PartialObjectMeta<DynamicObject>;

/// A resource of the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    pub api: ApiResource,
    pub namespaced: bool,
    pub verbs: Vec<String>,
}

impl Known {
    pub fn can(&self, verb: &str) -> bool {
        self.verbs.iter().any(|v| v == verb)
    }

    /// `plural.group`, or the plural alone in the core group.
    pub fn name(&self) -> String {
        if self.api.group.is_empty() {
            self.api.plural.clone()
        } else {
            format!("{}.{}", self.api.plural, self.api.group)
        }
    }

    pub fn client(&self, client: &Client, ns: &str) -> Api<DynamicObject> {
        if self.namespaced && !ns.is_empty() {
            Api::namespaced_with(client.clone(), ns, &self.api)
        } else {
            Api::all_with(client.clone(), &self.api)
        }
    }
}

struct Watched {
    known: Known,
    store: Arc<Store<Meta>>,
    stop: CancellationToken,
}

type OnChange = Arc<dyn Fn(&Known, &Delta<Meta>) + Send + Sync>;

/// The resources of the server and the metadata of their objects. The quota
/// and the namespaces use them too.
#[derive(Default)]
pub struct Resources {
    known: RwLock<Vec<Known>>,
    watched: RwLock<BTreeMap<String, Watched>>,
    handlers: Mutex<Vec<OnChange>>,
}

/// What the server offers, in the version it prefers, and whether every group
/// answered.
pub async fn discover(client: &Client) -> kube::Result<(Vec<Known>, bool)> {
    let mut out: BTreeMap<(String, String), Known> = BTreeMap::new();
    let mut complete = true;
    let mut add = |group: &str, version: &str, list: APIResourceList| {
        for r in list.resources.into_iter().filter(|r| !r.name.contains('/')) {
            let gv = if group.is_empty() {
                version.into()
            } else {
                format!("{group}/{version}")
            };
            out.entry((group.to_string(), r.name.clone()))
                .or_insert(Known {
                    api: ApiResource {
                        group: group.into(),
                        version: version.into(),
                        api_version: gv,
                        kind: r.kind,
                        plural: r.name,
                    },
                    namespaced: r.namespaced,
                    verbs: r.verbs,
                });
        }
    };
    add("", "v1", client.list_core_api_resources("v1").await?);
    for g in client.list_api_groups().await?.groups {
        let first = g.preferred_version.as_ref().map(|v| v.version.clone());
        let mut versions: Vec<String> = g.versions.iter().map(|v| v.version.clone()).collect();
        // The preferred one first; another one only for what that lacks.
        versions.sort_by_key(|v| Some(v) != first.as_ref());
        for v in versions {
            match client
                .list_api_group_resources(&format!("{}/{v}", g.name))
                .await
            {
                Ok(l) => add(&g.name, &v, l),
                Err(e) => {
                    tracing::debug!(group = %g.name, error = %e, "the group does not answer");
                    complete = false;
                }
            }
        }
    }
    Ok((out.into_values().collect(), complete))
}

impl Resources {
    pub fn on_change(&self, f: impl Fn(&Known, &Delta<Meta>) + Send + Sync + 'static) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(f));
    }

    pub fn of_kind(&self, api_version: &str, kind: &str) -> Option<Known> {
        let group = group_of(api_version);
        let k = self.known.read().unwrap_or_else(|e| e.into_inner());
        k.iter()
            .find(|k| k.api.group == group && k.api.kind == kind)
            .cloned()
    }

    /// The objects of a resource, by `plural.group`, once they are all known.
    pub fn store(&self, name: &str) -> Option<Arc<Store<Meta>>> {
        let w = self.watched.read().unwrap_or_else(|e| e.into_inner());
        w.get(name)
            .map(|w| w.store.clone())
            .filter(|s| s.is_synced())
    }

    /// Looks up what the server offers and follows it.
    async fn update(&self, client: &Client, stop: &CancellationToken) -> kube::Result<()> {
        let (known, complete) = discover(client).await?;
        let mut wanted: BTreeMap<String, Known> = BTreeMap::new();
        for k in &known {
            let follows = k.can("delete") && k.can("list") && k.can("watch");
            if follows && k.api.plural != "events" {
                wanted.insert(k.name(), k.clone());
            }
        }
        let handlers = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut w = self.watched.write().unwrap_or_else(|e| e.into_inner());
        if complete {
            *self.known.write().unwrap_or_else(|e| e.into_inner()) = known;
            w.retain(|name, w| {
                let stays = wanted.get(name) == Some(&w.known);
                if !stays {
                    w.stop.cancel();
                }
                stays
            });
        } else {
            let mut have = self.known.write().unwrap_or_else(|e| e.into_inner());
            let new: HashSet<String> = known.iter().map(|k| k.name()).collect();
            have.retain(|k| !new.contains(&k.name()));
            have.extend(known);
        }
        for (name, k) in wanted {
            if w.contains_key(&name) {
                continue;
            }
            let store: Arc<Store<Meta>> = Arc::default();
            for h in &handlers {
                let (h, k) = (h.clone(), k.clone());
                store.on_change(move |d| h(&k, d));
            }
            let stop = stop.child_token();
            let api: Api<DynamicObject> = Api::all_with(client.clone(), &k.api);
            store
                .clone()
                .spawn(MetadataOf(api), ListParams::default(), stop.clone());
            w.insert(
                name,
                Watched {
                    known: k,
                    store,
                    stop,
                },
            );
        }
        Ok(())
    }

    /// Waits until everything is known, but not for ever: one resource that
    /// does not answer must not hold up all others.
    async fn synced(&self, limit: Duration) {
        let stores: Vec<_> = {
            let w = self.watched.read().unwrap_or_else(|e| e.into_inner());
            w.values().map(|w| w.store.clone()).collect()
        };
        let all = join_all(stores.iter().map(|s| s.synced()));
        let _ = tokio::time::timeout(limit, all).await;
    }

    /// Nobody has said yet what there is.
    fn is_unknown(&self) -> bool {
        self.watched
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Objects whose resource is not known completely.
    fn is_complete(&self) -> bool {
        let w = self.watched.read().unwrap_or_else(|e| e.into_inner());
        w.values().all(|w| w.store.is_synced())
    }
}

/// An object in the graph.
#[derive(Clone, Debug)]
struct Item {
    known: Known,
    ns: String,
    name: String,
    owners: Vec<OwnerReference>,
    going: bool,
    /// It goes after what belongs to it.
    foreground: bool,
}

impl Item {
    /// Whether the reference of an object in `ns` means this one. The uid
    /// alone does not say so.
    fn is(&self, r: &OwnerReference, ns: &str) -> bool {
        self.name == r.name
            && self.known.api.kind == r.kind
            && self.known.api.group == group_of(&r.api_version)
            && (!self.known.namespaced || self.ns == ns)
    }

    fn identity(&self, uid: &str) -> Identity {
        Identity {
            ns: self.ns.clone(),
            group: self.known.api.group.clone(),
            kind: self.known.api.kind.clone(),
            name: self.name.clone(),
            uid: uid.into(),
        }
    }
}

#[derive(Default)]
struct Graph {
    items: HashMap<String, Item>,
    /// By the uid of the owner, whether it is known or not.
    children: HashMap<String, HashSet<String>>,
}

fn has_finalizer(m: &ObjectMeta, f: &str) -> bool {
    m.finalizers.iter().flatten().any(|x| x == f)
}

impl Graph {
    fn put(&mut self, uid: &str, item: Item) -> Option<Item> {
        let old = self.items.insert(uid.to_string(), item.clone());
        for o in old.iter().flat_map(|i| &i.owners) {
            if !item.owners.iter().any(|n| n.uid == o.uid) {
                self.unlink(&o.uid, uid);
            }
        }
        for o in &item.owners {
            self.children
                .entry(o.uid.clone())
                .or_default()
                .insert(uid.to_string());
        }
        old
    }

    fn unlink(&mut self, owner: &str, child: &str) {
        if let Some(c) = self.children.get_mut(owner) {
            c.remove(child);
            if c.is_empty() {
                self.children.remove(owner);
            }
        }
    }

    fn take(&mut self, uid: &str) -> Option<Item> {
        let old = self.items.remove(uid)?;
        for o in &old.owners {
            self.unlink(&o.uid, uid);
        }
        Some(old)
    }

    fn children(&self, uid: &str) -> Vec<String> {
        self.children
            .get(uid)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }
}

/// All that a reference says about an owner, and the namespace it was looked
/// for in. The same uid with another name or kind is another owner.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Identity {
    ns: String,
    group: String,
    kind: String,
    name: String,
    uid: String,
}

impl Identity {
    fn of(r: &OwnerReference, ns: &str) -> Self {
        Identity {
            ns: ns.into(),
            group: group_of(&r.api_version).into(),
            kind: r.kind.clone(),
            name: r.name.clone(),
            uid: r.uid.clone(),
        }
    }
}

fn group_of(api_version: &str) -> &str {
    api_version.split_once('/').map_or("", |(g, _)| g)
}

struct Collector {
    ctx: Arc<Ctx>,
    graph: Mutex<Graph>,
    /// Uids that may have to go, and uids whose children are to be let go.
    check: Arc<WorkQueue<String>>,
    orphan: Arc<WorkQueue<String>>,
    /// Owners the server does not have.
    absent: Mutex<HashSet<Identity>>,
}

/// Finds out what the server offers, now and again. The collector follows all
/// of it, the quotas and the disruption budgets ask for some.
pub fn start_discovery(ctx: &Arc<Ctx>) -> Work {
    let ctx = ctx.clone();
    async move {
        loop {
            let pause = match ctx.all.update(&ctx.client, &ctx.stop).await {
                Ok(()) => ctx.config.discovery_period,
                Err(e) => {
                    tracing::debug!(error = %e, "the server does not say what it offers");
                    Duration::from_secs(1)
                }
            };
            tokio::time::sleep(pause).await;
        }
    }
    .boxed()
}

pub fn start(ctx: &Arc<Ctx>) -> Work {
    let c = Arc::new(Collector {
        ctx: ctx.clone(),
        graph: Mutex::default(),
        check: Arc::default(),
        orphan: Arc::default(),
        absent: Mutex::default(),
    });
    let me = Arc::downgrade(&c);
    ctx.all.on_change(move |k, d| {
        if let Some(c) = me.upgrade() {
            c.see(k, d);
        }
    });
    async move {
        let ctx = c.ctx.clone();
        while ctx.all.is_unknown() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        ctx.all.synced(Duration::from_secs(30)).await;
        let (a, b) = (c.clone(), c.clone());
        let check = c
            .check
            .clone()
            .work("gc", 20, ctx.stop.clone(), move |uid| {
                let c = a.clone();
                async move { c.check(&uid).await }
            });
        let orphan = c
            .orphan
            .clone()
            .work("gc-orphan", 5, ctx.stop.clone(), move |uid| {
                let c = b.clone();
                async move { c.let_go(&uid).await }
            });
        tokio::join!(check, orphan);
    }
    .boxed()
}

impl Collector {
    fn graph(&self) -> std::sync::MutexGuard<'_, Graph> {
        self.graph.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn see(&self, known: &Known, d: &Delta<Meta>) {
        let o = d.object();
        let m = o.md();
        let uid = o.uid().to_string();
        let mut g = self.graph();
        if let Delta::Deleted(_) = d {
            let Some(old) = g.take(&uid) else { return };
            self.is_absent(old.identity(&uid));
            for child in g.children(&uid) {
                self.check.add(child);
            }
            for owner in &old.owners {
                if g.items.get(&owner.uid).is_some_and(|i| i.foreground) {
                    self.check.add(owner.uid.clone());
                }
            }
            return;
        }
        let going = m.deletion_timestamp.is_some();
        let item = Item {
            known: known.clone(),
            ns: m.namespace.clone().unwrap_or_default(),
            name: m.name.clone().unwrap_or_default(),
            owners: m.owner_references.clone().unwrap_or_default(),
            going,
            foreground: going && has_finalizer(m, FOREGROUND),
        };
        let old = g.put(&uid, item.clone());
        if going && has_finalizer(m, ORPHAN) {
            self.orphan.add(uid.clone());
        }
        if item.foreground && !old.as_ref().is_some_and(|o| o.foreground) {
            for child in g.children(&uid) {
                self.check.add(child);
            }
            self.check.add(uid.clone());
        }
        let before = old.map(|o| o.owners).unwrap_or_default();
        if before != item.owners {
            // An owner that is not known, or is on its way out, is a reason
            // to look; so is a reference that no longer holds an owner back.
            let of = |o: &OwnerReference| g.items.get(&o.uid).map(|i| i.foreground);
            let fits = |o: &OwnerReference| g.items.get(&o.uid).is_some_and(|i| i.is(o, &item.ns));
            if item.owners.iter().any(|o| of(o) != Some(false) || !fits(o)) {
                self.check.add(uid);
            }
            for o in before
                .iter()
                .chain(&item.owners)
                .filter(|o| of(o) == Some(true))
            {
                self.check.add(o.uid.clone());
            }
        }
    }

    fn is_absent(&self, who: Identity) {
        let mut a = self.absent.lock().unwrap_or_else(|e| e.into_inner());
        if a.len() > 50_000 {
            a.clear();
        }
        a.insert(who);
    }

    async fn live(&self, i: &Item, uid: &str) -> Result<Option<Meta>> {
        let api = i.known.client(&self.ctx.client, &i.ns);
        let o = api.get_metadata_opt(&i.name).await?;
        Ok(o.filter(|o| o.uid() == uid))
    }

    /// The object is gone although nobody said so; its children have to know.
    fn missing(&self, uid: &str) {
        let mut g = self.graph();
        if let Some(old) = g.take(uid) {
            self.is_absent(old.identity(uid));
        }
        for child in g.children(uid) {
            self.check.add(child);
        }
    }

    async fn check(&self, uid: &str) -> Result {
        let Some(item) = self.graph().items.get(uid).cloned() else {
            return Ok(());
        };
        if item.going && !item.foreground {
            return Ok(());
        }
        let Some(latest) = self.live(&item, uid).await? else {
            self.missing(uid);
            return Ok(());
        };
        if item.foreground {
            return self.finish_foreground(uid, &item, &latest).await;
        }
        let refs = latest.metadata.owner_references.clone().unwrap_or_default();
        if refs.is_empty() {
            return Ok(());
        }
        let (mut solid, mut gone, mut waiting) = (0, Vec::new(), Vec::new());
        let mut unseen = false;
        for r in &refs {
            match self.owner(&item, r).await? {
                Owner::There => {
                    solid += 1;
                    unseen |= !self.graph().items.contains_key(&r.uid);
                }
                Owner::Gone => gone.push(r),
                Owner::Waits => waiting.push(r),
                Owner::Impossible => return Ok(()),
            }
        }
        if solid > 0 {
            if !(gone.is_empty() && waiting.is_empty()) {
                let left: Vec<_> = refs
                    .iter()
                    .filter(|r| !gone.contains(r) && !waiting.contains(r))
                    .collect();
                self.patch(&item, &latest, json!({"ownerReferences": left}))
                    .await?;
            }
            if unseen {
                // Nobody will tell when that owner goes.
                self.check
                    .add_after(uid.to_string(), Duration::from_secs(60));
            }
            return Ok(());
        }
        let children = self.graph().children(uid);
        let policy = if !waiting.is_empty() && !children.is_empty() {
            // In a circle nobody would ever be the last one.
            let circle = {
                let g = self.graph();
                children
                    .iter()
                    .any(|c| g.items.get(c).is_some_and(|i| i.foreground))
            };
            let mut latest = latest.clone();
            if circle {
                let mut refs = refs.clone();
                refs.iter_mut()
                    .for_each(|r| r.block_owner_deletion = Some(false));
                latest = self
                    .patch(&item, &latest, json!({"ownerReferences": refs}))
                    .await?;
            }
            return self
                .delete(uid, &item, &latest, PropagationPolicy::Foreground)
                .await;
        } else if has_finalizer(&latest.metadata, ORPHAN) {
            PropagationPolicy::Orphan
        } else if has_finalizer(&latest.metadata, FOREGROUND) {
            PropagationPolicy::Foreground
        } else {
            PropagationPolicy::Background
        };
        self.delete(uid, &item, &latest, policy).await
    }

    async fn delete(&self, uid: &str, i: &Item, latest: &Meta, p: PropagationPolicy) -> Result {
        let dp = DeleteParams {
            propagation_policy: Some(p),
            preconditions: Some(Preconditions {
                uid: Some(uid.to_string()),
                resource_version: latest.metadata.resource_version.clone(),
            }),
            ..Default::default()
        };
        match i
            .known
            .client(&self.ctx.client, &i.ns)
            .delete(&i.name, &dp)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if is_not_found(&e) => {
                self.missing(uid);
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// A change of the metadata that fails when somebody else was faster.
    async fn patch(&self, i: &Item, latest: &Meta, mut meta: serde_json::Value) -> Result<Meta> {
        meta["uid"] = json!(latest.metadata.uid);
        meta["resourceVersion"] = json!(latest.metadata.resource_version);
        let api = i.known.client(&self.ctx.client, &i.ns);
        let p = Patch::Merge(json!({"metadata": meta}));
        let o = api
            .patch_metadata(&i.name, &PatchParams::default(), &p)
            .await?;
        Ok(o)
    }

    async fn drop_finalizer(&self, i: &Item, uid: &str, f: &str) -> Result {
        let Some(latest) = self.live(i, uid).await? else {
            return Ok(());
        };
        let left: Vec<_> = latest
            .metadata
            .finalizers
            .iter()
            .flatten()
            .filter(|x| *x != f)
            .cloned()
            .collect();
        if latest.metadata.finalizers.iter().flatten().count() == left.len() {
            return Ok(());
        }
        match self.patch(i, &latest, json!({"finalizers": left})).await {
            Err(e) if e.kube().is_some_and(is_not_found) => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// The owner goes as soon as nothing that holds it back is left.
    async fn finish_foreground(&self, uid: &str, i: &Item, latest: &Meta) -> Result {
        if !has_finalizer(&latest.metadata, FOREGROUND) {
            return Ok(());
        }
        let blocking: Vec<(String, bool)> = {
            let g = self.graph();
            let of = |c: &String| {
                let i = g.items.get(c)?;
                let holds =
                    |r: &OwnerReference| r.uid == uid && r.block_owner_deletion == Some(true);
                i.owners
                    .iter()
                    .any(holds)
                    .then(|| (c.clone(), i.foreground))
            };
            g.children(uid).iter().filter_map(of).collect()
        };
        if blocking.is_empty() {
            if !self.ctx.all.is_complete() {
                return Err(Error::Other("not every resource is known yet".into()));
            }
            return self.drop_finalizer(i, uid, FOREGROUND).await;
        }
        for (child, _) in blocking.into_iter().filter(|(_, going)| !going) {
            self.check.add(child);
        }
        Ok(())
    }

    /// Takes the owner out of its children, and then lets it go.
    async fn let_go(&self, uid: &str) -> Result {
        let (item, children) = {
            let g = self.graph();
            let Some(i) = g.items.get(uid).cloned() else {
                return Ok(());
            };
            let children: Vec<(String, Item)> = g
                .children(uid)
                .into_iter()
                .filter_map(|c| g.items.get(&c).cloned().map(|i| (c, i)))
                .collect();
            (i, children)
        };
        if !self.ctx.all.is_complete() {
            return Err(Error::Other("not every resource is known yet".into()));
        }
        let each = children.iter().map(|(cuid, c)| async move {
            let Some(latest) = self.live(c, cuid).await? else {
                return Ok(());
            };
            let refs = latest.metadata.owner_references.clone().unwrap_or_default();
            let left: Vec<_> = refs.iter().filter(|r| r.uid != uid).collect();
            if left.len() == refs.len() {
                return Ok(());
            }
            match self
                .patch(c, &latest, json!({"ownerReferences": left}))
                .await
            {
                Err(e) if e.kube().is_some_and(is_not_found) => Ok(()),
                r => r.map(|_| ()),
            }
        });
        super::common::all_of(each).await?;
        self.drop_finalizer(&item, uid, ORPHAN).await
    }

    async fn owner(&self, item: &Item, r: &OwnerReference) -> Result<Owner> {
        for ns in [item.ns.as_str(), ""] {
            let a = self.absent.lock().unwrap_or_else(|e| e.into_inner());
            if a.contains(&Identity::of(r, ns)) {
                return Ok(Owner::Gone);
            }
        }
        let Some(k) = self.ctx.all.of_kind(&r.api_version, &r.kind) else {
            return Err(Error::Other(format!(
                "nothing is known about {} {}",
                r.api_version, r.kind
            )));
        };
        if k.namespaced && item.ns.is_empty() {
            return Ok(Owner::Impossible);
        }
        let ns = if k.namespaced { item.ns.as_str() } else { "" };
        let live = k
            .client(&self.ctx.client, ns)
            .get_metadata_opt(&r.name)
            .await?;
        Ok(match live.filter(|o| o.uid() == r.uid) {
            None => {
                self.is_absent(Identity::of(r, ns));
                Owner::Gone
            }
            Some(o)
                if o.metadata.deletion_timestamp.is_some()
                    && has_finalizer(&o.metadata, FOREGROUND) =>
            {
                Owner::Waits
            }
            Some(_) => Owner::There,
        })
    }
}

enum Owner {
    There,
    Gone,
    /// It is going and waits for its children.
    Waits,
    /// An object without a namespace cannot belong to one in a namespace.
    Impossible,
}
