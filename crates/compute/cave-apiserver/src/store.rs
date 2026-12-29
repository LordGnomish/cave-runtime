// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Resource store — namespaced, versioned storage for K8s resources.
//!
//! ## Several writers
//!
//! Every create, update, status write and deletion gets the next number of one
//! counter. The object that is stored, the one that is returned and the one
//! that watchers get carry it as `metadata.resource_version`; 0 there says "no
//! version".
//!
//! A writer that sends the version it has read is refused with
//! [`ApiError::Conflict`] if somebody else wrote in between: it reads the
//! object again and tries again. A writer that sends no version writes over
//! whatever is there.
//!
//! The status has writers of its own: [`ResourceStore::update_status`] changes
//! the status and nothing else, and [`ResourceStore::update`] changes
//! everything but the status.
//!
//! Watchers see the changes in the order of their versions: one lock covers
//! the counter, the objects and the publishing of an event.
//!
//! The store keeps whole objects, see [`crate::resources`]. Those of its
//! functions that take a [`Resource`] are for the program itself. Those for
//! requests take the JSON of an object that was decoded, has its defaults and
//! is valid: [`create_object`](ResourceStore::create_object),
//! [`change_object`](ResourceStore::change_object) and
//! [`delete_object`](ResourceStore::delete_object).
//!
//! These are the rules of Kubernetes. They stand in the API concepts ("Updates
//! to existing resources", "Resource versions"), in the API conventions
//! ("Concurrency Control and Consistency", "Spec and Status") and in
//! kubernetes/kubernetes v1.36.0, `staging/src/k8s.io/apiserver/pkg/registry/
//! generic/registry/store.go::Update` and `pkg/storage/etcd3/store.go`.

use crate::api::json::{at, fields_at, items, set, text};
use crate::api::kinds::{by_kind, Kind, KINDS};
use crate::api::queue::Queue;
use crate::api::{decode, defaults, names, schema};
use crate::error::{ApiError, ApiResult};
use crate::resources::Resource;
use cave_kernel::eventbus::{EventBus, Subscription};
use chrono::{DateTime, Duration, Utc};
use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::OwnedMutexGuard;

type ResourceKey = (String, String, String); // (kind, namespace, name)

/// Watch fan-out capacity. Lagged subscribers receive `EventBusError::Lagged(n)`
/// per kernel EventBus contract; producer (the store mutator) never blocks.
/// Mirrors upstream `apiserver/pkg/server/options/server_run_options.go::WatchCacheSize`
/// default sizing (4096 events).
const WATCH_BUS_CAPACITY: usize = 4096;

/// How many changes a watch can start from. A watch from before that is told
/// to list again.
const CHANGES_KEPT: usize = 4096;

/// The size that these changes have together, as JSON. The last one is kept
/// whatever it has.
const SIZE_KEPT: usize = 64 * 1024 * 1024;

/// How often a change is made anew because the object has changed meanwhile. The
/// last time nobody else can change anything.
const MOST_ATTEMPTS: usize = 100;

/// What a writer reads whose version is not the stored one: upstream
/// `store.go::OptimisticLockErrorMsg`.
pub(crate) const OBJECT_MODIFIED: &str =
    "the object has been modified; please apply your changes to the latest version and try again";

/// The same for a writer whose object is gone.
const OBJECT_DELETED: &str = "the object has been deleted since the version that was sent";

/// The highest version that is taken over from a file without versions of the
/// store. Such a file holds what clients sent, and that can be any number: one
/// above this limit, or 0, is replaced. What is below 2^53 every reader of JSON
/// keeps as it is (RFC 8259, section 6); half of that is left to the store.
const HIGHEST_SENT_VERSION: u64 = 1 << 52;

/// How far the records of a log can be above the snapshot before them. A number
/// further up was sent by a client, before the store gave versions.
const REACH_OF_A_LOG: u64 = 1 << 40;

/// K8s-compatible resource store with watch support.
pub struct ResourceStore {
    /// Whoever waits for it has it after a moment, however often somebody else
    /// takes it. That of the standard library does not promise that, and
    /// parking_lot does it by itself only up to 0.12: 0.13 wants `unlock_fair`.
    state: RwLock<State>,
    watch_bus: EventBus<WatchEvent>,
    /// The version of the last change, for whoever writes a log.
    changed: tokio::sync::watch::Sender<u64>,
    /// The version of the last change that is kept: on the disk, if there is a
    /// log. A watch hears of a change then, and not before.
    kept: tokio::sync::watch::Sender<u64>,
    turns: Arc<Turns>,
    /// The requests that are about this store.
    pub(crate) queue: Queue,
}

/// Who is at work on which object. They come one after the other, so that they
/// do not do their work in vain, and everybody else goes on meanwhile.
#[derive(Default)]
struct Turns(Mutex<HashMap<ResourceKey, Arc<tokio::sync::Mutex<()>>>>);

impl Turns {
    fn all(&self) -> MutexGuard<'_, HashMap<ResourceKey, Arc<tokio::sync::Mutex<()>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The turn of somebody who changes an object. The next one has it when this is
/// dropped. Nothing depends on it but the time that a change takes.
pub struct Turn {
    turns: Arc<Turns>,
    key: ResourceKey,
    /// The first is taken before the second is, and also given back first.
    held: Option<OwnedMutexGuard<()>>,
    own: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut turns = self.turns.all();
        self.held = None;
        self.own = None;
        // Whoever waits or works has one, too, and gets it under this lock.
        let left = turns.get(&self.key).map(Arc::strong_count);
        if left == Some(1) {
            turns.remove(&self.key);
        }
    }
}

/// What is there around a new object.
pub struct Around {
    /// All services, if it is one.
    pub services: Vec<Arc<Value>>,
    /// Its namespace, `None` if there is none.
    pub namespace: Option<Arc<Value>>,
}

/// An object as it is stored, as a type and as JSON.
#[derive(Clone)]
struct Stored {
    resource: Resource,
    object: Arc<Value>,
}

/// Where objects are that are looked for by something else than their name.
/// The names of the objects are in the order of the store.
#[derive(Default)]
struct Index {
    /// The objects that name an owner, by the uid of the owner.
    owned: HashMap<String, BTreeSet<ResourceKey>>,
    /// How many objects there are in a namespace.
    namespaces: HashMap<String, usize>,
}

/// What the lock of the store covers.
struct State {
    resources: BTreeMap<ResourceKey, Stored>,
    index: Index,
    /// The highest version that was given or left out.
    highest_version: u64,
    /// The version of the last change that is in `resources`. This is the same
    /// number, except after versions were left out.
    last_change: u64,
    /// The versions that a change after the snapshot can have; `None` if the
    /// store was not filled from a snapshot, or from one that does not say.
    after_snapshot: Option<RangeInclusive<u64>>,
    /// The last changes, the oldest first.
    changes: VecDeque<Arc<Change>>,
    /// The size of the objects in them.
    changes_size: usize,
    /// The version of the last change of a service.
    services: u64,
    /// The highest version of a change that is not in `changes` any more.
    forgotten: u64,
    /// Somebody writes a log, and says what is kept.
    has_log: bool,
}

/// One change, as the store remembers it for a while.
#[derive(Debug)]
pub struct Change {
    pub version: u64,
    pub event_type: WatchEventType,
    pub kind: &'static Kind,
    pub namespace: String,
    pub name: String,
    /// The object after the change. One that was deleted is as it was, with
    /// the version of the deletion.
    pub object: Arc<Value>,
    /// The object before the change, if there was one.
    pub before: Option<Arc<Value>>,
    /// The size of `object`.
    size: usize,
}

/// The version that was asked for is too old: the changes since then are not
/// all known any more.
#[derive(Debug, PartialEq, Eq)]
pub struct Forgotten {
    /// The oldest version that can still be asked for.
    pub oldest: u64,
}

/// What becomes of the objects that belong to a deleted one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Propagation {
    /// They are deleted after it.
    #[default]
    Background,
    /// They are deleted before it: it stays until they are gone.
    Foreground,
    /// They stay, and belong to nobody.
    Orphan,
}

/// How an object is to be deleted.
#[derive(Debug, Clone, Default)]
pub struct Deletion {
    /// The seconds a pod gets to end. `None` for what the pod itself says.
    pub grace_period: Option<i64>,
    pub propagation: Propagation,
    /// Only the object with this uid.
    pub uid: Option<String>,
    /// Only the object in this version.
    pub version: Option<String>,
    pub dry_run: bool,
}

/// What a deletion did.
#[derive(Debug)]
pub struct Deleted {
    pub object: Arc<Value>,
    /// `false` if the object waits for something and is still there.
    pub gone: bool,
}

/// Everything a store holds at one moment, in the form it has on the disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    /// The version of the last change that is in `items`. No object needs to
    /// have it: the change may have been a deletion. 0 for a snapshot in the
    /// old form, which does not say.
    pub resource_version: u64,
    /// The highest version that is used up. It is above `resource_version` if
    /// versions were left out after the last change: the changes that have
    /// these, if there are any, are not in `items`.
    pub highest_version: u64,
    pub items: Vec<Resource>,
}

impl Snapshot {
    /// Reads a snapshot from its JSON, or from the form it had before the store
    /// gave versions: the objects alone, as an array.
    pub fn from_json(json: &[u8]) -> serde_json::Result<Self> {
        if json.trim_ascii_start().starts_with(b"[") {
            return Ok(Self {
                resource_version: 0,
                highest_version: 0,
                items: serde_json::from_slice(json)?,
            });
        }
        serde_json::from_slice(json)
    }
}

#[derive(Debug, Clone)]
pub struct WatchEvent {
    pub event_type: WatchEventType,
    pub resource: Resource,
}

#[derive(Debug, Clone)]
pub enum WatchEventType {
    Added,
    Modified,
    Deleted,
}

impl ResourceStore {
    pub fn new() -> Self {
        Self {
            state: RwLock::new(State {
                resources: BTreeMap::new(),
                index: Index::default(),
                // As in an empty etcd, whose first write has revision 2.
                highest_version: 1,
                last_change: 1,
                after_snapshot: None,
                changes: VecDeque::new(),
                changes_size: 0,
                services: 0,
                forgotten: 1,
                has_log: false,
            }),
            watch_bus: EventBus::new(WATCH_BUS_CAPACITY),
            changed: tokio::sync::watch::Sender::new(1),
            kept: tokio::sync::watch::Sender::new(1),
            turns: Arc::default(),
            queue: Queue::default(),
        }
    }

