// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Filling a store from the disk.
//!
//! These put back what a snapshot and a log hold: the keys with the revisions
//! and versions they had, so that the numbers go on where they were. Nobody who
//! watches is told, so they are for a store that is not in use yet, and never
//! for a change.

use super::KvStore;
use crate::cindex::ConsistentEntry;
use crate::models::{KeyValue, Lease};
use crate::mvcc::Mvcc;
use std::sync::PoisonError;

impl KvStore {
    /// Puts back a key as it was saved.
    pub fn restore_key(&self, kv: KeyValue) {
        self.fill(|keys| keys.restore(kv));
    }

    /// Repeats a put that had this revision.
    pub fn restore_put(&self, key: &[u8], value: &[u8], revision: u64) {
        self.fill(|keys| {
            let next = keys.next_in(revision);
            keys.put(next, key, value.to_vec(), None);
        });
    }

    /// Repeats the deletion of a key at this revision.
    pub fn restore_deletion(&self, key: &[u8], revision: u64) {
        self.fill(|keys| {
            let next = keys.next_in(revision);
            keys.delete(next, key);
            keys.revision = keys.revision.max(revision);
        });
    }

    /// Puts back a lease. Its whole time is ahead of it again.
    pub fn restore_lease(&self, id: i64, ttl: i64) {
        self.add_lease(Lease {
            id,
            ttl,
            granted_at: chrono::Utc::now(),
            keys: Vec::new(),
        });
    }

    /// Repeats the end of a lease. Its keys go by themselves.
    pub fn restore_end_of_lease(&self, id: i64) {
        self.leases.remove(&id);
        self.lease_clock.remove(&id);
    }

    /// Attaches a key to a lease, as it was after its last put.
    pub fn restore_attachment(&self, key: &[u8], lease: i64) {
        self.fill(|keys| keys.attach(key, Some(lease)));
    }

    /// The store has everything up to this entry of the log of Raft.
    pub fn restore_carried_out(&self, entry: ConsistentEntry) {
        self.carried_out_lock().0 = entry;
    }

    /// For the end: a key whose lease is not known has none.
    pub fn forget_unknown_leases(&self) {
        self.fill(|keys| {
            let unknown = keys.leases().filter(|id| !self.leases.contains_key(id));
            let unknown: Vec<i64> = unknown.collect();
            for id in unknown {
                let keys_of_it: Vec<Vec<u8>> = keys.keys_of_lease(id).cloned().collect();
                for key in keys_of_it {
                    keys.attach(&key, None);
                }
            }
        });
    }

    /// The next change comes after `revision`, if it does not already.
    pub fn continue_after(&self, revision: u64) {
        self.fill(|keys| keys.revision = keys.revision.max(revision));
    }

    /// Nothing is known about what was before `revision`, like after a
    /// compaction.
    pub(crate) fn begins_at(&self, revision: u64) {
        self.fill(|keys| keys.compacted = keys.compacted.max(revision));
    }

    /// `op` puts something back; the last revision is that of the last change.
    fn fill(&self, op: impl FnOnce(&mut Mvcc)) {
        let _writer = self.writer();
        let revision = {
            let mut keys = self.keys.write().unwrap_or_else(PoisonError::into_inner);
            op(&mut keys);
            let last = keys.last_change();
            keys.revision = keys.revision.max(last);
            keys.revision
        };
        self.is_kept_up_to(revision);
    }
}
