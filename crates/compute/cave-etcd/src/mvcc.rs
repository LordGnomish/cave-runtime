// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The keys and what they were before.
//!
//! What etcd has in its `key` bucket and in the index over it
//! (`server/storage/mvcc` of etcd, Apache-2.0): a revision is one
//! request that changed something, and the changes within it are numbered from
//! 0. Everything is behind one lock, so whoever reads sees whole revisions.

use crate::models::{EventType, KeyValue};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::Arc;

/// A change: the revision, and its number within that.
pub(crate) type Rev = (u64, u64);

/// The keys from `key` to `end`, which is not in it; without an end, one key.
/// An end of `\0` is none: the range goes on to the last key there is.
#[derive(Clone, Copy)]
pub(crate) struct Keys<'a> {
    pub key: &'a [u8],
    pub end: Option<&'a [u8]>,
}

impl<'a> Keys<'a> {
    /// As a request has it, where an empty end is none.
    pub fn new(key: &'a [u8], end: &'a [u8]) -> Self {
        let end = Some(end).filter(|end| !end.is_empty());
        Self { key, end }
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        match self.end {
            None => key == self.key,
            Some(end) => key >= self.key && (end == b"\0" || key < end),
        }
    }

    /// Those of a map. `BTreeMap::range` panics where the end is before the
    /// start; here such a range is empty.
    fn of<'m, T>(
        &self,
        map: &'m BTreeMap<Vec<u8>, T>,
    ) -> impl Iterator<Item = (&'m Vec<u8>, &'m T)> {
        let bounds = match self.end {
            None => Some((Bound::Included(self.key), Bound::Included(self.key))),
            Some(b"\0") => Some((Bound::Included(self.key), Bound::Unbounded)),
            Some(end) if end > self.key => Some((Bound::Included(self.key), Bound::Excluded(end))),
            Some(_) => None,
        };
        let range = bounds.map(|bounds| map.range::<[u8], _>(bounds));
        range.into_iter().flatten()
    }
}

/// One entry of the history. A delete has the revisions the key had, and the
/// one it was deleted in as `mod_revision`.
#[derive(Clone)]
pub(crate) struct Entry {
    pub event_type: EventType,
    pub kv: Arc<KeyValue>,
}

impl Entry {
    pub fn is_delete(&self) -> bool {
        matches!(self.event_type, EventType::Delete)
    }

    /// About what it takes to keep it.
    fn size(&self) -> u64 {
        (self.kv.key.len() + self.kv.value.len() + 64) as u64
    }
}

#[derive(Default)]
pub(crate) struct Mvcc {
    /// The last revision.
    pub revision: u64,
    /// The first one that can still be read.
    pub compacted: u64,
    live: BTreeMap<Vec<u8>, Arc<KeyValue>>,
    index: BTreeMap<Vec<u8>, Vec<Rev>>,
    history: BTreeMap<Rev, Entry>,
    by_lease: HashMap<i64, BTreeSet<Vec<u8>>>,
    size: u64,
}

impl Mvcc {
    pub fn starting_at(revision: u64) -> Self {
        Self {
            revision,
            ..Self::default()
        }
    }

    /// The keys as they are now.
    pub fn live<'a>(&'a self, keys: Keys<'a>) -> impl Iterator<Item = &'a Arc<KeyValue>> {
        keys.of(&self.live).map(|(_, kv)| kv)
    }

    /// How many keys there are now.
    pub fn count(&self) -> usize {
        self.live.len()
    }

    pub fn get(&self, key: &[u8]) -> Option<&Arc<KeyValue>> {
        self.live.get(key)
    }

    pub fn all_live(&self) -> impl Iterator<Item = &Arc<KeyValue>> {
        self.live.values()
    }