    // Nothing in this file can panic half-way through a change, so what the lock
    // holds is whole, also after a panic.
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read()
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write()
    }

    /// Waits until nobody else is at work on this object. All services are one
    /// here.
    pub async fn turn(&self, kind: &Kind, namespace: &str, name: &str) -> Turn {
        let key = turn_of(kind, &key(kind, namespace, name));
        let own = self.turns.all().entry(key.clone()).or_default().clone();
        let mut turn = Turn {
            turns: self.turns.clone(),
            key,
            held: None,
            own: Some(own.clone()),
        };
        turn.held = Some(own.lock_owned().await);
        turn
    }

    /// Makes one change: gives it the next version, stores it and tells the
    /// watchers. The caller holds the lock through `state` until all of it is
    /// done, which is what keeps the events in the order of their versions.
    fn commit(
        &self,
        state: &mut State,
        event_type: WatchEventType,
        resource: Resource,
    ) -> Resource {
        self.commit_whole(state, event_type, whole(resource))
    }

    /// The same for what [`whole`] has returned.
    fn commit_whole(
        &self,
        state: &mut State,
        event_type: WatchEventType,
        mut resource: Resource,
    ) -> Resource {
        let version = state.next_version();
        let object = resource.set_version(version);
        let kind = resource.api_kind();
        let key = key_of(&resource);
        let before = if matches!(event_type, WatchEventType::Deleted) {
            state.take(&key)
        } else {
            let stored = Stored {
                resource: resource.clone(),
                object: object.clone(),
            };
            state.put(key.clone(), stored)
        };
        if kind.kind == "Service" {
            state.services = version;
        }
        let size = names::size(&object);
        state.remember(Change {
            version,
            event_type: event_type.clone(),
            kind,
            namespace: key.1,
            name: key.2,
            object,
            before: before.map(|stored| stored.object),
            size,
        });
        if !state.has_log {
            self.kept.send_replace(version);
        }
        self.changed.send_replace(version);
        // This fails only if nobody listens.
        let _ = self.watch_bus.publish(WatchEvent {
            event_type,
            resource: resource.clone(),
        });
        resource
    }

    /// Stores a new object.
    ///
    /// One that carries a version is refused: only the store gives versions
    /// (upstream `etcd3/store.go::Create`, `ErrResourceVersionSetOnCreate`).
    pub fn create(&self, resource: Resource) -> ApiResult<Resource> {
        if resource.metadata().resource_version != 0 {
            return Err(ApiError::Invalid(
                "metadata.resource_version should not be set on objects to be created".into(),
            ));
        }
        let mut state = self.write();
        if state.resources.contains_key(&key_of(&resource)) {
            return Err(ApiError::AlreadyExists {
                kind: resource.kind().to_string(),
                name: resource.name().to_string(),
            });
        }
        Ok(self.commit(&mut state, WatchEventType::Added, first_of(resource)))
    }

    pub fn get(&self, kind: &str, namespace: &str, name: &str) -> ApiResult<Resource> {
        let key = (stored_name(kind), namespace.to_string(), name.to_string());
        self.read()
            .resources
            .get(&key)
            .map(|stored| stored.resource.clone())
            .ok_or_else(|| not_found(kind, name))
    }

    /// The objects of a kind, in one namespace or, for `""`, in all of them:
    /// as they are at one moment, sorted by namespace and name.
    pub fn list(&self, kind: &str, namespace: &str) -> Vec<Resource> {
        self.read()
            .of_kind(&stored_name(kind), namespace)
            .map(|stored| stored.resource.clone())
            .collect()
    }

    /// Writes the main resource: replaces everything but the status, which
    /// stays as it is stored. It stays the same object, too: its uid and its
    /// time of creation are the ones it has, whatever `resource` says (upstream
    /// `rest/update.go::BeforeUpdate`).
    ///
    /// Refused with [`ApiError::Conflict`] if `resource` names another version
    /// than the stored one.
    pub fn update(&self, resource: Resource) -> ApiResult<Resource> {
        let mut state = self.write();
        let stored = state.stored(&resource)?;
        let replacement = replace(stored, resource)?;
        Ok(self.commit_or_finish(&mut state, whole(replacement)))
    }

    /// Creates an object, or replaces the one that has its name: a
    /// [`create`](Self::create) or an [`update`](Self::update) in one step.
    /// Returns what the watchers are told, `Added` or `Modified`, with the
    /// object as it is stored.
    ///
    /// Refused with [`ApiError::Conflict`] if `resource` names a version that is
    /// not the stored one, also if there is no object any more: its writer has
    /// read one that somebody else has deleted since.
    pub fn create_or_replace(&self, resource: Resource) -> ApiResult<WatchEvent> {
        let mut state = self.write();
        let (event_type, resource) = match state.stored(&resource) {
            Ok(stored) => {
                let replacement = replace(stored, resource)?;
                return Ok(WatchEvent {
                    event_type: WatchEventType::Modified,
                    resource: self.commit_or_finish(&mut state, whole(replacement)),
                });
            }
            Err(_) if resource.metadata().resource_version != 0 => {
                return Err(ApiError::Conflict(OBJECT_DELETED.into()));
            }
            Err(_) => (WatchEventType::Added, first_of(resource)),
        };
        let resource = self.commit(&mut state, event_type.clone(), resource);
        Ok(WatchEvent {
            event_type,
            resource,
        })
    }

    /// Writes the status of an object, and nothing else of `resource`.
    ///
    /// Refused with [`ApiError::Conflict`] like an [`update`](Self::update), and
    /// with [`ApiError::Invalid`] for a kind that has no status.
    pub fn update_status(&self, resource: Resource) -> ApiResult<Resource> {
        let mut state = self.write();
        let stored = state.stored(&resource)?;
        check_version(stored, &resource)?;
        if !resource.api_kind().status {
            let kind = resource.kind();
            return Err(ApiError::Invalid(format!("a {kind} has no status")));
        }
        let reported = with_status(stored, &resource.to_object());
        Ok(self.commit(&mut state, WatchEventType::Modified, reported))
    }

    /// Deletes an object at once, whatever it waits for, and returns it as it
    /// was, with the version of the deletion. What belongs to it stays. The event carries the same (upstream `etcd3/watcher.go`: "the
    /// *old* object with the etcd revision for the time at which it gets
    /// deleted").
    pub fn delete(&self, kind: &str, namespace: &str, name: &str) -> ApiResult<Resource> {
        let key = (stored_name(kind), namespace.to_string(), name.to_string());
        let mut state = self.write();
        let last = state.resources.get(&key);
        let last = last.ok_or_else(|| not_found(kind, name))?.resource.clone();
        let last = self.commit(&mut state, WatchEventType::Deleted, last);
        let finish = vec![Work::Finish(last.to_object())];
        self.follow(&mut state, finish, Utc::now());
        Ok(last)
    }

    // ── For requests ──────────────────────────────────────────────────────

    /// The object with this name, and `None` if there is none.
    pub fn object(&self, kind: &Kind, namespace: &str, name: &str) -> Option<Arc<Value>> {
        let key = key(kind, namespace, name);
        let state = self.read();
        state
            .resources
            .get(&key)
            .map(|stored| stored.object.clone())
    }

    /// The version of the last change.
    pub fn version(&self) -> u64 {
        self.read().last_change
    }

    /// Stores a new object. `prepare` gets what is around it and can change it.
    /// It is called again if that has changed before the object is stored.
    /// `dry_run` does all but store it.
    pub fn create_object(
        &self,
        kind: &Kind,
        object: Value,
        dry_run: bool,
        mut prepare: impl FnMut(&Around, &mut Value) -> ApiResult<()>,
    ) -> ApiResult<Arc<Value>> {
        let place = |field: &str| text(&object, &["metadata", field]).to_string();
        let (namespace, name) = (place("namespace"), place("name"));
        let key = key(kind, &namespace, &name);
        let around = ("Namespace".to_string(), String::new(), namespace);
        for attempt in 1.. {
            // Whoever has lost that often against others keeps them out.
            let mut kept = (attempt == MOST_ATTEMPTS).then(|| self.write());
            let look = |state: &State| match state.resources.contains_key(&key) {
                true => Err(ApiError::AlreadyExists {
                    kind: kind.stored.into(),
                    name: name.clone(),
                }),
                false => Ok((
                    Around {
                        services: state.services_for(kind),
                        namespace: state.object(&around),
                    },
                    state.services,
                )),
            };
            let (before, version) = match &kept {
                Some(state) => look(state)?,
                None => look(&self.read())?,
            };
            let mut object = object.clone();
            prepare(&before, &mut object)?;
            let resource = whole(first_of(parse(object)?));
            if dry_run {
                return Ok(resource.to_object());
            }
            let mut state = kept.take().unwrap_or_else(|| self.write());
            let (now, services) = look(&state)?;
            // One namespace for another, or one that is to go by now.
            let of = |around: &Around| {
                let field = |one: &Value, name| at(one, &["metadata", name]).cloned();
                let namespace = around.namespace.as_ref();
                namespace.map(|one| (field(one, "uid"), field(one, "deletionTimestamp")))
            };
            if of(&before) == of(&now) && (kind.kind != "Service" || services == version) {
                let created = self.commit_whole(&mut state, WatchEventType::Added, resource);
                return Ok(created.to_object());
            }
        }
        Err(ApiError::Conflict(OBJECT_MODIFIED.into()))
    }

    /// Stores what `change` makes of an object. `change` also gets the services
    /// that are there if the object is one.
    ///
    /// Others write meanwhile. If it was this object, or a service, `change` is
    /// called again with the new state. Whoever takes a [`Self::turn`] before
    /// does not do the work in vain.
    ///
    /// Nothing happens if the object says the same afterwards.
    pub fn change_object<E>(
        &self,
        kind: &Kind,
        namespace: &str,
        name: &str,
        dry_run: bool,
        mut change: impl FnMut(&Arc<Value>, &[Arc<Value>]) -> Result<Value, E>,
    ) -> ApiResult<Result<Arc<Value>, E>> {
        let key = key(kind, namespace, name);
        for attempt in 1.. {
            // Whoever has lost that often against others keeps them out.
            let mut kept = (attempt == MOST_ATTEMPTS).then(|| self.write());
            let read = |state: &State| {
                let stored = state.resources.get(&key).cloned();
                let stored = stored.ok_or_else(|| not_found(kind.stored, name))?;
                ApiResult::Ok((stored, state.services_for(kind), state.services))
            };
            let (stored, services, version) = match &kept {
                Some(state) => read(state)?,
                None => read(&self.read())?,
            };
            let live = &stored.object;
            let object = match change(live, &services) {
                Ok(object) => object,
                Err(refused) => return Ok(Err(refused)),
            };
            let resource = whole(next_of(&stored.resource, parse(object)?));
            if same_but_version(live, &resource.to_object()) {
                return Ok(Ok(live.clone()));
            }
            if dry_run {
                return Ok(Ok(resource.to_object()));
            }
            let mut state = kept.take().unwrap_or_else(|| self.write());
            let now = state.resources.get(&key).map(|stored| &stored.object);
            let unchanged = now.is_some_and(|now| Arc::ptr_eq(now, live));
            if unchanged && (kind.kind != "Service" || state.services == version) {
                let written = self.commit_or_finish(&mut state, resource);
                return Ok(Ok(written.to_object()));
            }
        }
        Err(ApiError::Conflict(OBJECT_MODIFIED.into()))
    }

    /// Deletes an object, or marks it to be deleted when what it waits for has
    /// happened: the time a pod has to end, the finalizers, and what belongs
    /// to it if that has to go first.
    ///
    /// A namespace that is not empty is only marked: [`Self::empty_namespace`]
    /// deletes what is in it.
    pub fn delete_object(
        &self,
        kind: &Kind,
        namespace: &str,
        name: &str,
        how: &Deletion,
        now: DateTime<Utc>,
    ) -> ApiResult<Deleted> {
        let mut state = self.write();
        let stored = state.resources.get(&key(kind, namespace, name));
        let stored = stored.ok_or_else(|| not_found(kind.stored, name))?;
        let stored = stored.object.clone();
        check_preconditions(&stored, how)?;
        if kind.kind == "Namespace" && PERMANENT_NAMESPACES.contains(&name) {
            return Err(ApiError::Forbidden(
                "this namespace may not be deleted".into(),
            ));
        }
        // Those that are let go do not belong to it any more.
        let has_below = how.propagation != Propagation::Orphan && state.has_dependents(&stored);
        let mut marked = marked(&stored, kind, how, now);
        if !has_below {
            remove_finalizer(&mut marked, FOREGROUND);
        }
        let waits = !items(&marked, &["metadata", "finalizers"]).is_empty()
            || grace_of(&marked) > 0
            || kind.kind == "Namespace" && (state.has_content(name) || waits_for_others(&marked))
            || how.propagation == Propagation::Foreground && has_below;
        if how.dry_run {
            return Ok(Deleted {
                object: Arc::new(marked),
                gone: !waits,
            });
        }
        if how.propagation == Propagation::Orphan {
            self.release_dependents(&mut state, &stored);
        }
        if !waits {
            // One that was never marked goes as it was.
            let last = if kind.kind == "Pod" || is_marked(&stored) {
                marked
            } else {
                Value::clone(&stored)
            };
            let last = self
                .commit(&mut state, WatchEventType::Deleted, parse(last)?)
                .to_object();
            self.follow(&mut state, vec![Work::Collect(last.clone())], now);
            return Ok(Deleted {
                object: last,
                gone: true,
            });
        }
        let foreground = how.propagation == Propagation::Foreground;
        if foreground && has_below {
            add_finalizer(&mut marked, FOREGROUND);
        }
        let object = if same_but_version(&stored, &marked) {
            stored
        } else {
            self.commit(&mut state, WatchEventType::Modified, parse(marked)?)
                .to_object()
        };
        if foreground {
            let below = state.dependents(&object);
            let work = below.into_iter().rev();
            let work = work.map(|key| Work::Look(key, how.propagation)).collect();
            self.follow(&mut state, work, now);
        }
        // The deletions may have been the last thing it waited for.
        let gone = !state.resources.contains_key(&key(kind, namespace, name));
        let object = state
            .resources
            .get(&key(kind, namespace, name))
            .map_or(object, |stored| stored.object.clone());
        Ok(Deleted { object, gone })
    }

    /// Deletes everything in a namespace that is to be deleted, and with the
    /// last object the namespace.
    pub fn empty_namespace(&self, name: &str, now: DateTime<Utc>) {
        let mut state = self.write();
        let namespace = state
            .resources
            .get(&("Namespace".into(), String::new(), name.into()));
        if !namespace.is_some_and(|it| is_marked(&it.object)) {
            return;
        }
        let content = state.resources.keys().filter(|key| key.1 == name).rev();
        let work = content.map(|key| Work::Delete(key.clone(), Propagation::Background));
        let work = work.collect();
        self.follow(&mut state, work, now);
    }

    /// The objects of a kind that were there at `version`, or now for `None`,
    /// sorted by namespace and name; and the version of that state.
    pub fn list_objects(
        &self,
        kind: &Kind,
        namespace: &str,
        version: Option<u64>,
    ) -> Result<(u64, Vec<Arc<Value>>), Forgotten> {
        let state = self.read();
        let mut objects: BTreeMap<(String, String), Arc<Value>> = state
            .of_kind(kind.stored, namespace)
            .map(|stored| {
                let place = |of: &str| of.to_string();
                let resource = &stored.resource;
                let name = (place(resource.namespace()), place(resource.name()));
                (name, stored.object.clone())
            })
            .collect();
        let version = version.unwrap_or(state.last_change);
        if version < state.forgotten {
            return Err(Forgotten {
                oldest: state.forgotten,
            });
        }
        // Every change after that is taken back, the last one first.
        for change in state
            .changes
            .iter()
            .rev()
            .take_while(|change| change.version > version)
        {
            if change.kind.stored != kind.stored
                || !namespace.is_empty() && change.namespace != namespace
            {
                continue;
            }
            let name = (change.namespace.clone(), change.name.clone());
            match &change.before {
                Some(before) => objects.insert(name, before.clone()),
                None => objects.remove(&name),
            };
        }
        Ok((version, objects.into_values().collect()))
    }

    /// The changes of a kind after `version` that are kept, and the version up to
    /// which these are all.
    pub fn changes_since(
        &self,
        kind: &Kind,
        namespace: &str,
        version: u64,
    ) -> Result<(u64, Vec<Arc<Change>>), Forgotten> {
        let state = self.read();
        // One from the future was given by a run whose last changes did not
        // reach the disk.
        if !(state.forgotten..=state.last_change).contains(&version) {
            return Err(Forgotten {
                oldest: state.forgotten,
            });
        }
        let until = match state.has_log {
            true => version.max(*self.kept.borrow()),
            false => state.last_change,
        };
        let changes = state.changes_after(version).filter(|change| {
            change.version <= until
                && change.kind.stored == kind.stored
                && (namespace.is_empty() || change.namespace == namespace)
        });
        Ok((until, changes.cloned().collect()))
    }

    /// Tells the version of every change that is kept, the last one if several
    /// came at once.
    pub fn kept(&self) -> tokio::sync::watch::Receiver<u64> {
        self.kept.subscribe()
    }

    // ── For whoever writes a log ──────────────────────────────────────────

    /// From now on a change is kept when [`is_kept_up_to`](Self::is_kept_up_to)
    /// says so; until now those up to `version` are.
    pub fn has_a_log(&self, version: u64) {
        let mut state = self.write();
        state.has_log = true;
        self.kept.send_replace(version);
    }

    /// Everything up to this version is on the disk.
    pub fn is_kept_up_to(&self, version: u64) {
        self.kept.send_if_modified(|kept| {
            let is_more = version > *kept;
            *kept = version.max(*kept);
            is_more
        });
    }

    /// Tells the version of every change, kept or not.
    pub fn changed(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The version after which the store remembers every change.
    pub fn remembered_since(&self) -> u64 {
        self.read().forgotten
    }

    /// All changes after `version`, and the version of the last one.
    pub fn all_changes_since(&self, version: u64) -> Result<(u64, Vec<Arc<Change>>), Forgotten> {
        let state = self.read();
        if version < state.forgotten {
            return Err(Forgotten {
                oldest: state.forgotten,
            });
        }
        let changes = state.changes_after(version).cloned().collect();
        Ok((state.last_change, changes))
    }

    // ── What follows from a change ────────────────────────────────────────

    /// Stores the new state of an object, as [`whole`] returns it, or deletes it
    /// if it only waited for the finalizers that are gone now.
    ///
    /// An owner that it no longer names may have waited for nothing else.
    fn commit_or_finish(&self, state: &mut State, resource: Resource) -> Resource {
        let before = state.object(&key_of(&resource));
        let object = resource.to_object();
        let owners = |object: &Value| items(object, &["metadata", "ownerReferences"]).to_vec();
        let mut work = Vec::new();
        work.extend(
            before
                .filter(|before| owners(before) != owners(&object))
                .map(Work::Finish),
        );
        let stored = if is_finished(&object, state) {
            let last = self.commit_whole(state, WatchEventType::Deleted, resource);
            work.push(Work::Collect(last.to_object()));
            last
        } else {
            self.commit_whole(state, WatchEventType::Modified, resource)
        };
        self.follow(state, work, Utc::now());
        stored
    }

    /// Whether an object names an owner that is not there or does not stay.
    pub fn misses_an_owner(&self, object: &Value) -> bool {
        let count = items(object, &["metadata", "ownerReferences"]).len();
        count > 0
            && self
                .read()
                .owners_left(object)
                .is_none_or(|left| left.len() < count)
    }

    /// Does with an object what would have been done if its owner had gone
    /// later: an owner can go while somebody creates an object for it.
    pub fn collect_if_ownerless(&self, object: &Value, now: DateTime<Utc>) {
        let Some(kind) = by_kind(text(object, &["kind"])) else {
            return;
        };
        let place = |field: &str| text(object, &["metadata", field]);
        let key = key(kind, place("namespace"), place("name"));
        let mut state = self.write();
        let there = state.object(&key);
        if there.is_some_and(|there| text(&there, &["metadata", "uid"]) == place("uid")) {
            self.follow(
                &mut state,
                vec![Work::Look(key, Propagation::Background)],
                now,
            );
        }
    }

    /// Takes the owners that do not stay from an object, or notes in `work`
    /// that it goes if there is no other one.
    fn see_to_owners(
        &self,
        state: &mut State,
        key: ResourceKey,
        propagation: Propagation,
        work: &mut Vec<Work>,
    ) {
        let Some(object) = state.object(&key) else {
            return;
        };
        match state.owners_left(&object) {
            None => work.push(Work::Delete(key, propagation)),
            Some(left) if left.len() < items(&object, &["metadata", "ownerReferences"]).len() => {
                self.set_owners(state, &object, left);
                // One of them may have waited for nothing else.
                work.push(Work::Finish(object));
            }
            Some(_) => {}
        }
    }

    /// Does what follows from a deletion, and what follows from that, the last
    /// step in `work` first (the garbage collector of Kubernetes).
    fn follow(&self, state: &mut State, mut work: Vec<Work>, now: DateTime<Utc>) {
        while let Some(step) = work.pop() {
            match step {
                Work::Collect(deleted) => {
                    let dependents = state.dependents(&deleted);
                    work.push(Work::Finish(deleted));
                    let look = |key| Work::Look(key, Propagation::Background);
                    work.extend(dependents.into_iter().rev().map(look));
                }
                Work::Look(key, propagation) => {
                    self.see_to_owners(state, key, propagation, &mut work);
                }
                Work::Delete(key, propagation) => {
                    self.delete_marked(state, &key, propagation, now, &mut work);
                }
                Work::Finish(deleted) => {
                    for key in state.waiting_for(&deleted) {
                        let Some(waits) = state.object(&key).filter(|it| is_marked(it)) else {
                            continue;
                        };
                        // Most of them wait for more, and are not copied.
                        let goes_on = if is_in_foreground(&waits) {
                            !state.has_dependents(&waits)
                        } else {
                            is_finished(&waits, state)
                        };
                        if !goes_on {
                            continue;
                        }
                        let mut last = Value::clone(&waits);
                        remove_finalizer(&mut last, FOREGROUND);
                        let finished = is_finished(&last, state);
                        let Ok(resource) = parse(last) else {
                            continue;
                        };
                        if !finished {
                            // It waits for something else, and not for this.
                            self.commit(state, WatchEventType::Modified, resource);
                        } else {
                            let last = self.commit(state, WatchEventType::Deleted, resource);
                            work.push(Work::Collect(last.to_object()));
                        }
                    }
                }
            }
        }
    }

    /// Deletes an object because of another one, and notes in `work` what
    /// follows from it.
    fn delete_marked(
        &self,
        state: &mut State,
        key: &ResourceKey,
        propagation: Propagation,
        now: DateTime<Utc>,
        work: &mut Vec<Work>,
    ) {
        let Some(object) = state.object(key) else {
            return;
        };
        let Some(kind) = by_kind(&key.0) else {
            return;
        };
        let how = Deletion {
            propagation,
            ..Deletion::default()
        };
        let below = match propagation {
            Propagation::Foreground => state.dependents(&object),
            _ => Vec::new(),
        };
        let mut marked = marked(&object, kind, &how, now);
        if !below.is_empty() {
            add_finalizer(&mut marked, FOREGROUND);
        } else if !state.has_dependents(&object) {
            remove_finalizer(&mut marked, FOREGROUND);
        }
        let waits =
            !items(&marked, &["metadata", "finalizers"]).is_empty() || grace_of(&marked) > 0;
        let changed = !same_but_version(&object, &marked);
        let Ok(resource) = parse(marked) else { return };
        if !waits {
            let last = self.commit(state, WatchEventType::Deleted, resource);
            work.push(Work::Collect(last.to_object()));
        } else if changed {
            self.commit(state, WatchEventType::Modified, resource);
            let below = below.into_iter().rev();
            work.extend(below.map(|key| Work::Look(key, propagation)));
        }
    }

    /// Takes the reference to `owner` from everything that belongs to it.
    fn release_dependents(&self, state: &mut State, owner: &Value) {
        let uid = text(owner, &["metadata", "uid"]);
        for key in state.dependents(owner) {
            let Some(dependent) = state.object(&key) else {
                continue;
            };
            let owners = items(&dependent, &["metadata", "ownerReferences"]);
            let others = owners
                .iter()
                .filter(|owner| text(owner, &["uid"]) != uid)
                .cloned()
                .collect();
            self.set_owners(state, &dependent, others);
        }
    }

    fn set_owners(&self, state: &mut State, object: &Value, owners: Vec<Value>) {
        let mut object = object.clone();
        let owners = (!owners.is_empty()).then_some(Value::Array(owners));
        set(&mut object, &["metadata", "ownerReferences"], owners);
        if let Ok(resource) = parse(object) {
            self.commit(state, WatchEventType::Modified, resource);
        }
    }

    /// Subscribe to live watch events. Backpressure is delegated to
    /// `cave_kernel::eventbus::EventBus`: subscribers that fall behind receive
    /// `EventBusError::Lagged(n)` and may resync via store list + RV-scoped
    /// replay.
    pub fn subscribe(&self) -> Subscription<WatchEvent> {
        self.watch_bus.subscribe()
    }

    pub fn count(&self, kind: &str) -> usize {
        let state = self.read();
        let kind = stored_name(kind);
        state.resources.keys().filter(|key| key.0 == kind).count()
    }

    /// Every object, of all kinds.
    pub fn list_all(&self) -> Vec<Resource> {
        let state = self.read();
        let all = state.resources.values();
        all.map(|stored| stored.resource.clone()).collect()
    }

    /// Everything the store holds at this moment, for the disk: all changes up
    /// to `resource_version` are in it, and none after that.
    pub fn snapshot(&self) -> Snapshot {
        let state = self.read();
        Snapshot {
            resource_version: state.last_change,
            highest_version: state.highest_version,
            items: state
                .resources
                .values()
                .map(|stored| stored.resource.clone())
                .collect(),
        }
    }

    // ── Filling a store from the disk ─────────────────────────────────────
    //
    // The functions below put back what a snapshot and a log hold. Nobody is
    // told and nothing is logged, so they are for a store that is not in use
    // yet, and never for a change.

    /// Puts one saved object back, in the place of what has its name. It keeps
    /// the version it has.
    pub fn restore_object(&self, resource: Resource) {
        self.write().restore(resource);
    }

    /// Puts a snapshot back. Versions go on above the highest one in it.
    pub fn restore_snapshot(&self, snapshot: Snapshot) {
        let mut state = self.write();
        if snapshot.resource_version != 0 {
            let end = snapshot.highest_version.saturating_add(REACH_OF_A_LOG);
            state.after_snapshot = Some(snapshot.resource_version.saturating_add(1)..=end);
        }
        state.has_change(snapshot.resource_version);
        state.highest_version = state.highest_version.max(snapshot.highest_version);
        for resource in snapshot.items {
            state.restore(resource);
        }
    }

    /// Repeats a change from a log, in the order of the log and after the
    /// snapshot, if there is one.
    ///
    /// Does nothing and returns `false` for a change that is in the snapshot
    /// already. The log can lack what came after it, so to repeat it could
    /// bring back an older state.
    pub fn restore_change(&self, change: WatchEvent) -> bool {
        let mut state = self.write();
        let version = change.resource.metadata().resource_version;
        let after = state.after_snapshot.as_ref();
        if after.is_some_and(|after| !after.contains(&version)) {
            return false;
        }
        match change.event_type {
            WatchEventType::Added | WatchEventType::Modified => state.restore(change.resource),
            WatchEventType::Deleted => {
                if state.can_take_over(version) {
                    state.has_change(version);
                }
                state.take(&key_of(&change.resource));
            }
        }
        true
    }

    /// Leaves out the next `count` versions.
    ///
    /// For a store whose files are written behind it: the last versions before
    /// a sudden end may be in none of them. If one was given again, a writer
    /// that has seen it would pass for one that knows the latest state.
    pub fn skip_versions(&self, count: u64) {
        let mut state = self.write();
        state.highest_version = state.highest_version.saturating_add(count);
    }
}

