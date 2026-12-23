// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The work queue of `client-go`: a key waits in it once, a key that is being
//! worked on is not given out again before its worker is done, a key can be
//! added for later, and failures are repeated after longer and longer pauses.

use futures::FutureExt;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::Hash;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const FIRST: Duration = Duration::from_millis(5);
const LONGEST: Duration = Duration::from_secs(1000);
const A_YEAR: Duration = Duration::from_secs(365 * 24 * 3600);

struct State<K> {
    ready: VecDeque<K>,
    dirty: HashSet<K>,
    working: HashSet<K>,
    later: BTreeSet<(Instant, u64)>,
    later_keys: HashMap<K, (Instant, u64)>,
    by_id: HashMap<u64, K>,
    failures: HashMap<K, u32>,
    next: u64,
    closed: bool,
}

/// See the module.
pub struct WorkQueue<K> {
    state: Mutex<State<K>>,
    wake: Notify,
}

impl<K: Clone + Eq + Hash> Default for WorkQueue<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Clone + Eq + Hash> WorkQueue<K> {
    pub fn new() -> Self {
        WorkQueue {
            state: Mutex::new(State {
                ready: VecDeque::new(),
                dirty: HashSet::new(),
                working: HashSet::new(),
                later: BTreeSet::new(),
                later_keys: HashMap::new(),
                by_id: HashMap::new(),
                failures: HashMap::new(),
                next: 0,
                closed: false,
            }),
            wake: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<K>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(s: &mut State<K>, key: K) {
        if s.closed || !s.dirty.insert(key.clone()) {
            return;
        }
        if !s.working.contains(&key) {
            s.ready.push_back(key);
        }
    }

    pub fn add(&self, key: K) {
        Self::push(&mut self.lock(), key);
        self.wake.notify_one();
    }

    /// Adds the key after `delay`, at most a year. Of two times for one key the earlier wins.
    pub fn add_after(&self, key: K, delay: Duration) {
        if delay.is_zero() {
            return self.add(key);
        }
        {
            let mut s = self.lock();
            let at = Instant::now() + delay.min(A_YEAR);
            if let Some(old) = s.later_keys.get(&key).copied() {
                if old.0 <= at {
                    return;
                }
                s.later.remove(&old);
                s.by_id.remove(&old.1);
            }
            s.next += 1;
            let entry = (at, s.next);
            s.later.insert(entry);
            s.by_id.insert(entry.1, key.clone());
            s.later_keys.insert(key, entry);
        }
        self.wake.notify_one();
    }

    /// Adds a key that failed, after a pause that doubles with each failure.
    pub fn retry(&self, key: K) -> Duration {
        let n = {
            let mut s = self.lock();
            let n = s.failures.entry(key.clone()).or_insert(0);
            *n += 1;
            *n - 1
        };
        let delay = FIRST
            .saturating_mul(1u32.checked_shl(n).unwrap_or(u32::MAX))
            .min(LONGEST);
        self.add_after(key, delay);
        delay
    }

    /// How often the key failed since it was forgotten.
    pub fn failures(&self, key: &K) -> u32 {
        self.lock().failures.get(key).copied().unwrap_or(0)
    }

    pub fn forget(&self, key: &K) {
        self.lock().failures.remove(key);
    }

    /// The next key, or `None` when the queue is closed. The caller says
    /// [`done`](Self::done) when it has worked on it.
    pub async fn get(&self) -> Option<K> {
        loop {
            let next = {
                let mut s = self.lock();
                let now = Instant::now();
                while let Some(first) = s.later.first().copied().filter(|f| f.0 <= now) {
                    s.later.remove(&first);
                    if let Some(k) = s.by_id.remove(&first.1) {
                        s.later_keys.remove(&k);
                        Self::push(&mut s, k);
                    }
                }
                if s.closed {
                    drop(s);
                    self.wake.notify_one();
                    return None;
                }
                if let Some(k) = s.ready.pop_front() {
                    s.dirty.remove(&k);
                    s.working.insert(k.clone());
                    let more = !s.ready.is_empty() || !s.later.is_empty();
                    drop(s);
                    if more {
                        self.wake.notify_one();
                    }
                    return Some(k);
                }
                s.later.first().map(|f| f.0)
            };
            match next {
                Some(at) => tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep_until(at) => {}
                },
                None => self.wake.notified().await,
            }
        }
    }

    pub fn done(&self, key: &K) {
        let mut s = self.lock();
        s.working.remove(key);
        if s.dirty.contains(key) {
            s.ready.push_back(key.clone());
            drop(s);
            self.wake.notify_one();
        }
    }

    /// Keys that wait for a worker.
    pub fn len(&self) -> usize {
        self.lock().ready.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ends every worker after the key it is on.
    pub fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_one();
    }
}

impl<K> WorkQueue<K>
where
    K: Clone + Eq + Hash + Send + Sync + std::fmt::Debug + 'static,
{
    /// Runs `workers` workers until `stop`. A key whose work fails is tried
    /// again after a pause.
    pub async fn work<F, Fut, E>(
        self: Arc<Self>,
        name: &'static str,
        workers: usize,
        stop: CancellationToken,
        f: F,
    ) where
        F: Fn(K) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: std::fmt::Display + Send + 'static,
    {
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..workers {
            let (q, f) = (self.clone(), f.clone());
            set.spawn(async move {
                while let Some(key) = q.get().await {
                    // One key that goes wrong must not take the worker along.
                    let one = AssertUnwindSafe(async { f(key.clone()).await });
                    match one.catch_unwind().await {
                        Ok(Ok(())) => q.forget(&key),
                        Ok(Err(e)) => {
                            let pause = q.retry(key.clone());
                            tracing::debug!(%name, ?key, ?pause, error = %e, "again later");
                        }
                        Err(_) => {
                            let pause = q.retry(key.clone());
                            tracing::error!(%name, ?key, ?pause, "the work panicked, again later");
                        }
                    }
                    q.done(&key);
                }
            });
        }
        stop.cancelled().await;
        self.close();
        set.shutdown().await;
    }
}
