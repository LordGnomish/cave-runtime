// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The pods that wait for a node: those that are next, by priority and then
//! by age; those that pause after a failure; and those that nothing can help
//! until something in the cluster changes.

use super::node::PodInfo;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// A pod that waits, or that is being worked on.
#[derive(Clone, Debug)]
pub struct Queued {
    pub info: Arc<PodInfo>,
    /// When it came into the queue last; the order among equals.
    since: Instant,
    /// How often no node was found, and how often in a row something failed.
    tried: u32,
    errors: u32,
    until: Instant,
    /// The plugins that said no. Empty after an error.
    pub rejected_by: BTreeSet<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Active,
    Backoff,
    Aside,
    Gated,
    Working,
}

type Order = (std::cmp::Reverse<i32>, Instant, String);

struct State<E> {
    pods: HashMap<String, (Queued, Place)>,
    active: BTreeSet<Order>,
    backoff: BTreeSet<(Instant, Order)>,
    /// What happened while pods are being worked on, and from where on each of
    /// them has to look at it.
    events: BTreeMap<u64, E>,
    working: HashMap<String, u64>,
    next: u64,
    closed: bool,
}

/// `E` is what can happen in the cluster.
pub struct Pending<E> {
    state: Mutex<State<E>>,
    wake: Notify,
    first: Duration,
    longest: Duration,
}