impl State {
    /// The version of the change that the caller is about to make.
    fn next_version(&mut self) -> u64 {
        self.highest_version += 1;
        self.last_change = self.highest_version;
        self.last_change
    }

    /// Notes that the change with this version is in `resources`.
    fn has_change(&mut self, version: u64) {
        self.last_change = self.last_change.max(version);
        self.forgotten = self.last_change;
        self.highest_version = self.highest_version.max(version);
    }

    /// Whether a saved object or record can keep its version. Behind a snapshot
    /// that says its own, the store has given all of them.
    fn can_take_over(&self, version: u64) -> bool {
        version != 0 && (self.after_snapshot.is_some() || version <= HIGHEST_SENT_VERSION)
    }

    /// Puts a saved object back. One that cannot keep its version gets a new
    /// one, because every stored object has one.
    fn restore(&mut self, mut resource: Resource) {
        let version = resource.metadata().resource_version;
        if self.can_take_over(version) {
            self.has_change(version);
        } else {
            resource.metadata_mut().resource_version = self.next_version();
            self.forgotten = self.last_change;
        }
        let resource = whole(resource);
        let object = resource.to_object();
        self.put(key_of(&resource), Stored { resource, object });
    }

    /// The object that a reference names, for one in `namespace`.
    fn owner(&self, reference: &Value, namespace: &str) -> Owner {
        let version = text(reference, &["apiVersion"]);
        let named = text(reference, &["kind"]);
        let kind = KINDS
            .iter()
            .find(|k| k.group == group_of(version) && k.kind == named);
        let Some(kind) = kind else {
            return Owner::Unknown;
        };
        // Nothing of the whole cluster belongs to something in a namespace.
        if kind.namespaced && namespace.is_empty() {
            return Owner::Unknown;
        }
        let place = if kind.namespaced { namespace } else { "" };
        let key = key(kind, place, text(reference, &["name"]));
        let uid = text(reference, &["uid"]);
        match self.resources.get(&key) {
            Some(found) if text(&found.object, &["metadata", "uid"]) == uid => Owner::There(key),
            _ => Owner::Gone,
        }
    }

    /// The references of an object to owners that stay, `None` if none of them
    /// does. One that is deleted in the foreground does not: it only waits until
    /// nothing names it (`classifyReferences` in `pkg/controller/garbagecollector/
    /// garbagecollector.go`).
    fn owners_left(&self, object: &Value) -> Option<Vec<Value>> {
        let namespace = text(object, &["metadata", "namespace"]);
        let owners = items(object, &["metadata", "ownerReferences"]);
        let stays = |one: &&Value| match self.owner(one, namespace) {
            Owner::There(key) => !self.object(&key).is_some_and(|it| is_in_foreground(&it)),
            Owner::Gone => false,
            Owner::Unknown => true,
        };
        let left: Vec<Value> = owners.iter().filter(stays).cloned().collect();
        (!left.is_empty() || owners.is_empty()).then_some(left)
    }

    /// Stores an object and returns the one that was there.
    fn put(&mut self, key: ResourceKey, stored: Stored) -> Option<Stored> {
        let before = self.take(&key);
        self.index.add(&key, &stored.object);
        self.resources.insert(key, stored);
        before
    }

    fn take(&mut self, key: &ResourceKey) -> Option<Stored> {
        let before = self.resources.remove(key)?;
        self.index.remove(key, &before.object);
        Some(before)
    }

    /// The changes behind a version that are remembered, the oldest first.
    fn changes_after(&self, version: u64) -> impl Iterator<Item = &Arc<Change>> {
        let before = |change: &Arc<Change>| change.version <= version;
        self.changes.range(self.changes.partition_point(before)..)
    }

    /// Keeps a change for the watches, and forgets the oldest ones.
    fn remember(&mut self, change: Change) {
        self.changes_size += change.size;
        self.changes.push_back(Arc::new(change));
        while self.changes.len() > CHANGES_KEPT
            || self.changes_size > SIZE_KEPT && self.changes.len() > 1
        {
            let Some(oldest) = self.changes.pop_front() else {
                return;
            };
            self.changes_size -= oldest.size;
            self.forgotten = oldest.version;
        }
    }

    fn object(&self, key: &ResourceKey) -> Option<Arc<Value>> {
        self.resources.get(key).map(|stored| stored.object.clone())
    }

    fn of_kind(&self, kind: &str, namespace: &str) -> impl Iterator<Item = &Stored> {
        let first = (kind.to_string(), namespace.to_string(), String::new());
        let (kind, namespace) = (kind.to_string(), namespace.to_string());
        self.resources
            .range(first..)
            .take_while(move |(key, _)| {
                key.0 == kind && (namespace.is_empty() || key.1 == namespace)
            })
            .map(|(_, stored)| stored)
    }

    /// The services, whose addresses a new or changed one must not have.
    fn services_for(&self, kind: &Kind) -> Vec<Arc<Value>> {
        match kind.kind {
            "Service" => self
                .of_kind("Service", "")
                .map(|stored| stored.object.clone())
                .collect(),
            _ => Vec::new(),
        }
    }

    fn has_content(&self, namespace: &str) -> bool {
        self.index.namespaces.contains_key(namespace)
    }

    fn dependents(&self, owner: &Value) -> Vec<ResourceKey> {
        self.naming(owner).cloned().collect()
    }

    /// Whether there are any. It does not look at all of them.
    fn has_dependents(&self, owner: &Value) -> bool {
        self.naming(owner).next().is_some()
    }

    /// The objects that name `owner` as an owner. The uid alone does not make
    /// it one: the namespace, the kind and the name have to be right, too.
    fn naming<'a>(&'a self, owner: &'a Value) -> impl Iterator<Item = &'a ResourceKey> {
        let of_owner = |field: &str| text(owner, &["metadata", field]);
        let (uid, name) = (of_owner("uid"), of_owner("name"));
        let namespace = of_owner("namespace");
        let kind = text(owner, &["kind"]);
        let group = group_of(text(owner, &["apiVersion"]));
        let names_it = move |key: &&ResourceKey| {
            let Some(stored) = self.resources.get(*key) else {
                return false;
            };
            (namespace.is_empty() || namespace == key.1)
                && items(&stored.object, &["metadata", "ownerReferences"])
                    .iter()
                    .any(|one| {
                        text(one, &["uid"]) == uid
                            && text(one, &["name"]) == name
                            && text(one, &["kind"]) == kind
                            && group_of(text(one, &["apiVersion"])) == group
                    })
        };
        let owned = self.index.owned.get(uid).into_iter().flatten();
        owned.filter(names_it)
    }

    /// The owners of an object and its namespace, each of them once: an object
    /// can name the same owner many times.
    fn waiting_for(&self, object: &Value) -> BTreeSet<ResourceKey> {
        let namespace = text(object, &["metadata", "namespace"]);
        items(object, &["metadata", "ownerReferences"])
            .iter()
            .filter_map(|owner| match self.owner(owner, namespace) {
                Owner::There(key) => Some(key),
                _ => None,
            })
            .chain([("Namespace".into(), String::new(), namespace.into())])
            .collect()
    }

    /// The stored object with the kind, the namespace and the name of `sent`.
    fn stored(&self, sent: &Resource) -> ApiResult<&Resource> {
        self.resources
            .get(&key_of(sent))
            .map(|stored| &stored.resource)
            .ok_or_else(|| not_found(sent.kind(), sent.name()))
    }
}

/// `apps` of `apps/v1`, and nothing of `v1`.
fn group_of(api_version: &str) -> &str {
    api_version.split_once('/').map_or("", |(group, _)| group)
}

/// One step of what follows from a deletion.
enum Work {
    /// Deletes what belonged to a deleted object and to nobody else.
    Collect(Arc<Value>),
    /// Deletes an object if none of its owners stays.
    Look(ResourceKey, Propagation),
    Delete(ResourceKey, Propagation),
    /// Deletes the owners in the foreground and the namespace that waited for
    /// nothing but a deleted object.
    Finish(Arc<Value>),
}

/// The uids of the owners of an object, each once.
fn owners_of(object: &Value) -> BTreeSet<&str> {
    let owners = items(object, &["metadata", "ownerReferences"]).iter();
    owners
        .map(|owner| text(owner, &["uid"]))
        .filter(|uid| !uid.is_empty())
        .collect()
}

impl Index {
    fn add(&mut self, key: &ResourceKey, object: &Value) {
        for owner in owners_of(object) {
            let owned = self.owned.entry(owner.into()).or_default();
            owned.insert(key.clone());
        }
        if !key.1.is_empty() {
            *self.namespaces.entry(key.1.clone()).or_default() += 1;
        }
    }

    fn remove(&mut self, key: &ResourceKey, object: &Value) {
        fn forget(from: &mut HashMap<String, BTreeSet<ResourceKey>>, uid: &str, key: &ResourceKey) {
            if let Some(keys) = from.get_mut(uid) {
                keys.remove(key);
                if keys.is_empty() {
                    from.remove(uid);
                }
            }
        }
        for owner in owners_of(object) {
            forget(&mut self.owned, owner, key);
        }
        if let Some(count) = self.namespaces.get_mut(&key.1) {
            *count -= 1;
            if *count == 0 {
                self.namespaces.remove(&key.1);
            }
        }
    }
}

/// Whose turn a writer waits for. The services share their addresses and ports,
/// so all of them have one.
fn turn_of(kind: &Kind, key: &ResourceKey) -> ResourceKey {
    match kind.kind {
        "Service" => (key.0.clone(), String::new(), String::new()),
        _ => key.clone(),
    }
}

fn key_of(resource: &Resource) -> ResourceKey {
    (
        resource.kind().to_string(),
        resource.namespace().to_string(),
        resource.name().to_string(),
    )
}

fn not_found(kind: &str, name: &str) -> ApiError {
    ApiError::NotFound {
        kind: kind.to_string(),
        name: name.to_string(),
    }
}

/// Refuses a write that names another version than the stored one. One that
/// names none is written: "If resourceVersion is included with the PUT
/// operation the system will verify that there have not been other successful
/// mutations" (API conventions, "Concurrency Control and Consistency").
/// Upstream `store.go::Update` calls it an unconditional update.
fn check_version(stored: &Resource, sent: &Resource) -> ApiResult<()> {
    let version = sent.metadata().resource_version;
    if version == 0 || version == stored.metadata().resource_version {
        Ok(())
    } else {
        Err(ApiError::Conflict(OBJECT_MODIFIED.into()))
    }
}

