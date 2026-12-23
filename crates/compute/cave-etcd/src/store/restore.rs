// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Filling a store from the disk.
//!
//! These put back what a snapshot and a log hold: the keys with the revisions
//! and versions they had, so that the numbers go on where they were. Nobody who
//! watches is told, so they are for a store that is not in use yet, and never
//! for a change.

use super::{make_delete_kv, KvStore};
use crate::models::{EventType, KeyValue};
use std::sync::atomic::Ordering;

impl KvStore {
    /// Puts back a key as it was saved.
    pub fn restore_key(&self, kv: KeyValue) {
        self.current.insert(kv.key.clone(), kv.clone());
        self.restore_event(EventType::Put, kv);
    }

    /// Repeats a put that had this revision.
    pub fn restore_put(&self, key: &[u8], value: &[u8], revision: u64) {
        let before = self.current.get(key);
        let before = before.map(|kv| (kv.create_revision, kv.version));
        let (create_revision, version) = before.unwrap_or((revision, 0));
        self.restore_key(KeyValue {
            key: key.to_vec(),
            value: value.to_vec(),
            create_revision,
            mod_revision: revision,
            version: version + 1,
            lease: None,
        });
    }

    /// Repeats the deletion of a key at this revision.
    pub fn restore_deletion(&self, key: &[u8], revision: u64) {
        if let Some((_, kv)) = self.current.remove(key) {
            self.restore_event(EventType::Delete, make_delete_kv(&kv, revision));
        }
        self.continue_after(revision);
    }

    fn restore_event(&self, event_type: EventType, kv: KeyValue) {
        let revision = kv.mod_revision;
        self.index_push(&kv.key, revision);
        if let Ok(mut history) = self.history.write() {
            history.insert(revision, (kv.key.clone(), event_type, kv));
        }
        self.continue_after(revision);
    }

    /// The revision of the last put of a key that is there.
    pub fn revision_of(&self, key: &[u8]) -> Option<u64> {
        self.current.get(key).map(|kv| kv.mod_revision)
    }

    /// The next change comes after `revision`, if it does not already.
    pub fn continue_after(&self, revision: u64) {
        self.revision.fetch_max(revision, Ordering::SeqCst);
    }

    /// Nothing is known about what was before `revision`, like after a
    /// compaction.
    pub(crate) fn begins_at(&self, revision: u64) {
        self.compacted_revision
            .fetch_max(revision, Ordering::SeqCst);
    }
}