impl<E: Clone> Pending<E> {
    pub fn new(first: Duration, longest: Duration) -> Self {
        Pending {
            state: Mutex::new(State {
                pods: HashMap::new(),
                active: BTreeSet::new(),
                backoff: BTreeSet::new(),
                events: BTreeMap::new(),
                working: HashMap::new(),
                next: 0,
                closed: false,
            }),
            wake: Notify::new(),
            first,
            longest,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<E>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn order(q: &Queued) -> Order {
        (
            std::cmp::Reverse(q.info.priority),
            q.since,
            q.info.uid.clone(),
        )
    }

    fn unlink(s: &mut State<E>, uid: &str) {
        if let Some((q, place)) = s.pods.get(uid) {
            match place {
                Place::Active => {
                    s.active.remove(&Self::order(q));
                }
                Place::Backoff => {
                    s.backoff.remove(&(q.until, Self::order(q)));
                }
                _ => {}
            }
        }
    }

    fn put(s: &mut State<E>, q: Queued, place: Place) {
        let uid = q.info.uid.clone();
        Self::unlink(s, &uid);
        match place {
            Place::Active => {
                s.active.insert(Self::order(&q));
            }
            Place::Backoff => {
                s.backoff.insert((q.until, Self::order(&q)));
            }
            _ => {}
        }
        s.pods.insert(uid, (q, place));
    }

    fn gated(p: &PodInfo) -> bool {
        p.spec()
            .scheduling_gates
            .as_ref()
            .is_some_and(|g| !g.is_empty())
    }

    /// A pod without a node, new or changed. A change of what it asks for may
    /// help it; a change of its status does not.
    pub fn upsert(&self, info: Arc<PodInfo>) {
        let mut s = self.lock();
        let gated = Self::gated(&info);
        match s.pods.get(&info.uid).cloned() {
            None => {
                let now = Instant::now();
                let q = Queued {
                    info,
                    since: now,
                    tried: 0,
                    errors: 0,
                    until: now,
                    rejected_by: BTreeSet::new(),
                };
                Self::put(&mut s, q, if gated { Place::Gated } else { Place::Active });
            }
            Some((q, Place::Working)) => {
                s.pods
                    .insert(info.uid.clone(), (Queued { info, ..q }, Place::Working));
            }
            Some((q, place)) => {
                let changed = q.info.pod.spec != info.pod.spec || q.info.labels != info.labels;
                Self::unlink(&mut s, &info.uid);
                let q = Queued { info, ..q };
                s.pods.remove(&q.info.uid);
                let place = match (place, gated) {
                    (_, true) => Place::Gated,
                    (Place::Gated, false) => Place::Active,
                    (Place::Aside, false) if changed => {
                        if q.until > Instant::now() {
                            Place::Backoff
                        } else {
                            Place::Active
                        }
                    }
                    (p, false) => p,
                };
                Self::put(&mut s, q, place);
            }
        }
        drop(s);
        self.wake.notify_one();
    }

    /// The pod is gone or has a node.
    pub fn remove(&self, uid: &str) {
        let mut s = self.lock();
        Self::unlink(&mut s, uid);
        s.pods.remove(uid);
    }

    /// The next pod. When none is ready, one that only pauses after "no node
    /// fits" is taken early; one that pauses after an error is not.
    pub async fn next(&self) -> Option<Queued> {
        loop {
            let wait = {
                let mut s = self.lock();
                if s.closed {
                    return None;
                }
                let now = Instant::now();
                while let Some((until, o)) = s.backoff.first().cloned().filter(|b| b.0 <= now) {
                    s.backoff.remove(&(until, o.clone()));
                    s.active.insert(o.clone());
                    if let Some(p) = s.pods.get_mut(&o.2) {
                        p.1 = Place::Active;
                    }
                }
                let early = || {
                    let mut b = s.backoff.iter();
                    b.find(|(_, o)| s.pods.get(&o.2).is_some_and(|p| p.0.errors == 0))
                        .map(|(_, o)| o.clone())
                };
                match s.active.first().cloned().or_else(early) {
                    Some(o) => {
                        let Some((q, _)) = s.pods.get(&o.2).cloned() else {
                            continue;
                        };
                        Self::put(&mut s, q.clone(), Place::Working);
                        let at = s.next;
                        s.working.insert(o.2, at);
                        return Some(q);
                    }
                    None => s.backoff.first().map(|b| b.0),
                }
            };
            match wait {
                Some(at) => tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep_until(at) => {}
                },
                None => self.wake.notified().await,
            }
        }
    }

    fn finish(s: &mut State<E>, uid: &str) -> Option<u64> {
        let from = s.working.remove(uid)?;
        match s.working.values().min().copied() {
            None => s.events.clear(),
            Some(oldest) => s.events = s.events.split_off(&oldest),
        }
        Some(from)
    }

    /// The pod has its node.
    pub fn done(&self, uid: &str) {
        let mut s = self.lock();
        Self::finish(&mut s, uid);
        if s.pods.get(uid).is_some_and(|p| p.1 == Place::Working) {
            s.pods.remove(uid);
        }
    }

    /// No node was found for the pod (`by` names who said no), or something
    /// failed (`by` is empty). It is tried again when something happens that
    /// `helps`, also when that happened while it was being worked on.
    pub fn put_back(
        &self,
        q: Queued,
        by: BTreeSet<&'static str>,
        helps: impl Fn(&PodInfo, &BTreeSet<&'static str>, &E) -> bool,
    ) {
        let mut s = self.lock();
        let uid = q.info.uid.clone();
        // What came since, before the events are thrown away.
        let from = s.working.get(&uid).copied().unwrap_or(u64::MAX);
        let error = by.is_empty();
        let info = match s.pods.get(&uid) {
            Some((now, Place::Working)) => now.info.clone(),
            // It was deleted, or has a node, or came again meanwhile.
            _ => {
                Self::finish(&mut s, &uid);
                return;
            }
        };
        let changed = info.pod.spec != q.info.pod.spec || info.labels != q.info.labels;
        let helped = error || changed || s.events.range(from..).any(|(_, e)| helps(&info, &by, e));
        Self::finish(&mut s, &uid);
        let (tried, errors) = if error {
            (q.tried, q.errors + 1)
        } else {
            (q.tried + 1, 0)
        };
        let now = Instant::now();
        let shift = if error { errors } else { tried } - 1;
        let pause = self
            .first
            .saturating_mul(1u32.checked_shl(shift).unwrap_or(u32::MAX));
        let q = Queued {
            info,
            since: now,
            tried,
            errors,
            until: now + pause.min(self.longest),
            rejected_by: by,
        };
        Self::put(
            &mut s,
            q,
            if helped { Place::Backoff } else { Place::Aside },
        );
        drop(s);
        self.wake.notify_one();
    }

    /// Something happened in the cluster. The pods it `helps` are tried again.
    pub fn happened(&self, e: E, helps: impl Fn(&PodInfo, &BTreeSet<&'static str>, &E) -> bool) {
        let mut s = self.lock();
        let now = Instant::now();
        let moved: Vec<Queued> = s
            .pods
            .values()
            .filter(|(q, p)| {
                *p == Place::Aside
                    && (q.rejected_by.is_empty() || helps(&q.info, &q.rejected_by, &e))
            })
            .map(|(q, _)| q.clone())
            .collect();
        for q in moved {
            let place = if q.until > now {
                Place::Backoff
            } else {
                Place::Active
            };
            Self::put(&mut s, q, place);
        }
        if !s.working.is_empty() {
            let at = s.next;
            s.next += 1;
            s.events.insert(at, e);
        }
        drop(s);
        self.wake.notify_one();
    }

    /// Tries a pod again now.
    pub fn activate(&self, uid: &str) {
        let mut s = self.lock();
        if let Some((q, Place::Aside | Place::Backoff)) = s.pods.get(uid).cloned() {
            Self::put(&mut s, q, Place::Active);
        }
        drop(s);
        self.wake.notify_one();
    }

    /// Nobody waits for ever: what was put aside longer ago than `age` is
    /// tried again.
    pub fn flush(&self, age: Duration) {
        let mut s = self.lock();
        let old: Vec<Queued> = s
            .pods
            .values()
            .filter(|(q, p)| *p == Place::Aside && q.since.elapsed() > age)
            .map(|(q, _)| q.clone())
            .collect();
        for q in old {
            Self::put(&mut s, q, Place::Active);
        }
        drop(s);
        self.wake.notify_one();
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_one();
    }

    pub fn len(&self) -> usize {
        self.lock().pods.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