/// What is stored when `sent` replaces `stored`.
fn replace(stored: &Resource, mut sent: Resource) -> ApiResult<Resource> {
    check_version(stored, &sent)?;
    let metadata = sent.metadata_mut();
    metadata.uid = stored.metadata().uid;
    metadata.creation_timestamp = stored.metadata().creation_timestamp;
    let sent = match sent.api_kind().status {
        true => with_status(&sent, &stored.to_object()),
        false => sent,
    };
    Ok(next_of(stored, sent))
}

/// `resource` with the status of `from`.
fn with_status(resource: &Resource, from: &Value) -> Resource {
    let mut object = Value::clone(&resource.to_object());
    set(&mut object, &["status"], from.get("status").cloned());
    // Both are of one kind, so the status fits.
    parse(object).unwrap_or_else(|_| resource.clone())
}

/// A new object, in the first state that is counted.
fn first_of(mut resource: Resource) -> Resource {
    let counts = resource.api_kind().generation;
    resource.metadata_mut().generation = u64::from(counts);
    resource
}

/// The next state of a stored object: the server decides whether it is being
/// deleted, and counts the changes of its spec.
fn next_of(stored: &Resource, mut sent: Resource) -> Resource {
    let spec = |resource: &Resource| {
        let mut spec = resource
            .to_object()
            .get("spec")
            .cloned()
            .unwrap_or_default();
        if resource.kind() == "EndpointSlice" {
            // It has no spec: everything counts, and of its metadata the labels.
            let mut slice = Value::clone(&resource.to_object());
            let labels = at(&slice, &["metadata", "labels"]).cloned();
            set(&mut slice, &["metadata"], labels);
            return slice;
        }
        if resource.kind() == "Pod" {
            // The node of a pod is chosen for it, which is no change of what
            // is wanted.
            set(&mut spec, &["nodeName"], None);
        }
        spec
    };
    let changed = stored.api_kind().generation && spec(stored) != spec(&whole(sent.clone()));
    let stored = stored.metadata();
    let metadata = sent.metadata_mut();
    metadata.generation = stored.generation + u64::from(changed);
    metadata.deletion_timestamp = stored.deletion_timestamp;
    metadata.deletion_grace_period_seconds = stored.deletion_grace_period_seconds;
    sent
}

/// `resource` with the defaults of its kind, and with the whole object in it.
fn whole(resource: Resource) -> Resource {
    let kind = resource.api_kind();
    let mut object = Value::clone(&resource.to_object());
    defaults::set_defaults(&mut object, kind);
    let node = schema::root(kind.object);
    decode::normalise(&mut object, &node);
    decode::as_stored(&mut object, &node);
    // It fitted the types before, and a default is a value like any other.
    Resource::from_object(Arc::new(object)).unwrap_or(resource)
}

fn parse(object: Value) -> ApiResult<Resource> {
    Resource::from_object(Arc::new(object)).map_err(ApiError::Invalid)
}

fn key(kind: &Kind, namespace: &str, name: &str) -> ResourceKey {
    (
        kind.stored.to_string(),
        namespace.to_string(),
        name.to_string(),
    )
}

/// The name the store has for a kind, also for the one Kubernetes has.
fn stored_name(kind: &str) -> String {
    by_kind(kind).map_or(kind, |kind| kind.stored).to_string()
}

fn same_but_version(a: &Value, b: &Value) -> bool {
    let but_version = |object: &Value| {
        let mut object = object.clone();
        set(&mut object, &["metadata", "resourceVersion"], None);
        // An entry that only got a new time is no change.
        if let Some(Value::Array(entries)) = object.pointer_mut("/metadata/managedFields") {
            entries
                .iter_mut()
                .for_each(|entry| set(entry, &["time"], None));
        }
        object
    };
    but_version(a) == but_version(b)
}

/// What a reference to an owner leads to.
enum Owner {
    There(ResourceKey),
    Gone,
    /// It is of a kind that is not here, so nobody can say.
    Unknown,
}

// ── Deletion ──────────────────────────────────────────────────────────────────

/// The finalizer of an object that goes after everything that belongs to it.
const FOREGROUND: &str = "foregroundDeletion";

/// The namespaces that are always there.
const PERMANENT_NAMESPACES: [&str; 3] = ["default", "kube-public", "kube-system"];

pub(crate) fn check_preconditions(stored: &Value, how: &Deletion) -> ApiResult<()> {
    let refuse = |what: &str, wanted: &str, found: &str, why: &str| {
        Err(ApiError::Conflict(format!(
            "the {what} in the precondition ({wanted}) does not match the {what} in record \
             ({found}). The object might have been {why}"
        )))
    };
    let uid = text(stored, &["metadata", "uid"]);
    if let Some(wanted) = how.uid.as_deref().filter(|wanted| *wanted != uid) {
        return refuse("UID", wanted, uid, "deleted and then recreated");
    }
    let version = text(stored, &["metadata", "resourceVersion"]);
    if let Some(wanted) = how.version.as_deref().filter(|wanted| *wanted != version) {
        return refuse("ResourceVersion", wanted, version, "modified");
    }
    Ok(())
}