    /// The keys as they were in a revision.
    pub fn at<'a>(
        &'a self,
        keys: Keys<'a>,
        revision: u64,
    ) -> impl Iterator<Item = &'a Arc<KeyValue>> {
        let index = keys.of(&self.index);
        index.filter_map(move |(_, revs)| {
            let until = revs.partition_point(|(main, _)| *main <= revision);
            let entry = self.history.get(revs[..until].last()?)?;
            (!entry.is_delete()).then_some(&entry.kv)
        })
    }

    /// How many keys there are or were.
    pub fn known(&self, keys: Keys) -> usize {
        keys.of(&self.index).count()
    }

    /// The put that gives a key its value in a revision (`keyIndex.keep`). One
    /// in the revision of a delete of the same key is none.
    fn kept(&self, revs: &[Rev], revision: u64) -> Option<Rev> {
        let until = revs.partition_point(|(main, _)| *main <= revision);
        let is_delete = |rev: &Rev| self.history.get(rev).is_none_or(Entry::is_delete);
        let mut newest = revs[..until].iter().rev();
        let last = newest.next().filter(|rev| !is_delete(rev))?;
        let mut same = newest.take_while(|(main, _)| *main == revision);
        (!same.any(is_delete)).then_some(*last)
    }

    /// Whether there is a key that has something kept.
    pub fn has_kept(&self, revision: u64) -> bool {
        let mut keys = self.index.values();
        keys.any(|revs| self.kept(revs, revision).is_some())
    }

    pub fn is_kept(&self, rev: Rev, key: &[u8], revision: u64) -> bool {
        let revs = self.index.get(key);
        revs.is_some_and(|revs| self.kept(revs, revision) == Some(rev))
    }

    /// The changes from a revision on, oldest first.
    pub fn since(&self, revision: u64) -> impl Iterator<Item = &Entry> {
        self.history.range((revision, 0)..).map(|(_, entry)| entry)
    }

    /// Every change there is, with its number.
    pub fn history(&self) -> impl Iterator<Item = (&Rev, &Entry)> {
        self.history.iter()
    }

    /// The keys that are attached to a lease.
    pub fn keys_of_lease(&self, lease: i64) -> impl Iterator<Item = &Vec<u8>> {
        self.by_lease.get(&lease).into_iter().flatten()
    }

    /// The revisions in which a key was changed.
    pub fn revisions_of(&self, key: &[u8]) -> Vec<u64> {
        let revs = self.index.get(key).into_iter().flatten();
        revs.map(|(main, _)| *main).collect()
    }

    /// About how much there is, the history included.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Writes a key. Returns it, and what it was before.
    pub fn put(
        &mut self,
        rev: Rev,
        key: &[u8],
        value: Vec<u8>,
        lease: Option<i64>,
    ) -> (Arc<KeyValue>, Option<Arc<KeyValue>>) {
        let before = self.live.get(key).cloned();
        let kv = Arc::new(KeyValue {
            key: key.to_vec(),
            value,
            create_revision: before.as_ref().map_or(rev.0, |kv| kv.create_revision),
            mod_revision: rev.0,
            version: before.as_ref().map_or(1, |kv| kv.version + 1),
            lease,
        });
        self.keep(rev, EventType::Put, kv.clone());
        (kv, before)
    }

    /// Deletes a key that there is. Returns the change, and what the key was.
    pub fn delete(&mut self, rev: Rev, key: &[u8]) -> Option<(Arc<KeyValue>, Arc<KeyValue>)> {
        let before = self.live.get(key)?.clone();
        let kv = Arc::new(KeyValue {
            key: key.to_vec(),
            value: Vec::new(),
            create_revision: before.create_revision,
            mod_revision: rev.0,
            version: 0,
            lease: None,
        });
        self.keep(rev, EventType::Delete, kv.clone());
        Some((kv, before))
    }

    fn keep(&mut self, rev: Rev, event_type: EventType, kv: Arc<KeyValue>) {
        let key = &kv.key;
        let before = match event_type {
            EventType::Put => self.live.insert(key.clone(), kv.clone()),
            EventType::Delete => self.live.remove(key),
        };
        let lease = before.and_then(|kv| kv.lease);
        self.detach(&kv.key, lease.filter(|lease| kv.lease != Some(*lease)));
        let key = &kv.key;
        if let Some(lease) = kv.lease {
            self.by_lease.entry(lease).or_default().insert(key.clone());
        }
        self.index.entry(key.clone()).or_default().push(rev);
        let entry = Entry { event_type, kv };
        self.size += entry.size();
        self.history.insert(rev, entry);
    }

    /// Puts back a key as it was saved. Those of one revision are numbered in
    /// the order they come in.
    pub fn restore(&mut self, kv: KeyValue) {
        let next = self.next_in(kv.mod_revision);
        self.keep(next, EventType::Put, Arc::new(kv));
    }

    /// Changes the lease of a key, and nothing else about it. For a store that
    /// is put back.
    pub fn attach(&mut self, key: &[u8], lease: Option<i64>) {
        let Some(before) = self.live.get(key) else {
            return;
        };
        let kv = Arc::new(KeyValue {
            lease,
            ..KeyValue::clone(before)
        });
        let lease_before = before.lease;
        self.detach(key, lease_before);
        if let Some(lease) = lease {
            self.by_lease.entry(lease).or_default().insert(key.to_vec());
        }
        let last = self.index.get(key).and_then(|revs| revs.last());
        if let Some(entry) = last.and_then(|rev| self.history.get_mut(rev)) {
            entry.kv = kv.clone();
        }
        self.live.insert(key.to_vec(), kv);
    }

    fn detach(&mut self, key: &[u8], lease: Option<i64>) {
        let Some(lease) = lease else {
            return;
        };
        if let Some(keys) = self.by_lease.get_mut(&lease) {
            keys.remove(key);
            if keys.is_empty() {
                self.by_lease.remove(&lease);
            }
        }
    }

    /// The leases that keys are attached to.
    pub fn leases(&self) -> impl Iterator<Item = i64> + '_ {
        self.by_lease.keys().copied()
    }

    /// The number of the next change in a revision that is put back.
    pub fn next_in(&self, main: u64) -> Rev {
        let changes = self.history.range((main, 0)..=(main, u64::MAX));
        (main, changes.last().map_or(0, |((_, sub), _)| sub + 1))
    }

    /// The revision of the last change there is, 0 if there is none.
    pub fn last_change(&self) -> u64 {
        let last = self.history.last_key_value();
        last.map_or(0, |((main, _), _)| *main)
    }

    /// Drops what nobody can ask for any more, once `revision` is the first
    /// that can be read: a key keeps the value it had then
    /// (`keyIndex.compact`). A delete in that very revision stays, for a watch
    /// that starts there.
    pub fn compact(&mut self, revision: u64) {
        self.compacted = revision;
        let old = self.history.range(..=(revision, u64::MAX));
        let keys: BTreeSet<Vec<u8>> = old.map(|(_, entry)| entry.kv.key.clone()).collect();
        for key in keys {
            let Some(revs) = self.index.get_mut(&key) else {
                continue;
            };
            let until = revs.partition_point(|(main, _)| *main <= revision);
            let newest = until.checked_sub(1).map(|newest| revs[newest]);
            let entry = newest.and_then(|rev| self.history.get(&rev));
            let is_gone = entry.is_some_and(|entry| entry.is_delete())
                && newest.is_some_and(|(main, _)| main < revision);
            let gone: Vec<Rev> = revs.drain(..until - usize::from(!is_gone)).collect();
            if revs.is_empty() {
                self.index.remove(&key);
            }
            for rev in gone {
                if let Some(entry) = self.history.remove(&rev) {
                    self.size -= entry.size();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values<'a>(kvs: impl Iterator<Item = &'a Arc<KeyValue>>) -> Vec<String> {
        kvs.map(|kv| kv.value_str()).collect()
    }

    fn all() -> Keys<'static> {
        Keys::new(b"\0", b"\0")
    }

    /// A key that nobody has written since keeps its value when what is older
    /// goes, and one that was deleted before goes with it.
    #[test]
    fn a_compaction_keeps_what_every_key_had_then() {
        let mut keys = Mvcc::starting_at(1);
        keys.put((2, 0), b"a", b"old".to_vec(), None);
        keys.put((3, 0), b"b", b"1".to_vec(), None);
        keys.put((4, 0), b"b", b"2".to_vec(), None);
        keys.put((5, 0), b"c", b"gone".to_vec(), None);
        keys.delete((6, 0), b"c");
        keys.delete((7, 0), b"b");
        keys.put((8, 0), b"b", b"3".to_vec(), None);
        keys.compact(7);
        assert_eq!(values(keys.at(all(), 7)), ["old"]);
        assert_eq!(values(keys.at(all(), 8)), ["old", "3"]);
        assert_eq!(keys.revisions_of(b"c"), [0; 0]);
        // The delete in the revision that can still be read.
        let since: Vec<_> = keys
            .since(7)
            .map(|e| (e.kv.mod_revision, e.is_delete()))
            .collect();
        assert_eq!(since, [(7, true), (8, false)]);
        keys.compact(8);
        assert_eq!(
            keys.history().map(|(rev, _)| *rev).collect::<Vec<_>>(),
            [(2, 0), (8, 0)]
        );
        assert_eq!(keys.size(), 3 + 1 + 1 + 1 + 2 * 64);
    }

    #[test]
    fn a_range_that_ends_before_it_starts_is_empty() {
        let mut keys = Mvcc::starting_at(1);
        keys.put((2, 0), b"b", b"1".to_vec(), None);
        for end in [b"a".as_slice(), b"b"] {
            let range = Keys::new(b"b", end);
            assert!(!range.contains(b"b"));
            assert_eq!(keys.live(range).count(), 0);
        }
        assert_eq!(keys.live(Keys::new(b"b", b"")).count(), 1);
    }

    #[test]
    fn a_key_is_attached_to_the_lease_it_was_last_written_with() {
        let mut keys = Mvcc::starting_at(1);
        keys.put((2, 0), b"\xff", b"1".to_vec(), Some(7));
        assert_eq!(keys.keys_of_lease(7).collect::<Vec<_>>(), [b"\xff"]);
        keys.put((3, 0), b"\xff", b"2".to_vec(), Some(8));
        assert_eq!(keys.keys_of_lease(7).count(), 0);
        keys.put((4, 0), b"\xff", b"3".to_vec(), Some(8));
        assert_eq!(keys.keys_of_lease(8).count(), 1);
        keys.delete((5, 0), b"\xff");
        assert_eq!(keys.keys_of_lease(8).count(), 0);
    }
}