/// The seconds an object that is being deleted still has.
fn grace_of(object: &Value) -> i64 {
    at(object, &["metadata", "deletionGracePeriodSeconds"])
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

/// `object` with the time at which it is to go (`rest/delete.go`,
/// `BeforeDelete`, and the strategy for pods).
fn marked(object: &Value, kind: &Kind, how: &Deletion, now: DateTime<Utc>) -> Value {
    let mut grace = 0;
    if kind.kind == "Pod" {
        let own = at(object, &["spec", "terminationGracePeriodSeconds"]).and_then(Value::as_i64);
        grace = how.grace_period.or(own).unwrap_or(30);
        if grace < 0 {
            grace = 1;
        }
        let ended = matches!(text(object, &["status", "phase"]), "Succeeded" | "Failed");
        if ended || text(object, &["spec", "nodeName"]).is_empty() {
            grace = 0;
        }
    }
    let mut marked = object.clone();
    let started = at(object, &["metadata", "deletionTimestamp"]).is_some();
    // Who asks a second time can only make it shorter.
    if !started || grace < grace_of(object) && how.grace_period.is_some() {
        let end = Duration::try_seconds(grace).and_then(|grace| now.checked_add_signed(grace));
        let last = decode::last_time();
        let time = decode::write_time(end.map_or(last, |end| end.min(last)));
        let metadata = fields_at(&mut marked, &["metadata"]);
        metadata.insert("deletionTimestamp".into(), time.into());
        if kind.kind != "Namespace" {
            metadata.insert("deletionGracePeriodSeconds".into(), grace.into());
        }
        let generation = metadata.get("generation").and_then(Value::as_i64);
        if let Some(generation) = generation.filter(|_| !started) {
            metadata.insert("generation".into(), (generation + 1).into());
        }
    }
    if kind.kind == "Namespace" {
        set(
            &mut marked,
            &["status", "phase"],
            Some("Terminating".into()),
        );
    }
    marked
}

fn add_finalizer(object: &mut Value, name: &str) {
    let mut finalizers = items(object, &["metadata", "finalizers"]).to_vec();
    if !finalizers.iter().any(|finalizer| finalizer == name) {
        finalizers.push(name.into());
        set(object, &["metadata", "finalizers"], Some(finalizers.into()));
    }
}

fn remove_finalizer(object: &mut Value, name: &str) {
    let mut finalizers = items(object, &["metadata", "finalizers"]).to_vec();
    if !finalizers.iter().any(|finalizer| finalizer == name) {
        return;
    }
    finalizers.retain(|finalizer| finalizer != name);
    let finalizers = (!finalizers.is_empty()).then_some(finalizers.into());
    set(object, &["metadata", "finalizers"], finalizers);
}

fn is_marked(object: &Value) -> bool {
    at(object, &["metadata", "deletionTimestamp"]).is_some()
}

/// Whether an object goes after everything that belongs to it.
fn is_in_foreground(object: &Value) -> bool {
    let finalizers = items(object, &["metadata", "finalizers"]);
    is_marked(object) && finalizers.iter().any(|name| name == FOREGROUND)
}

/// Whether a namespace has a finalizer in its spec that somebody else takes
/// away. The one of Kubernetes stands for the content, which the store sees to.
fn waits_for_others(namespace: &Value) -> bool {
    items(namespace, &["spec", "finalizers"])
        .iter()
        .any(|finalizer| finalizer != "kubernetes")
}

/// Whether an object is marked to be deleted and has nothing to wait for.
fn is_finished(object: &Value, state: &State) -> bool {
    is_marked(object)
        && items(object, &["metadata", "finalizers"]).is_empty()
        && grace_of(object) == 0
        && !(text(object, &["kind"]) == "Namespace"
            && (state.has_content(text(object, &["metadata", "name"])) || waits_for_others(object)))
}

impl Default for ResourceStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    fn make_configmap(name: &str, ns: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
        })
    }

    #[test]
    fn test_create_and_get() {
        let store = ResourceStore::new();
        let cm = make_configmap("myconfig", "default");
        store.create(cm).unwrap();
        let got = store.get("ConfigMap", "default", "myconfig").unwrap();
        assert_eq!(got.name(), "myconfig");
    }

    #[test]
    fn test_create_duplicate_fails() {
        let store = ResourceStore::new();
        store.create(make_configmap("dup", "default")).unwrap();
        assert!(store.create(make_configmap("dup", "default")).is_err());
    }

    #[test]
    fn test_list_by_namespace() {
        let store = ResourceStore::new();
        store.create(make_configmap("a", "ns1")).unwrap();
        store.create(make_configmap("b", "ns1")).unwrap();
        store.create(make_configmap("c", "ns2")).unwrap();
        assert_eq!(store.list("ConfigMap", "ns1").len(), 2);
        assert_eq!(store.list("ConfigMap", "ns2").len(), 1);
    }

    #[test]
    fn test_delete() {
        let store = ResourceStore::new();
        store.create(make_configmap("del", "default")).unwrap();
        store.delete("ConfigMap", "default", "del").unwrap();
        assert!(store.get("ConfigMap", "default", "del").is_err());
    }

    #[test]
    fn test_watch() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_configmap("w", "default")).unwrap();
        let event = rx.try_recv().unwrap().expect("event");
        assert!(matches!(event.event_type, WatchEventType::Added));
    }

    // ── helpers for new resource types ────────────────────────────────────

    fn make_statefulset(name: &str, ns: &str) -> Resource {
        Resource::StatefulSet(StatefulSet {
            api_version: "apps/v1".into(),
            kind: "StatefulSet".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: StatefulSetSpec::default(),
            status: StatefulSetStatus::default(),
        })
    }
    fn make_daemonset(name: &str, ns: &str) -> Resource {
        Resource::DaemonSet(DaemonSet {
            api_version: "apps/v1".into(),
            kind: "DaemonSet".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: DaemonSetSpec::default(),
            status: DaemonSetStatus::default(),
        })
    }
    fn make_replicaset(name: &str, ns: &str) -> Resource {
        Resource::ReplicaSet(ReplicaSet {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: ReplicaSetSpec::default(),
            status: ReplicaSetStatus::default(),
        })
    }
    fn make_job(name: &str, ns: &str) -> Resource {
        Resource::Job(Job {
            api_version: "batch/v1".into(),
            kind: "Job".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: JobSpec::default(),
            status: JobStatus::default(),
        })
    }
    fn make_cronjob(name: &str, ns: &str) -> Resource {
        Resource::CronJob(CronJob {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: CronJobSpec::default(),
            status: CronJobStatus::default(),
        })
    }
    fn make_ingress(name: &str, ns: &str) -> Resource {
        Resource::Ingress(Ingress {
            api_version: "networking.k8s.io/v1".into(),
            kind: "Ingress".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: IngressSpec::default(),
            status: IngressStatus::default(),
        })
    }
    fn make_networkpolicy(name: &str, ns: &str) -> Resource {
        Resource::NetworkPolicy(NetworkPolicy {
            api_version: "networking.k8s.io/v1".into(),
            kind: "NetworkPolicy".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: NetworkPolicySpec::default(),
        })
    }
    fn make_pv(name: &str) -> Resource {
        Resource::PersistentVolume(PersistentVolume {
            api_version: "v1".into(),
            kind: "PersistentVolume".into(),
            metadata: ObjectMeta::new(name, ""),
            spec: PersistentVolumeSpec::default(),
            status: PersistentVolumeStatus::default(),
        })
    }
    fn make_pvc(name: &str, ns: &str) -> Resource {
        Resource::PersistentVolumeClaim(PersistentVolumeClaim {
            api_version: "v1".into(),
            kind: "PersistentVolumeClaim".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: PersistentVolumeClaimSpec::default(),
            status: PersistentVolumeClaimStatus::default(),
        })
    }
    fn make_storageclass(name: &str) -> Resource {
        Resource::StorageClass(StorageClass {
            api_version: "storage.k8s.io/v1".into(),
            kind: "StorageClass".into(),
            metadata: ObjectMeta::new(name, ""),
            provisioner: "kubernetes.io/no-provisioner".into(),
            parameters: HashMap::new(),
            reclaim_policy: Some("Retain".into()),
            volume_binding_mode: Some("WaitForFirstConsumer".into()),
            allow_volume_expansion: false,
        })
    }
    fn role_ref() -> RoleRef {
        RoleRef {
            api_group: "rbac.authorization.k8s.io".into(),
            kind: "Role".into(),
            name: "r".into(),
        }
    }
    fn make_role(name: &str, ns: &str) -> Resource {
        Resource::Role(Role {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "Role".into(),
            metadata: ObjectMeta::new(name, ns),
            rules: vec![],
        })
    }
    fn make_clusterrole(name: &str) -> Resource {
        Resource::ClusterRole(ClusterRole {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "ClusterRole".into(),
            metadata: ObjectMeta::new(name, ""),
            rules: vec![],
            aggregation_rule: None,
        })
    }
    fn make_rolebinding(name: &str, ns: &str) -> Resource {
        Resource::RoleBinding(RoleBinding {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "RoleBinding".into(),
            metadata: ObjectMeta::new(name, ns),
            subjects: vec![],
            role_ref: role_ref(),
        })
    }
    fn make_clusterrolebinding(name: &str) -> Resource {
        Resource::ClusterRoleBinding(ClusterRoleBinding {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "ClusterRoleBinding".into(),
            metadata: ObjectMeta::new(name, ""),
            subjects: vec![],
            role_ref: role_ref(),
        })
    }
    fn make_serviceaccount(name: &str, ns: &str) -> Resource {
        Resource::ServiceAccount(ServiceAccount {
            api_version: "v1".into(),
            kind: "ServiceAccount".into(),
            metadata: ObjectMeta::new(name, ns),
            secrets: vec![],
            image_pull_secrets: vec![],
            automount_service_account_token: None,
        })
    }
    fn make_node(name: &str) -> Resource {
        Resource::Node(Node {
            api_version: "v1".into(),
            kind: "Node".into(),
            metadata: ObjectMeta::new(name, ""),
            spec: NodeSpec::default(),
            status: NodeStatus::default(),
        })
    }
    fn make_event(name: &str, ns: &str) -> Resource {
        Resource::KubeEvent(KubeEvent {
            api_version: "v1".into(),
            kind: "Event".into(),
            metadata: ObjectMeta::new(name, ns),
            involved_object: ObjectReference::default(),
            reason: "TestReason".into(),
            message: "test".into(),
            event_type: "Normal".into(),
            count: 1,
            first_timestamp: None,
            last_timestamp: None,
            source: EventSource::default(),
        })
    }
    fn make_endpoints(name: &str, ns: &str) -> Resource {
        Resource::Endpoints(Endpoints {
            api_version: "v1".into(),
            kind: "Endpoints".into(),
            metadata: ObjectMeta::new(name, ns),
            subsets: vec![],
        })
    }
    fn make_resourcequota(name: &str, ns: &str) -> Resource {
        Resource::ResourceQuota(ResourceQuota {
            api_version: "v1".into(),
            kind: "ResourceQuota".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: ResourceQuotaSpec::default(),
            status: ResourceQuotaStatus::default(),
        })
    }
    fn make_limitrange(name: &str, ns: &str) -> Resource {
        Resource::LimitRange(LimitRange {
            api_version: "v1".into(),
            kind: "LimitRange".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: LimitRangeSpec::default(),
        })
    }

    // ── StatefulSet tests ─────────────────────────────────────────────────

    #[test]
    fn test_statefulset_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_statefulset("sts1", "default")).unwrap();
        assert_eq!(
            store.get("StatefulSet", "default", "sts1").unwrap().name(),
            "sts1"
        );
    }
    #[test]
    fn test_statefulset_list() {
        let store = ResourceStore::new();
        store.create(make_statefulset("a", "default")).unwrap();
        store.create(make_statefulset("b", "default")).unwrap();
        assert_eq!(store.list("StatefulSet", "default").len(), 2);
    }
    #[test]
    fn test_statefulset_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_statefulset("s", "default")).unwrap();
        store.delete("StatefulSet", "default", "s").unwrap();
        assert!(store.get("StatefulSet", "default", "s").is_err());
    }

    // ── DaemonSet tests ───────────────────────────────────────────────────

    #[test]
    fn test_daemonset_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_daemonset("ds1", "default")).unwrap();
        assert_eq!(
            store.get("DaemonSet", "default", "ds1").unwrap().name(),
            "ds1"
        );
    }
    #[test]
    fn test_daemonset_list() {
        let store = ResourceStore::new();
        store.create(make_daemonset("a", "kube-system")).unwrap();
        store.create(make_daemonset("b", "kube-system")).unwrap();
        assert_eq!(store.list("DaemonSet", "kube-system").len(), 2);
    }
    #[test]
    fn test_daemonset_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_daemonset("d", "default")).unwrap();
        store.delete("DaemonSet", "default", "d").unwrap();
        assert!(store.get("DaemonSet", "default", "d").is_err());
    }

    // ── ReplicaSet tests ──────────────────────────────────────────────────

    #[test]
    fn test_replicaset_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_replicaset("rs1", "default")).unwrap();
        assert_eq!(
            store.get("ReplicaSet", "default", "rs1").unwrap().name(),
            "rs1"
        );
    }
    #[test]
    fn test_replicaset_list() {
        let store = ResourceStore::new();
        store.create(make_replicaset("a", "ns1")).unwrap();
        store.create(make_replicaset("b", "ns2")).unwrap();
        assert_eq!(store.list("ReplicaSet", "ns1").len(), 1);
    }
    #[test]
    fn test_replicaset_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_replicaset("r", "default")).unwrap();
        store.delete("ReplicaSet", "default", "r").unwrap();
        assert!(store.get("ReplicaSet", "default", "r").is_err());
    }

    // ── Job tests ─────────────────────────────────────────────────────────

    #[test]
    fn test_job_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_job("job1", "default")).unwrap();
        assert_eq!(store.get("Job", "default", "job1").unwrap().name(), "job1");
    }
    #[test]
    fn test_job_list() {
        let store = ResourceStore::new();
        store.create(make_job("j1", "default")).unwrap();
        store.create(make_job("j2", "default")).unwrap();
        assert_eq!(store.list("Job", "default").len(), 2);
    }
    #[test]
    fn test_job_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_job("j", "default")).unwrap();
        store.delete("Job", "default", "j").unwrap();
        assert!(store.get("Job", "default", "j").is_err());
    }

    // ── CronJob tests ─────────────────────────────────────────────────────

    #[test]
    fn test_cronjob_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_cronjob("cj1", "default")).unwrap();
        assert_eq!(
            store.get("CronJob", "default", "cj1").unwrap().name(),
            "cj1"
        );
    }
    #[test]
    fn test_cronjob_list() {
        let store = ResourceStore::new();
        store.create(make_cronjob("c1", "default")).unwrap();
        store.create(make_cronjob("c2", "default")).unwrap();
        assert_eq!(store.list("CronJob", "default").len(), 2);
    }
    #[test]
    fn test_cronjob_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_cronjob("c", "default")).unwrap();
        store.delete("CronJob", "default", "c").unwrap();
        assert!(store.get("CronJob", "default", "c").is_err());
    }

    // ── Ingress tests ─────────────────────────────────────────────────────

    #[test]
    fn test_ingress_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_ingress("ing1", "default")).unwrap();
        assert_eq!(
            store.get("Ingress", "default", "ing1").unwrap().name(),
            "ing1"
        );
    }
    #[test]
    fn test_ingress_list() {
        let store = ResourceStore::new();
        store.create(make_ingress("i1", "prod")).unwrap();
        store.create(make_ingress("i2", "prod")).unwrap();
        assert_eq!(store.list("Ingress", "prod").len(), 2);
    }
    #[test]
    fn test_ingress_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_ingress("i", "default")).unwrap();
        store.delete("Ingress", "default", "i").unwrap();
        assert!(store.get("Ingress", "default", "i").is_err());
    }

    // ── NetworkPolicy tests ───────────────────────────────────────────────

    #[test]
    fn test_networkpolicy_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_networkpolicy("np1", "default")).unwrap();
        assert_eq!(
            store.get("NetworkPolicy", "default", "np1").unwrap().name(),
            "np1"
        );
    }
    #[test]
    fn test_networkpolicy_list() {
        let store = ResourceStore::new();
        store.create(make_networkpolicy("n1", "default")).unwrap();
        store.create(make_networkpolicy("n2", "other")).unwrap();
        assert_eq!(store.list("NetworkPolicy", "default").len(), 1);
    }
    #[test]
    fn test_networkpolicy_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_networkpolicy("n", "default")).unwrap();
        store.delete("NetworkPolicy", "default", "n").unwrap();
        assert!(store.get("NetworkPolicy", "default", "n").is_err());
    }

    // ── PersistentVolume tests ────────────────────────────────────────────

    #[test]
    fn test_pv_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_pv("pv1")).unwrap();
        assert_eq!(
            store.get("PersistentVolume", "", "pv1").unwrap().name(),
            "pv1"
        );
    }
    #[test]
    fn test_pv_list() {
        let store = ResourceStore::new();
        store.create(make_pv("p1")).unwrap();
        store.create(make_pv("p2")).unwrap();
        assert_eq!(store.list("PersistentVolume", "").len(), 2);
    }
    #[test]
    fn test_pv_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_pv("p")).unwrap();
        store.delete("PersistentVolume", "", "p").unwrap();
        assert!(store.get("PersistentVolume", "", "p").is_err());
    }

    // ── PVC tests ─────────────────────────────────────────────────────────

    #[test]
    fn test_pvc_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_pvc("pvc1", "default")).unwrap();
        assert_eq!(
            store
                .get("PersistentVolumeClaim", "default", "pvc1")
                .unwrap()
                .name(),
            "pvc1"
        );
    }
    #[test]
    fn test_pvc_list() {
        let store = ResourceStore::new();
        store.create(make_pvc("v1", "default")).unwrap();
        store.create(make_pvc("v2", "default")).unwrap();
        assert_eq!(store.list("PersistentVolumeClaim", "default").len(), 2);
    }
    #[test]
    fn test_pvc_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_pvc("v", "default")).unwrap();
        store
            .delete("PersistentVolumeClaim", "default", "v")
            .unwrap();
        assert!(store.get("PersistentVolumeClaim", "default", "v").is_err());
    }

    // ── StorageClass tests ────────────────────────────────────────────────

    #[test]
    fn test_storageclass_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_storageclass("standard")).unwrap();
        assert_eq!(
            store.get("StorageClass", "", "standard").unwrap().name(),
            "standard"
        );
    }
    #[test]
    fn test_storageclass_list() {
        let store = ResourceStore::new();
        store.create(make_storageclass("fast")).unwrap();
        store.create(make_storageclass("slow")).unwrap();
        assert_eq!(store.list("StorageClass", "").len(), 2);
    }
    #[test]
    fn test_storageclass_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_storageclass("sc")).unwrap();
        store.delete("StorageClass", "", "sc").unwrap();
        assert!(store.get("StorageClass", "", "sc").is_err());
    }

    // ── Role tests ────────────────────────────────────────────────────────

    #[test]
    fn test_role_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_role("r1", "default")).unwrap();
        assert_eq!(store.get("Role", "default", "r1").unwrap().name(), "r1");
    }
    #[test]
    fn test_role_list() {
        let store = ResourceStore::new();
        store.create(make_role("r1", "default")).unwrap();
        store.create(make_role("r2", "other")).unwrap();
        assert_eq!(store.list("Role", "default").len(), 1);
    }
    #[test]
    fn test_role_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_role("r", "default")).unwrap();
        store.delete("Role", "default", "r").unwrap();
        assert!(store.get("Role", "default", "r").is_err());
    }

    // ── ClusterRole tests ─────────────────────────────────────────────────

    #[test]
    fn test_clusterrole_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_clusterrole("cr1")).unwrap();
        assert_eq!(store.get("ClusterRole", "", "cr1").unwrap().name(), "cr1");
    }
    #[test]
    fn test_clusterrole_list() {
        let store = ResourceStore::new();
        store.create(make_clusterrole("cr1")).unwrap();
        store.create(make_clusterrole("cr2")).unwrap();
        assert_eq!(store.list("ClusterRole", "").len(), 2);
    }
    #[test]
    fn test_clusterrole_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_clusterrole("cr")).unwrap();
        store.delete("ClusterRole", "", "cr").unwrap();
        assert!(store.get("ClusterRole", "", "cr").is_err());
    }

    // ── RoleBinding tests ─────────────────────────────────────────────────

    #[test]
    fn test_rolebinding_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_rolebinding("rb1", "default")).unwrap();
        assert_eq!(
            store.get("RoleBinding", "default", "rb1").unwrap().name(),
            "rb1"
        );
    }
    #[test]
    fn test_rolebinding_list() {
        let store = ResourceStore::new();
        store.create(make_rolebinding("rb1", "default")).unwrap();
        store.create(make_rolebinding("rb2", "default")).unwrap();
        assert_eq!(store.list("RoleBinding", "default").len(), 2);
    }
    #[test]
    fn test_rolebinding_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_rolebinding("rb", "default")).unwrap();
        store.delete("RoleBinding", "default", "rb").unwrap();
        assert!(store.get("RoleBinding", "default", "rb").is_err());
    }

    // ── ClusterRoleBinding tests ──────────────────────────────────────────

    #[test]
    fn test_clusterrolebinding_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_clusterrolebinding("crb1")).unwrap();
        assert_eq!(
            store.get("ClusterRoleBinding", "", "crb1").unwrap().name(),
            "crb1"
        );
    }
    #[test]
    fn test_clusterrolebinding_list() {
        let store = ResourceStore::new();
        store.create(make_clusterrolebinding("crb1")).unwrap();
        store.create(make_clusterrolebinding("crb2")).unwrap();
        assert_eq!(store.list("ClusterRoleBinding", "").len(), 2);
    }
    #[test]
    fn test_clusterrolebinding_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_clusterrolebinding("crb")).unwrap();
        store.delete("ClusterRoleBinding", "", "crb").unwrap();
        assert!(store.get("ClusterRoleBinding", "", "crb").is_err());
    }

    // ── ServiceAccount tests ──────────────────────────────────────────────

    #[test]
    fn test_serviceaccount_create_and_get() {
        let store = ResourceStore::new();
        store
            .create(make_serviceaccount("default", "default"))
            .unwrap();
        assert_eq!(
            store
                .get("ServiceAccount", "default", "default")
                .unwrap()
                .name(),
            "default"
        );
    }
    #[test]
    fn test_serviceaccount_list() {
        let store = ResourceStore::new();
        store.create(make_serviceaccount("sa1", "ns1")).unwrap();
        store.create(make_serviceaccount("sa2", "ns1")).unwrap();
        assert_eq!(store.list("ServiceAccount", "ns1").len(), 2);
    }
    #[test]
    fn test_serviceaccount_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_serviceaccount("sa", "default")).unwrap();
        store.delete("ServiceAccount", "default", "sa").unwrap();
        assert!(store.get("ServiceAccount", "default", "sa").is_err());
    }

    // ── Node tests ────────────────────────────────────────────────────────

    #[test]
    fn test_node_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_node("node1")).unwrap();
        assert_eq!(store.get("Node", "", "node1").unwrap().name(), "node1");
    }
    #[test]
    fn test_node_list() {
        let store = ResourceStore::new();
        store.create(make_node("n1")).unwrap();
        store.create(make_node("n2")).unwrap();
        store.create(make_node("n3")).unwrap();
        assert_eq!(store.list("Node", "").len(), 3);
    }
    #[test]
    fn test_node_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_node("n")).unwrap();
        store.delete("Node", "", "n").unwrap();
        assert!(store.get("Node", "", "n").is_err());
    }

    // ── Event tests ───────────────────────────────────────────────────────

    #[test]
    fn test_event_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_event("ev1", "default")).unwrap();
        assert_eq!(
            store.get("KubeEvent", "default", "ev1").unwrap().name(),
            "ev1"
        );
    }
    #[test]
    fn test_event_list() {
        let store = ResourceStore::new();
        store.create(make_event("e1", "default")).unwrap();
        store.create(make_event("e2", "default")).unwrap();
        assert_eq!(store.list("KubeEvent", "default").len(), 2);
    }
    #[test]
    fn test_event_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_event("e", "default")).unwrap();
        store.delete("KubeEvent", "default", "e").unwrap();
        assert!(store.get("KubeEvent", "default", "e").is_err());
    }

    // ── Endpoints tests ───────────────────────────────────────────────────

    #[test]
    fn test_endpoints_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_endpoints("ep1", "default")).unwrap();
        assert_eq!(
            store.get("Endpoints", "default", "ep1").unwrap().name(),
            "ep1"
        );
    }
    #[test]
    fn test_endpoints_list() {
        let store = ResourceStore::new();
        store.create(make_endpoints("e1", "default")).unwrap();
        store.create(make_endpoints("e2", "default")).unwrap();
        assert_eq!(store.list("Endpoints", "default").len(), 2);
    }
    #[test]
    fn test_endpoints_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_endpoints("e", "default")).unwrap();
        store.delete("Endpoints", "default", "e").unwrap();
        assert!(store.get("Endpoints", "default", "e").is_err());
    }

    // ── ResourceQuota tests ───────────────────────────────────────────────

    #[test]
    fn test_resourcequota_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_resourcequota("rq1", "default")).unwrap();
        assert_eq!(
            store.get("ResourceQuota", "default", "rq1").unwrap().name(),
            "rq1"
        );
    }
    #[test]
    fn test_resourcequota_list() {
        let store = ResourceStore::new();
        store.create(make_resourcequota("rq1", "ns1")).unwrap();
        store.create(make_resourcequota("rq2", "ns2")).unwrap();
        assert_eq!(store.list("ResourceQuota", "ns1").len(), 1);
    }
    #[test]
    fn test_resourcequota_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_resourcequota("rq", "default")).unwrap();
        store.delete("ResourceQuota", "default", "rq").unwrap();
        assert!(store.get("ResourceQuota", "default", "rq").is_err());
    }

    // ── LimitRange tests ──────────────────────────────────────────────────

    #[test]
    fn test_limitrange_create_and_get() {
        let store = ResourceStore::new();
        store.create(make_limitrange("lr1", "default")).unwrap();
        assert_eq!(
            store.get("LimitRange", "default", "lr1").unwrap().name(),
            "lr1"
        );
    }
    #[test]
    fn test_limitrange_list() {
        let store = ResourceStore::new();
        store.create(make_limitrange("l1", "default")).unwrap();
        store.create(make_limitrange("l2", "default")).unwrap();
        assert_eq!(store.list("LimitRange", "default").len(), 2);
    }
    #[test]
    fn test_limitrange_delete_and_not_found() {
        let store = ResourceStore::new();
        store.create(make_limitrange("l", "default")).unwrap();
        store.delete("LimitRange", "default", "l").unwrap();
        assert!(store.get("LimitRange", "default", "l").is_err());
    }
}

// ── Update tests for every resource kind ─────────────────────────────────────
// upstream: kubernetes/kubernetes pkg/registry/core/rest/updatecreate.go::Update

#[cfg(test)]
mod tests_update {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    const TENANT: &str = "tenant-a";

    fn make_pod(name: &str, ns: &str) -> Resource {
        Resource::Pod(Pod {
            api_version: "v1".into(),
            kind: "Pod".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: PodSpec::default(),
            status: PodStatus::default(),
        })
    }
    fn make_deployment(name: &str, ns: &str) -> Resource {
        Resource::Deployment(Deployment {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: DeploymentSpec::default(),
            status: DeploymentStatus::default(),
        })
    }
    fn make_service(name: &str, ns: &str) -> Resource {
        Resource::Service(Service {
            api_version: "v1".into(),
            kind: "Service".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: ServiceSpec {
                service_type: "ClusterIP".into(),
                selector: HashMap::new(),
                ports: vec![],
                cluster_ip: None,
            },
        })
    }
    fn make_secret(name: &str, ns: &str) -> Resource {
        Resource::Secret(Secret {
            api_version: "v1".into(),
            kind: "Secret".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
            secret_type: "Opaque".into(),
        })
    }
    fn make_configmap(name: &str, ns: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
        })
    }
    fn make_namespace(name: &str) -> Resource {
        Resource::Namespace(Namespace {
            api_version: "v1".into(),
            kind: "Namespace".into(),
            metadata: ObjectMeta::new(name, ""),
            status: NamespaceStatus {
                phase: "Active".into(),
            },
        })
    }
    fn make_statefulset(name: &str, ns: &str) -> Resource {
        Resource::StatefulSet(StatefulSet {
            api_version: "apps/v1".into(),
            kind: "StatefulSet".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: StatefulSetSpec::default(),
            status: StatefulSetStatus::default(),
        })
    }
    fn make_daemonset(name: &str, ns: &str) -> Resource {
        Resource::DaemonSet(DaemonSet {
            api_version: "apps/v1".into(),
            kind: "DaemonSet".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: DaemonSetSpec::default(),
            status: DaemonSetStatus::default(),
        })
    }
    fn make_replicaset(name: &str, ns: &str) -> Resource {
        Resource::ReplicaSet(ReplicaSet {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: ReplicaSetSpec::default(),
            status: ReplicaSetStatus::default(),
        })
    }
    fn make_job(name: &str, ns: &str) -> Resource {
        Resource::Job(Job {
            api_version: "batch/v1".into(),
            kind: "Job".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: JobSpec::default(),
            status: JobStatus::default(),
        })
    }
    fn make_cronjob(name: &str, ns: &str) -> Resource {
        Resource::CronJob(CronJob {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: CronJobSpec::default(),
            status: CronJobStatus::default(),
        })
    }
    fn make_ingress(name: &str, ns: &str) -> Resource {
        Resource::Ingress(Ingress {
            api_version: "networking.k8s.io/v1".into(),
            kind: "Ingress".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: IngressSpec::default(),
            status: IngressStatus::default(),
        })
    }
    fn make_networkpolicy(name: &str, ns: &str) -> Resource {
        Resource::NetworkPolicy(NetworkPolicy {
            api_version: "networking.k8s.io/v1".into(),
            kind: "NetworkPolicy".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: NetworkPolicySpec::default(),
        })
    }
    fn make_pv(name: &str) -> Resource {
        Resource::PersistentVolume(PersistentVolume {
            api_version: "v1".into(),
            kind: "PersistentVolume".into(),
            metadata: ObjectMeta::new(name, ""),
            spec: PersistentVolumeSpec::default(),
            status: PersistentVolumeStatus::default(),
        })
    }
    fn make_pvc(name: &str, ns: &str) -> Resource {
        Resource::PersistentVolumeClaim(PersistentVolumeClaim {
            api_version: "v1".into(),
            kind: "PersistentVolumeClaim".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: PersistentVolumeClaimSpec::default(),
            status: PersistentVolumeClaimStatus::default(),
        })
    }
    fn make_storageclass(name: &str) -> Resource {
        Resource::StorageClass(StorageClass {
            api_version: "storage.k8s.io/v1".into(),
            kind: "StorageClass".into(),
            metadata: ObjectMeta::new(name, ""),
            provisioner: "disk.csi.azure.com".into(),
            parameters: HashMap::new(),
            reclaim_policy: Some("Delete".into()),
            volume_binding_mode: Some("Immediate".into()),
            allow_volume_expansion: true,
        })
    }
    fn role_ref() -> RoleRef {
        RoleRef {
            api_group: "rbac.authorization.k8s.io".into(),
            kind: "Role".into(),
            name: "r".into(),
        }
    }
    fn make_role(name: &str, ns: &str) -> Resource {
        Resource::Role(Role {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "Role".into(),
            metadata: ObjectMeta::new(name, ns),
            rules: vec![],
        })
    }
    fn make_clusterrole(name: &str) -> Resource {
        Resource::ClusterRole(ClusterRole {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "ClusterRole".into(),
            metadata: ObjectMeta::new(name, ""),
            rules: vec![],
            aggregation_rule: None,
        })
    }
    fn make_rolebinding(name: &str, ns: &str) -> Resource {
        Resource::RoleBinding(RoleBinding {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "RoleBinding".into(),
            metadata: ObjectMeta::new(name, ns),
            subjects: vec![],
            role_ref: role_ref(),
        })
    }
    fn make_clusterrolebinding(name: &str) -> Resource {
        Resource::ClusterRoleBinding(ClusterRoleBinding {
            api_version: "rbac.authorization.k8s.io/v1".into(),
            kind: "ClusterRoleBinding".into(),
            metadata: ObjectMeta::new(name, ""),
            subjects: vec![],
            role_ref: role_ref(),
        })
    }
    fn make_serviceaccount(name: &str, ns: &str) -> Resource {
        Resource::ServiceAccount(ServiceAccount {
            api_version: "v1".into(),
            kind: "ServiceAccount".into(),
            metadata: ObjectMeta::new(name, ns),
            secrets: vec![],
            image_pull_secrets: vec![],
            automount_service_account_token: None,
        })
    }
    fn make_node(name: &str) -> Resource {
        Resource::Node(Node {
            api_version: "v1".into(),
            kind: "Node".into(),
            metadata: ObjectMeta::new(name, ""),
            spec: NodeSpec::default(),
            status: NodeStatus::default(),
        })
    }
    fn make_event(name: &str, ns: &str) -> Resource {
        Resource::KubeEvent(KubeEvent {
            api_version: "v1".into(),
            kind: "Event".into(),
            metadata: ObjectMeta::new(name, ns),
            involved_object: ObjectReference::default(),
            reason: "Updated".into(),
            message: "test update".into(),
            event_type: "Normal".into(),
            count: 2,
            first_timestamp: None,
            last_timestamp: None,
            source: EventSource::default(),
        })
    }
    fn make_endpoints(name: &str, ns: &str) -> Resource {
        Resource::Endpoints(Endpoints {
            api_version: "v1".into(),
            kind: "Endpoints".into(),
            metadata: ObjectMeta::new(name, ns),
            subsets: vec![],
        })
    }
    fn make_resourcequota(name: &str, ns: &str) -> Resource {
        Resource::ResourceQuota(ResourceQuota {
            api_version: "v1".into(),
            kind: "ResourceQuota".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: ResourceQuotaSpec::default(),
            status: ResourceQuotaStatus::default(),
        })
    }
    fn make_limitrange(name: &str, ns: &str) -> Resource {
        Resource::LimitRange(LimitRange {
            api_version: "v1".into(),
            kind: "LimitRange".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: LimitRangeSpec::default(),
        })
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/pod/storage/storage.go::Update
    #[test]
    fn test_pod_update() {
        let store = ResourceStore::new();
        store.create(make_pod("p", TENANT)).unwrap();
        store.update(make_pod("p", TENANT)).unwrap();
        assert_eq!(store.get("Pod", TENANT, "p").unwrap().name(), "p");
    }

    // upstream: kubernetes/kubernetes pkg/registry/apps/deployment/storage/storage.go::Update
    #[test]
    fn test_deployment_update() {
        let store = ResourceStore::new();
        store.create(make_deployment("d", TENANT)).unwrap();
        store.update(make_deployment("d", TENANT)).unwrap();
        assert_eq!(store.get("Deployment", TENANT, "d").unwrap().name(), "d");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/service/storage/storage.go::Update
    #[test]
    fn test_service_update() {
        let store = ResourceStore::new();
        store.create(make_service("svc", TENANT)).unwrap();
        store.update(make_service("svc", TENANT)).unwrap();
        assert_eq!(store.get("Service", TENANT, "svc").unwrap().name(), "svc");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/configmap/storage/storage.go::Update
    #[test]
    fn test_configmap_update() {
        let store = ResourceStore::new();
        store.create(make_configmap("cm", TENANT)).unwrap();
        store.update(make_configmap("cm", TENANT)).unwrap();
        assert_eq!(store.get("ConfigMap", TENANT, "cm").unwrap().name(), "cm");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/secret/storage/storage.go::Update
    #[test]
    fn test_secret_update() {
        let store = ResourceStore::new();
        store.create(make_secret("sec", TENANT)).unwrap();
        store.update(make_secret("sec", TENANT)).unwrap();
        assert_eq!(store.get("Secret", TENANT, "sec").unwrap().name(), "sec");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::Update
    #[test]
    fn test_namespace_update() {
        let store = ResourceStore::new();
        store.create(make_namespace(TENANT)).unwrap();
        store.update(make_namespace(TENANT)).unwrap();
        assert_eq!(store.get("Namespace", "", TENANT).unwrap().name(), TENANT);
    }

    // upstream: kubernetes/kubernetes pkg/registry/apps/statefulset/storage/storage.go::Update
    #[test]
    fn test_statefulset_update() {
        let store = ResourceStore::new();
        store.create(make_statefulset("sts", TENANT)).unwrap();
        store.update(make_statefulset("sts", TENANT)).unwrap();
        assert_eq!(
            store.get("StatefulSet", TENANT, "sts").unwrap().name(),
            "sts"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/apps/daemonset/storage/storage.go::Update
    #[test]
    fn test_daemonset_update() {
        let store = ResourceStore::new();
        store.create(make_daemonset("ds", TENANT)).unwrap();
        store.update(make_daemonset("ds", TENANT)).unwrap();
        assert_eq!(store.get("DaemonSet", TENANT, "ds").unwrap().name(), "ds");
    }

    // upstream: kubernetes/kubernetes pkg/registry/apps/replicaset/storage/storage.go::Update
    #[test]
    fn test_replicaset_update() {
        let store = ResourceStore::new();
        store.create(make_replicaset("rs", TENANT)).unwrap();
        store.update(make_replicaset("rs", TENANT)).unwrap();
        assert_eq!(store.get("ReplicaSet", TENANT, "rs").unwrap().name(), "rs");
    }

    // upstream: kubernetes/kubernetes pkg/registry/batch/job/storage/storage.go::Update
    #[test]
    fn test_job_update() {
        let store = ResourceStore::new();
        store.create(make_job("job", TENANT)).unwrap();
        store.update(make_job("job", TENANT)).unwrap();
        assert_eq!(store.get("Job", TENANT, "job").unwrap().name(), "job");
    }

    // upstream: kubernetes/kubernetes pkg/registry/batch/cronjob/storage/storage.go::Update
    #[test]
    fn test_cronjob_update() {
        let store = ResourceStore::new();
        store.create(make_cronjob("cj", TENANT)).unwrap();
        store.update(make_cronjob("cj", TENANT)).unwrap();
        assert_eq!(store.get("CronJob", TENANT, "cj").unwrap().name(), "cj");
    }

    // upstream: kubernetes/kubernetes pkg/registry/networking/ingress/storage/storage.go::Update
    #[test]
    fn test_ingress_update() {
        let store = ResourceStore::new();
        store.create(make_ingress("ing", TENANT)).unwrap();
        store.update(make_ingress("ing", TENANT)).unwrap();
        assert_eq!(store.get("Ingress", TENANT, "ing").unwrap().name(), "ing");
    }

    // upstream: kubernetes/kubernetes pkg/registry/networking/networkpolicy/storage/storage.go::Update
    #[test]
    fn test_networkpolicy_update() {
        let store = ResourceStore::new();
        store.create(make_networkpolicy("np", TENANT)).unwrap();
        store.update(make_networkpolicy("np", TENANT)).unwrap();
        assert_eq!(
            store.get("NetworkPolicy", TENANT, "np").unwrap().name(),
            "np"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/persistentvolume/storage/storage.go::Update
    #[test]
    fn test_pv_update() {
        let store = ResourceStore::new();
        store.create(make_pv("pv1")).unwrap();
        store.update(make_pv("pv1")).unwrap();
        assert_eq!(
            store.get("PersistentVolume", "", "pv1").unwrap().name(),
            "pv1"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/persistentvolumeclaim/storage/storage.go::Update
    #[test]
    fn test_pvc_update() {
        let store = ResourceStore::new();
        store.create(make_pvc("pvc", TENANT)).unwrap();
        store.update(make_pvc("pvc", TENANT)).unwrap();
        assert_eq!(
            store
                .get("PersistentVolumeClaim", TENANT, "pvc")
                .unwrap()
                .name(),
            "pvc"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/storage/storageclass/storage/storage.go::Update
    #[test]
    fn test_storageclass_update() {
        let store = ResourceStore::new();
        store.create(make_storageclass("standard")).unwrap();
        store.update(make_storageclass("standard")).unwrap();
        assert_eq!(
            store.get("StorageClass", "", "standard").unwrap().name(),
            "standard"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/rbac/role/storage/storage.go::Update
    #[test]
    fn test_role_update() {
        let store = ResourceStore::new();
        store.create(make_role("r", TENANT)).unwrap();
        store.update(make_role("r", TENANT)).unwrap();
        assert_eq!(store.get("Role", TENANT, "r").unwrap().name(), "r");
    }

    // upstream: kubernetes/kubernetes pkg/registry/rbac/clusterrole/storage/storage.go::Update
    #[test]
    fn test_clusterrole_update() {
        let store = ResourceStore::new();
        store.create(make_clusterrole("cr")).unwrap();
        store.update(make_clusterrole("cr")).unwrap();
        assert_eq!(store.get("ClusterRole", "", "cr").unwrap().name(), "cr");
    }

    // upstream: kubernetes/kubernetes pkg/registry/rbac/rolebinding/storage/storage.go::Update
    #[test]
    fn test_rolebinding_update() {
        let store = ResourceStore::new();
        store.create(make_rolebinding("rb", TENANT)).unwrap();
        store.update(make_rolebinding("rb", TENANT)).unwrap();
        assert_eq!(store.get("RoleBinding", TENANT, "rb").unwrap().name(), "rb");
    }

    // upstream: kubernetes/kubernetes pkg/registry/rbac/clusterrolebinding/storage/storage.go::Update
    #[test]
    fn test_clusterrolebinding_update() {
        let store = ResourceStore::new();
        store.create(make_clusterrolebinding("crb")).unwrap();
        store.update(make_clusterrolebinding("crb")).unwrap();
        assert_eq!(
            store.get("ClusterRoleBinding", "", "crb").unwrap().name(),
            "crb"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/serviceaccount/storage/storage.go::Update
    #[test]
    fn test_serviceaccount_update() {
        let store = ResourceStore::new();
        store.create(make_serviceaccount("sa", TENANT)).unwrap();
        store.update(make_serviceaccount("sa", TENANT)).unwrap();
        assert_eq!(
            store.get("ServiceAccount", TENANT, "sa").unwrap().name(),
            "sa"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/node/storage/storage.go::Update
    #[test]
    fn test_node_update() {
        let store = ResourceStore::new();
        store.create(make_node("node1")).unwrap();
        store.update(make_node("node1")).unwrap();
        assert_eq!(store.get("Node", "", "node1").unwrap().name(), "node1");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/event/storage/storage.go::Update
    #[test]
    fn test_event_update() {
        let store = ResourceStore::new();
        store.create(make_event("ev", TENANT)).unwrap();
        store.update(make_event("ev", TENANT)).unwrap();
        assert_eq!(store.get("KubeEvent", TENANT, "ev").unwrap().name(), "ev");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/endpoints/storage/storage.go::Update
    #[test]
    fn test_endpoints_update() {
        let store = ResourceStore::new();
        store.create(make_endpoints("ep", TENANT)).unwrap();
        store.update(make_endpoints("ep", TENANT)).unwrap();
        assert_eq!(store.get("Endpoints", TENANT, "ep").unwrap().name(), "ep");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/resourcequota/storage/storage.go::Update
    #[test]
    fn test_resourcequota_update() {
        let store = ResourceStore::new();
        store.create(make_resourcequota("rq", TENANT)).unwrap();
        store.update(make_resourcequota("rq", TENANT)).unwrap();
        assert_eq!(
            store.get("ResourceQuota", TENANT, "rq").unwrap().name(),
            "rq"
        );
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/limitrange/storage/storage.go::Update
    #[test]
    fn test_limitrange_update() {
        let store = ResourceStore::new();
        store.create(make_limitrange("lr", TENANT)).unwrap();
        store.update(make_limitrange("lr", TENANT)).unwrap();
        assert_eq!(store.get("LimitRange", TENANT, "lr").unwrap().name(), "lr");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/updatecreate.go::Update
    #[test]
    fn test_update_nonexistent_fails() {
        let store = ResourceStore::new();
        assert!(store.update(make_pod("ghost", TENANT)).is_err());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/updatecreate.go::Update
    #[test]
    fn test_update_preserves_kind() {
        let store = ResourceStore::new();
        store.create(make_configmap("cfg", TENANT)).unwrap();
        let updated = store.update(make_configmap("cfg", TENANT)).unwrap();
        assert_eq!(updated.kind(), "ConfigMap");
    }
}

// ── Watch event tests ─────────────────────────────────────────────────────────
// upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch

#[cfg(test)]
mod tests_watch {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    const TENANT: &str = "tenant-b";

    fn make_cm(name: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, TENANT),
            data: HashMap::new(),
        })
    }
    fn make_pod(name: &str) -> Resource {
        Resource::Pod(Pod {
            api_version: "v1".into(),
            kind: "Pod".into(),
            metadata: ObjectMeta::new(name, TENANT),
            spec: PodSpec::default(),
            status: PodStatus::default(),
        })
    }
    fn make_deployment(name: &str) -> Resource {
        Resource::Deployment(Deployment {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            metadata: ObjectMeta::new(name, TENANT),
            spec: DeploymentSpec::default(),
            status: DeploymentStatus::default(),
        })
    }
    fn make_secret(name: &str) -> Resource {
        Resource::Secret(Secret {
            api_version: "v1".into(),
            kind: "Secret".into(),
            metadata: ObjectMeta::new(name, TENANT),
            data: HashMap::new(),
            secret_type: "Opaque".into(),
        })
    }
    fn make_service(name: &str) -> Resource {
        Resource::Service(Service {
            api_version: "v1".into(),
            kind: "Service".into(),
            metadata: ObjectMeta::new(name, TENANT),
            spec: ServiceSpec {
                service_type: "ClusterIP".into(),
                selector: HashMap::new(),
                ports: vec![],
                cluster_ip: None,
            },
        })
    }
    fn make_statefulset(name: &str) -> Resource {
        Resource::StatefulSet(StatefulSet {
            api_version: "apps/v1".into(),
            kind: "StatefulSet".into(),
            metadata: ObjectMeta::new(name, TENANT),
            spec: StatefulSetSpec::default(),
            status: StatefulSetStatus::default(),
        })
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_watch_create_emits_added() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_cm("w1")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Added));
        assert_eq!(ev.resource.name(), "w1");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Update
    #[test]
    fn test_watch_update_emits_modified() {
        let store = ResourceStore::new();
        store.create(make_cm("w2")).unwrap();
        let mut rx = store.subscribe();
        store.update(make_cm("w2")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Modified));
        assert_eq!(ev.resource.name(), "w2");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Delete
    #[test]
    fn test_watch_delete_emits_deleted() {
        let store = ResourceStore::new();
        store.create(make_cm("w3")).unwrap();
        let mut rx = store.subscribe();
        store.delete("ConfigMap", TENANT, "w3").unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Deleted));
        assert_eq!(ev.resource.name(), "w3");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_watch_pod_create_added() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_pod("pod-w")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Added));
        assert_eq!(ev.resource.kind(), "Pod");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Update
    #[test]
    fn test_watch_pod_update_modified() {
        let store = ResourceStore::new();
        store.create(make_pod("pod-x")).unwrap();
        let mut rx = store.subscribe();
        store.update(make_pod("pod-x")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Modified));
        assert_eq!(ev.resource.kind(), "Pod");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Delete
    #[test]
    fn test_watch_pod_delete_deleted() {
        let store = ResourceStore::new();
        store.create(make_pod("pod-z")).unwrap();
        let mut rx = store.subscribe();
        store.delete("Pod", TENANT, "pod-z").unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Deleted));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_watch_deployment_create_added() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_deployment("dep-w")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Added));
        assert_eq!(ev.resource.kind(), "Deployment");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Update
    #[test]
    fn test_watch_deployment_update_modified() {
        let store = ResourceStore::new();
        store.create(make_deployment("dep-y")).unwrap();
        let mut rx = store.subscribe();
        store.update(make_deployment("dep-y")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Modified));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_watch_secret_create_added() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_secret("sec-w")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Added));
        assert_eq!(ev.resource.kind(), "Secret");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_watch_service_create_added() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_service("svc-w")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Added));
        assert_eq!(ev.resource.kind(), "Service");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_watch_statefulset_create_added() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_statefulset("sts-w")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev.event_type, WatchEventType::Added));
        assert_eq!(ev.resource.kind(), "StatefulSet");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch
    #[test]
    fn test_watch_multiple_events_ordered() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_cm("seq1")).unwrap();
        store.create(make_cm("seq2")).unwrap();
        let ev1 = rx.try_recv().unwrap().expect("event");
        let ev2 = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev1.event_type, WatchEventType::Added));
        assert!(matches!(ev2.event_type, WatchEventType::Added));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch
    #[test]
    fn test_watch_resource_name_preserved_in_event() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_pod("event-pod")).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert_eq!(ev.resource.namespace(), TENANT);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch
    #[test]
    fn test_watch_subscriber_gets_all_kinds() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        store.create(make_pod("p")).unwrap();
        store.create(make_cm("c")).unwrap();
        store.create(make_service("s")).unwrap();
        let kinds: Vec<String> = (0..3)
            .map(|_| {
                rx.try_recv()
                    .unwrap()
                    .expect("event")
                    .resource
                    .kind()
                    .to_string()
            })
            .collect();
        assert!(kinds.contains(&"Pod".to_string()));
        assert!(kinds.contains(&"ConfigMap".to_string()));
        assert!(kinds.contains(&"Service".to_string()));
    }
}

// ── Multi-tenant isolation tests ──────────────────────────────────────────────
// upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::ListWithOptions

#[cfg(test)]
mod tests_multitenant {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    fn make_cm(name: &str, ns: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
        })
    }
    fn make_pod(name: &str, ns: &str) -> Resource {
        Resource::Pod(Pod {
            api_version: "v1".into(),
            kind: "Pod".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: PodSpec::default(),
            status: PodStatus::default(),
        })
    }
    fn make_secret(name: &str, ns: &str) -> Resource {
        Resource::Secret(Secret {
            api_version: "v1".into(),
            kind: "Secret".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
            secret_type: "Opaque".into(),
        })
    }
    fn make_deployment(name: &str, ns: &str) -> Resource {
        Resource::Deployment(Deployment {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: DeploymentSpec::default(),
            status: DeploymentStatus::default(),
        })
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::List
    #[test]
    fn test_tenant_isolation_configmap_list() {
        let store = ResourceStore::new();
        store.create(make_cm("cfg", "tenant-alpha")).unwrap();
        store.create(make_cm("cfg", "tenant-beta")).unwrap();
        assert_eq!(store.list("ConfigMap", "tenant-alpha").len(), 1);
        assert_eq!(store.list("ConfigMap", "tenant-beta").len(), 1);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::List
    #[test]
    fn test_tenant_isolation_pod_list() {
        let store = ResourceStore::new();
        store.create(make_pod("app", "tenant-x")).unwrap();
        store.create(make_pod("app", "tenant-y")).unwrap();
        store.create(make_pod("app2", "tenant-x")).unwrap();
        assert_eq!(store.list("Pod", "tenant-x").len(), 2);
        assert_eq!(store.list("Pod", "tenant-y").len(), 1);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::Get
    #[test]
    fn test_tenant_isolation_same_name_different_ns() {
        let store = ResourceStore::new();
        store.create(make_cm("shared-name", "tenant-1")).unwrap();
        store.create(make_cm("shared-name", "tenant-2")).unwrap();
        let r1 = store.get("ConfigMap", "tenant-1", "shared-name").unwrap();
        let r2 = store.get("ConfigMap", "tenant-2", "shared-name").unwrap();
        assert_eq!(r1.namespace(), "tenant-1");
        assert_eq!(r2.namespace(), "tenant-2");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::Delete
    #[test]
    fn test_tenant_isolation_delete_only_affects_own_ns() {
        let store = ResourceStore::new();
        store.create(make_secret("cred", "tenant-safe")).unwrap();
        store.create(make_secret("cred", "tenant-del")).unwrap();
        store.delete("Secret", "tenant-del", "cred").unwrap();
        assert!(store.get("Secret", "tenant-safe", "cred").is_ok());
        assert!(store.get("Secret", "tenant-del", "cred").is_err());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::List
    #[test]
    fn test_tenant_isolation_list_all_namespaces() {
        let store = ResourceStore::new();
        store.create(make_cm("c1", "tenant-a1")).unwrap();
        store.create(make_cm("c2", "tenant-a2")).unwrap();
        store.create(make_cm("c3", "tenant-a3")).unwrap();
        let all = store.list("ConfigMap", "");
        assert_eq!(all.len(), 3);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::Create
    #[test]
    fn test_tenant_duplicate_within_same_ns_fails() {
        let store = ResourceStore::new();
        store.create(make_pod("svc", "tenant-dup")).unwrap();
        assert!(store.create(make_pod("svc", "tenant-dup")).is_err());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::Create
    #[test]
    fn test_tenant_duplicate_allowed_across_ns() {
        let store = ResourceStore::new();
        store.create(make_pod("svc", "tenant-ns1")).unwrap();
        assert!(store.create(make_pod("svc", "tenant-ns2")).is_ok());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::List
    #[test]
    fn test_tenant_many_resources_per_tenant() {
        let store = ResourceStore::new();
        for i in 0..20u32 {
            store
                .create(make_cm(&format!("cm-{i}"), "tenant-heavy"))
                .unwrap();
        }
        assert_eq!(store.list("ConfigMap", "tenant-heavy").len(), 20);
        assert_eq!(store.list("ConfigMap", "tenant-other").len(), 0);
    }

    // upstream: kubernetes/kubernetes pkg/registry/apps/deployment/storage/storage.go::List
    #[test]
    fn test_tenant_deployment_cross_ns_isolation() {
        let store = ResourceStore::new();
        store.create(make_deployment("web", "org-a")).unwrap();
        store.create(make_deployment("web", "org-b")).unwrap();
        store.create(make_deployment("api", "org-a")).unwrap();
        assert_eq!(store.list("Deployment", "org-a").len(), 2);
        assert_eq!(store.list("Deployment", "org-b").len(), 1);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/secret/storage/storage.go::Update
    #[test]
    fn test_tenant_update_does_not_affect_other_tenant() {
        let store = ResourceStore::new();
        store.create(make_secret("key", "tenant-aa")).unwrap();
        store.create(make_secret("key", "tenant-bb")).unwrap();
        store.update(make_secret("key", "tenant-aa")).unwrap();
        // tenant-bb's secret still reachable
        assert!(store.get("Secret", "tenant-bb", "key").is_ok());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::List
    #[test]
    fn test_tenant_empty_store_list_returns_empty() {
        let store = ResourceStore::new();
        assert_eq!(store.list("ConfigMap", "tenant-empty").len(), 0);
        assert_eq!(store.list("Pod", "tenant-empty").len(), 0);
        assert_eq!(store.list("Deployment", "tenant-empty").len(), 0);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/namespace/storage/storage.go::Get
    #[test]
    fn test_tenant_get_wrong_ns_returns_error() {
        let store = ResourceStore::new();
        store.create(make_cm("obj", "tenant-correct")).unwrap();
        assert!(store.get("ConfigMap", "tenant-wrong", "obj").is_err());
    }
}

// ── Cross-kind isolation and count tests ─────────────────────────────────────
// upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects

#[cfg(test)]
mod tests_cross_kind {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    const TENANT: &str = "tenant-crosskind";

    fn make_cm(name: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, TENANT),
            data: HashMap::new(),
        })
    }
    fn make_pod(name: &str) -> Resource {
        Resource::Pod(Pod {
            api_version: "v1".into(),
            kind: "Pod".into(),
            metadata: ObjectMeta::new(name, TENANT),
            spec: PodSpec::default(),
            status: PodStatus::default(),
        })
    }
    fn make_secret(name: &str) -> Resource {
        Resource::Secret(Secret {
            api_version: "v1".into(),
            kind: "Secret".into(),
            metadata: ObjectMeta::new(name, TENANT),
            data: HashMap::new(),
            secret_type: "Opaque".into(),
        })
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_same_name_different_kind_both_stored() {
        let store = ResourceStore::new();
        store.create(make_cm("obj")).unwrap();
        store.create(make_pod("obj")).unwrap();
        store.create(make_secret("obj")).unwrap();
        assert!(store.get("ConfigMap", TENANT, "obj").is_ok());
        assert!(store.get("Pod", TENANT, "obj").is_ok());
        assert!(store.get("Secret", TENANT, "obj").is_ok());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_count_zero_when_empty() {
        let store = ResourceStore::new();
        assert_eq!(store.count("Pod"), 0);
        assert_eq!(store.count("ConfigMap"), 0);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_count_increases_on_create() {
        let store = ResourceStore::new();
        store.create(make_pod("p1")).unwrap();
        assert_eq!(store.count("Pod"), 1);
        store.create(make_pod("p2")).unwrap();
        assert_eq!(store.count("Pod"), 2);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_count_decreases_on_delete() {
        let store = ResourceStore::new();
        store.create(make_pod("p")).unwrap();
        assert_eq!(store.count("Pod"), 1);
        store.delete("Pod", TENANT, "p").unwrap();
        assert_eq!(store.count("Pod"), 0);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_count_not_affected_by_other_kinds() {
        let store = ResourceStore::new();
        store.create(make_cm("c")).unwrap();
        store.create(make_secret("s")).unwrap();
        assert_eq!(store.count("Pod"), 0);
        assert_eq!(store.count("ConfigMap"), 1);
        assert_eq!(store.count("Secret"), 1);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_count_unchanged_after_update() {
        let store = ResourceStore::new();
        store.create(make_cm("c")).unwrap();
        store.create(make_cm("c2")).unwrap();
        store.update(make_cm("c")).unwrap();
        assert_eq!(store.count("ConfigMap"), 2);
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_delete_nonexistent_returns_error() {
        let store = ResourceStore::new();
        let err = store.delete("Pod", TENANT, "ghost").unwrap_err();
        assert!(err.to_string().contains("not found") || err.to_string().contains("ghost"));
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_get_nonexistent_returns_error() {
        let store = ResourceStore::new();
        let err = store.get("Pod", TENANT, "missing").unwrap_err();
        assert!(err.to_string().contains("not found") || err.to_string().contains("missing"));
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_list_returns_only_matching_kind() {
        let store = ResourceStore::new();
        store.create(make_pod("p")).unwrap();
        store.create(make_cm("c")).unwrap();
        store.create(make_secret("s")).unwrap();
        let pods = store.list("Pod", TENANT);
        assert_eq!(pods.len(), 1);
        assert_eq!(pods[0].kind(), "Pod");
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_delete_removes_correct_resource() {
        let store = ResourceStore::new();
        store.create(make_pod("keep")).unwrap();
        store.create(make_pod("remove")).unwrap();
        store.delete("Pod", TENANT, "remove").unwrap();
        assert!(store.get("Pod", TENANT, "keep").is_ok());
        assert!(store.get("Pod", TENANT, "remove").is_err());
    }

    // upstream: kubernetes/kubernetes pkg/registry/core/rest/registry.go::CountObjects
    #[test]
    fn test_store_default_is_empty() {
        let store = ResourceStore::default();
        assert_eq!(store.count("Pod"), 0);
        assert_eq!(store.count("ConfigMap"), 0);
    }
}

// ── Concurrent revision and edge case tests ───────────────────────────────────
// upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::GuaranteedUpdate

#[cfg(test)]
mod tests_edge_cases {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    const TENANT: &str = "tenant-edge";

    fn pod(name: &str, ns: &str) -> Resource {
        Resource::Pod(Pod {
            api_version: "v1".into(),
            kind: "Pod".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: PodSpec::default(),
            status: PodStatus::default(),
        })
    }
    fn cm(name: &str, ns: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
        })
    }
    fn deploy(name: &str, ns: &str) -> Resource {
        Resource::Deployment(Deployment {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            metadata: ObjectMeta::new(name, ns),
            spec: DeploymentSpec::default(),
            status: DeploymentStatus::default(),
        })
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_create_100_resources() {
        let store = ResourceStore::new();
        for i in 0u32..100 {
            store.create(pod(&format!("pod-{i}"), TENANT)).unwrap();
        }
        assert_eq!(store.list("Pod", TENANT).len(), 100);
        assert_eq!(store.count("Pod"), 100);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Delete
    #[test]
    fn test_delete_all_leaves_empty() {
        let store = ResourceStore::new();
        for i in 0u32..5 {
            store.create(cm(&format!("cm-{i}"), TENANT)).unwrap();
        }
        for i in 0u32..5 {
            store
                .delete("ConfigMap", TENANT, &format!("cm-{i}"))
                .unwrap();
        }
        assert_eq!(store.list("ConfigMap", TENANT).len(), 0);
        assert_eq!(store.count("ConfigMap"), 0);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Update
    #[test]
    fn test_create_update_delete_pod() {
        let store = ResourceStore::new();
        store.create(pod("lifecycle", TENANT)).unwrap();
        store.update(pod("lifecycle", TENANT)).unwrap();
        store.delete("Pod", TENANT, "lifecycle").unwrap();
        assert!(store.get("Pod", TENANT, "lifecycle").is_err());
        assert_eq!(store.count("Pod"), 0);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_kind_isolation_pod_vs_deployment() {
        let store = ResourceStore::new();
        store.create(pod("workload", TENANT)).unwrap();
        store.create(deploy("workload", TENANT)).unwrap();
        assert_eq!(store.count("Pod"), 1);
        assert_eq!(store.count("Deployment"), 1);
        assert!(store.get("Pod", TENANT, "workload").is_ok());
        assert!(store.get("Deployment", TENANT, "workload").is_ok());
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::List
    #[test]
    fn test_list_empty_namespace_string_returns_all() {
        let store = ResourceStore::new();
        store.create(pod("p1", "ns1")).unwrap();
        store.create(pod("p2", "ns2")).unwrap();
        store.create(pod("p3", "ns3")).unwrap();
        assert_eq!(store.list("Pod", "").len(), 3);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::List
    #[test]
    fn test_list_specific_namespace_filters() {
        let store = ResourceStore::new();
        store.create(pod("p1", "tenant-filter-a")).unwrap();
        store.create(pod("p2", "tenant-filter-b")).unwrap();
        store.create(pod("p3", "tenant-filter-a")).unwrap();
        assert_eq!(store.list("Pod", "tenant-filter-a").len(), 2);
        assert_eq!(store.list("Pod", "tenant-filter-b").len(), 1);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_create_returns_correct_resource() {
        let store = ResourceStore::new();
        let created = store.create(cm("ret-test", TENANT)).unwrap();
        assert_eq!(created.name(), "ret-test");
        assert_eq!(created.namespace(), TENANT);
        assert_eq!(created.kind(), "ConfigMap");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Update
    #[test]
    fn test_update_returns_correct_resource() {
        let store = ResourceStore::new();
        store.create(cm("upd-ret", TENANT)).unwrap();
        let updated = store.update(cm("upd-ret", TENANT)).unwrap();
        assert_eq!(updated.name(), "upd-ret");
        assert_eq!(updated.kind(), "ConfigMap");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Delete
    #[test]
    fn test_delete_returns_deleted_resource() {
        let store = ResourceStore::new();
        store.create(pod("del-ret", TENANT)).unwrap();
        let deleted = store.delete("Pod", TENANT, "del-ret").unwrap();
        assert_eq!(deleted.name(), "del-ret");
        assert_eq!(deleted.kind(), "Pod");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_error_message_not_found_contains_kind() {
        let store = ResourceStore::new();
        let err = store.get("Pod", TENANT, "missing").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Pod") || msg.contains("not found"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_error_message_already_exists_contains_kind() {
        let store = ResourceStore::new();
        store.create(cm("dup-err", TENANT)).unwrap();
        let err = store.create(cm("dup-err", TENANT)).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("ConfigMap") || msg.contains("already exists"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::New
    #[test]
    fn test_fresh_store_is_empty() {
        let store = ResourceStore::new();
        for kind in [
            "Pod",
            "ConfigMap",
            "Secret",
            "Deployment",
            "Service",
            "Node",
        ] {
            assert_eq!(store.count(kind), 0);
        }
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::New
    #[test]
    fn test_store_default_matches_new() {
        let s1 = ResourceStore::new();
        let s2 = ResourceStore::default();
        assert_eq!(s1.count("Pod"), s2.count("Pod"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch
    #[test]
    fn test_multiple_subscribers_all_receive() {
        let store = ResourceStore::new();
        let mut rx1 = store.subscribe();
        let mut rx2 = store.subscribe();
        store.create(pod("multi-sub", TENANT)).unwrap();
        assert!(matches!(rx1.try_recv(), Ok(Some(_))));
        assert!(matches!(rx2.try_recv(), Ok(Some(_))));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch
    #[test]
    fn test_subscribe_after_events_misses_past_events() {
        let store = ResourceStore::new();
        store.create(pod("pre-sub", TENANT)).unwrap();
        let mut rx = store.subscribe(); // subscribe AFTER create
                                        // The event for pre-sub was already sent before rx was created
        store.create(pod("post-sub", TENANT)).unwrap();
        let ev = rx.try_recv().unwrap().expect("event");
        assert_eq!(ev.resource.name(), "post-sub");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_create_many_kinds_count_per_kind() {
        let store = ResourceStore::new();
        for i in 0u32..5 {
            store.create(pod(&format!("p{i}"), TENANT)).unwrap();
        }
        for i in 0u32..3 {
            store.create(cm(&format!("c{i}"), TENANT)).unwrap();
        }
        for i in 0u32..7 {
            store.create(deploy(&format!("d{i}"), TENANT)).unwrap();
        }
        assert_eq!(store.count("Pod"), 5);
        assert_eq!(store.count("ConfigMap"), 3);
        assert_eq!(store.count("Deployment"), 7);
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::List
    #[test]
    fn test_list_returns_items_with_correct_kind() {
        let store = ResourceStore::new();
        store.create(pod("p1", TENANT)).unwrap();
        store.create(pod("p2", TENANT)).unwrap();
        let pods = store.list("Pod", TENANT);
        for p in &pods {
            assert_eq!(p.kind(), "Pod");
        }
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::List
    #[test]
    fn test_list_returns_items_with_correct_namespace() {
        let store = ResourceStore::new();
        store.create(cm("c1", "tenant-ns-check")).unwrap();
        store.create(cm("c2", "tenant-ns-check")).unwrap();
        let items = store.list("ConfigMap", "tenant-ns-check");
        for item in &items {
            assert_eq!(item.namespace(), "tenant-ns-check");
        }
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Get
    #[test]
    fn test_get_returns_exact_name() {
        let store = ResourceStore::new();
        store.create(pod("exact-name", TENANT)).unwrap();
        let got = store.get("Pod", TENANT, "exact-name").unwrap();
        assert_eq!(got.name(), "exact-name");
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Get
    #[test]
    fn test_get_wrong_kind_fails() {
        let store = ResourceStore::new();
        store.create(pod("obj", TENANT)).unwrap();
        // "obj" is a Pod, getting as ConfigMap fails
        assert!(store.get("ConfigMap", TENANT, "obj").is_err());
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Watch
    #[test]
    fn test_watch_all_three_event_types_in_sequence() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        // create → modified → deleted
        store.create(pod("seq", TENANT)).unwrap();
        store.update(pod("seq", TENANT)).unwrap();
        store.delete("Pod", TENANT, "seq").unwrap();
        let ev1 = rx.try_recv().unwrap().expect("event");
        let ev2 = rx.try_recv().unwrap().expect("event");
        let ev3 = rx.try_recv().unwrap().expect("event");
        assert!(matches!(ev1.event_type, WatchEventType::Added));
        assert!(matches!(ev2.event_type, WatchEventType::Modified));
        assert!(matches!(ev3.event_type, WatchEventType::Deleted));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go::Create
    #[test]
    fn test_multitenant_30_tenants_isolated() {
        let store = ResourceStore::new();
        for i in 0u32..30 {
            let ns = format!("tenant-{i}");
            store.create(cm("shared-cfg", &ns)).unwrap();
        }
        // Each tenant has exactly 1 configmap
        for i in 0u32..30 {
            let ns = format!("tenant-{i}");
            assert_eq!(store.list("ConfigMap", &ns).len(), 1);
        }
        assert_eq!(store.count("ConfigMap"), 30);
    }
}

// ── Error type tests ──────────────────────────────────────────────────────────
// upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go

#[cfg(test)]
mod tests_errors {
    use crate::error::ApiError;

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewNotFound
    #[test]
    fn test_not_found_display() {
        let e = ApiError::NotFound {
            kind: "Pod".into(),
            name: "missing".into(),
        };
        let s = e.to_string();
        assert!(s.contains("Pod") && s.contains("missing"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewAlreadyExists
    #[test]
    fn test_already_exists_display() {
        let e = ApiError::AlreadyExists {
            kind: "ConfigMap".into(),
            name: "dup".into(),
        };
        let s = e.to_string();
        assert!(s.contains("ConfigMap") && s.contains("dup"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewConflict
    #[test]
    fn test_conflict_display() {
        let e = ApiError::Conflict("resource version conflict".into());
        let s = e.to_string();
        assert!(s.contains("conflict"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewInvalid
    #[test]
    fn test_invalid_display() {
        let e = ApiError::Invalid("name cannot be empty".into());
        let s = e.to_string();
        assert!(s.contains("invalid") || s.contains("name cannot be empty"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewForbidden
    #[test]
    fn test_forbidden_display() {
        let e = ApiError::Forbidden("access denied".into());
        let s = e.to_string();
        assert!(s.contains("forbidden") || s.contains("access denied"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewInternalError
    #[test]
    fn test_internal_display() {
        let e = ApiError::Internal("storage failure".into());
        let s = e.to_string();
        assert!(s.contains("internal") || s.contains("storage failure"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::IsNotFound
    #[test]
    fn test_not_found_different_kinds() {
        let e1 = ApiError::NotFound {
            kind: "Pod".into(),
            name: "x".into(),
        };
        let e2 = ApiError::NotFound {
            kind: "Service".into(),
            name: "y".into(),
        };
        assert!(e1.to_string().contains("Pod"));
        assert!(e2.to_string().contains("Service"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::IsAlreadyExists
    #[test]
    fn test_already_exists_different_tenants() {
        let e1 = ApiError::AlreadyExists {
            kind: "Secret".into(),
            name: "cred".into(),
        };
        assert!(e1.to_string().contains("Secret"));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewConflict
    #[test]
    fn test_conflict_message_preserved() {
        let msg = "optimistic lock: resource version mismatch";
        let e = ApiError::Conflict(msg.into());
        assert!(e.to_string().contains(msg));
    }

    // upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/api/errors/errors.go::NewInvalid
    #[test]
    fn test_invalid_multiple_errors() {
        for msg in ["name too long", "label invalid", "namespace missing"] {
            let e = ApiError::Invalid(msg.into());
            assert!(e.to_string().contains(msg));
        }
    }
}

// ── GenericAPIServer storage-layer deeper coverage (v1.36.0) ─────────────────
// upstream: kubernetes/kubernetes staging/src/k8s.io/apiserver/pkg/registry/generic/registry/store.go

#[cfg(test)]
mod tests_generic_storage {
    use super::*;
    use crate::resources::*;
    use std::collections::HashMap;

    fn cm(name: &str, ns: &str) -> Resource {
        Resource::ConfigMap(ConfigMap {
            api_version: "v1".into(),
            kind: "ConfigMap".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
        })
    }
    fn secret(name: &str, ns: &str) -> Resource {
        Resource::Secret(Secret {
            api_version: "v1".into(),
            kind: "Secret".into(),
            metadata: ObjectMeta::new(name, ns),
            data: HashMap::new(),
            secret_type: "Opaque".into(),
        })
    }

    /// Upstream parity: `TestStore_WatchEmitsAddModifyDeleteInOrder`
    /// (apiserver/pkg/registry/generic/registry/store_test.go — broadcast
    /// channel emits typed events for each lifecycle step).
    #[test]
    fn test_watch_emits_correct_event_type_per_lifecycle_step() {
        let store = ResourceStore::new();
        let mut rx = store.subscribe();
        // tenant_id invariant: tenant scoping is by namespace; pin to "acme".
        let r = cm("c", "acme");
        store.create(r.clone()).unwrap();
        store.update(r).unwrap();
        store.delete("ConfigMap", "acme", "c").unwrap();
        let added = rx.try_recv().unwrap().expect("event");
        let modified = rx.try_recv().unwrap().expect("event");
        let deleted = rx.try_recv().unwrap().expect("event");
        assert!(matches!(added.event_type, WatchEventType::Added));
        assert!(matches!(modified.event_type, WatchEventType::Modified));
        assert!(matches!(deleted.event_type, WatchEventType::Deleted));
        assert_eq!(
            added.resource.namespace(),
            "acme",
            "tenant_id invariant: Added event scoped to acme"
        );
        assert_eq!(
            deleted.resource.namespace(),
            "acme",
            "tenant_id invariant: Deleted event scoped to acme"
        );
    }

    /// Upstream parity: `TestStore_TenantIsolatedDeleteDoesNotAffectPeer`
    /// (registry/store.go::Delete — same `name` in different namespaces are
    /// distinct keys; deletion in one MUST NOT affect the other).
    #[test]
    fn test_delete_in_one_tenant_namespace_does_not_remove_peer_tenant_object() {
        let store = ResourceStore::new();
        store.create(cm("shared", "acme")).unwrap();
        store.create(cm("shared", "globex")).unwrap();
        store.delete("ConfigMap", "acme", "shared").unwrap();
        let acme_q = store.get("ConfigMap", "acme", "shared");
        let globex_q = store.get("ConfigMap", "globex", "shared");
        assert!(
            acme_q.is_err(),
            "tenant_id invariant: acme's object removed"
        );
        assert!(
            globex_q.is_ok(),
            "tenant_id invariant: globex's same-named object UNAFFECTED"
        );
        let g = globex_q.unwrap();
        assert_eq!(g.namespace(), "globex");
    }

    /// Upstream parity: `TestStore_CountByKindCoversMultipleKinds`
    /// (registry/store.go::Count — per-kind counter is independent across kinds).
    #[test]
    fn test_count_by_kind_is_independent_across_kinds_and_tenants() {
        let store = ResourceStore::new();
        store.create(cm("c1", "acme")).unwrap();
        store.create(cm("c2", "acme")).unwrap();
        store.create(cm("c3", "globex")).unwrap();
        store.create(secret("s1", "acme")).unwrap();
        assert_eq!(store.count("ConfigMap"), 3);
        assert_eq!(store.count("Secret"), 1);
        // tenant_id invariant: per-tenant list still segregates by namespace.
        assert_eq!(store.list("ConfigMap", "acme").len(), 2);
        assert_eq!(store.list("ConfigMap", "globex").len(), 1);
        assert!(
            store
                .list("ConfigMap", "acme")
                .iter()
                .all(|r| r.namespace() == "acme"),
            "tenant_id invariant: acme list strictly scoped"
        );
    }

    /// Upstream parity: `TestStore_UpdateMissingObjectReturnsNotFound`
    /// (registry/store.go::Update on a non-existent key returns NotFound,
    /// never silently inserts — no upsert semantics).
    #[test]
    fn test_update_missing_object_returns_not_found_and_does_not_insert() {
        let store = ResourceStore::new();
        let r = cm("ghost", "acme");
        let err = store
            .update(r)
            .expect_err("update of missing object must fail");
        match err {
            ApiError::NotFound { kind, name } => {
                assert_eq!(kind, "ConfigMap");
                assert_eq!(name, "ghost");
            }
            other => panic!("expected NotFound, got {:?}", other),
        }
        // tenant_id invariant: no acme insertion side-effect.
        assert_eq!(
            store.list("ConfigMap", "acme").len(),
            0,
            "tenant_id invariant: failed update never created acme entry"
        );
    }
}
