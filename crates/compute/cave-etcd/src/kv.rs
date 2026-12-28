// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a request does to the keys.
//!
//! It is what etcd does (`server/etcdserver/txn` and
//! `server/storage/mvcc/kvstore_txn.go`, Apache-2.0), on etcd's own messages.
//! The requests of the HTTP routes are turned into them. One request is one
//! revision, however many keys it changes, and none if it changes nothing.

use crate::error::{EtcdError, EtcdResult};
use crate::metrics::Operations;
use crate::models::{self, EventType, KeyValue, WatchEvent};
use crate::mvcc::{Entry, Keys, Mvcc, Rev};
use crate::pb;
use crate::pb::request_op::Request;
use crate::pb::response_op::Response;
use crate::store::KvStore;
use prost::Message;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError, RwLockWriteGuard};

// ── Reading ────────────────────────────────────────────────────────────────

fn number(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

pub(crate) fn key_value(kv: &KeyValue) -> pb::KeyValue {
    pb::KeyValue {
        value: kv.value.clone(),
        ..without_value(kv)
    }
}

fn without_value(kv: &KeyValue) -> pb::KeyValue {
    pb::KeyValue {
        key: kv.key.clone(),
        create_revision: number(kv.create_revision),
        mod_revision: number(kv.mod_revision),
        version: number(kv.version),
        value: Vec::new(),
        lease: kv.lease.unwrap_or(0),
    }
}

/// `revision.go`: the key of a change in etcd's database.
pub(crate) fn revision_key((main, sub): Rev, is_delete: bool) -> Vec<u8> {
    let mut key = [&main.to_be_bytes()[..], b"_", &sub.to_be_bytes()].concat();
    if is_delete {
        key.push(b't');
    }
    key
}

/// A change as etcd stores it. Of a delete, there is only the key.
pub(crate) fn stored(rev: Rev, entry: &Entry) -> (Vec<u8>, Vec<u8>) {
    let is_delete = matches!(entry.event_type, EventType::Delete);
    let kv = if is_delete {
        pb::KeyValue {
            key: entry.kv.key.clone(),
            ..Default::default()
        }
    } else {
        key_value(&entry.kv)
    };
    (revision_key(rev, is_delete), kv.encode_to_vec())
}

/// The header of an answer within a transaction, which has nothing else.
fn at_revision(revision: u64) -> Option<pb::ResponseHeader> {
    Some(pb::ResponseHeader {
        revision: number(revision),
        ..Default::default()
    })
}

/// The revision a range is read at, which there has to be.
fn revision_of(keys: &Mvcc, now: u64, req: &pb::RangeRequest) -> EtcdResult<u64> {
    let revision = match u64::try_from(req.revision) {
        Err(_) | Ok(0) => now,
        Ok(revision) => revision,
    };
    if revision > now {
        return Err(EtcdError::CompactionFutureRevision {
            requested: revision,
            current: now,
        });
    }
    if revision < keys.compacted {
        return Err(EtcdError::RevisionCompacted {
            requested: revision,
            compacted: keys.compacted,
        });
    }
    Ok(revision)
}

/// `executeRange`, while the last revision is `now`.
pub(crate) fn range(
    keys: &Mvcc,
    now: u64,
    req: &pb::RangeRequest,
) -> EtcdResult<pb::RangeResponse> {
    execute_range(keys, now, req, true)
}

/// Without `with_total`, the keys behind the limit are not counted.
fn execute_range(
    keys: &Mvcc,
    now: u64,
    req: &pb::RangeRequest,
    with_total: bool,
) -> EtcdResult<pb::RangeResponse> {
    let (kvs, mut resp) = found(keys, now, req, with_total)?;
    let copy = |kv: &Arc<KeyValue>| match req.keys_only {
        true => pb::KeyValue {
            // `FastKeysOnly`: the index of etcd does not have the leases, and it
            // looks further only to sort by value.
            lease: match req.sort_target() {
                pb::range_request::SortTarget::Value => kv.lease.unwrap_or(0),
                _ => 0,
            },
            ..without_value(kv)
        },
        false => key_value(kv),
    };
    resp.kvs = kvs.into_iter().map(copy).collect();
    Ok(resp)
}

/// What a range answers with, and the rest of the answer.
fn found<'a>(
    keys: &'a Mvcc,
    now: u64,
    req: &'a pb::RangeRequest,
    with_total: bool,
) -> EtcdResult<(Vec<&'a Arc<KeyValue>>, pb::RangeResponse)> {
    let revision = revision_of(keys, now, req)?;
    let wanted = Keys::new(&req.key, &req.range_end);
    let found: Box<dyn Iterator<Item = &Arc<KeyValue>>> = if revision == now {
        Box::new(keys.live(wanted))
    } else {
        Box::new(keys.at(wanted, revision))
    };
    let mut resp = pb::RangeResponse {
        header: at_revision(now),
        ..Default::default()
    };
    if req.count_only {
        resp.count = found.count() as i64;
        return Ok((Vec::new(), resp));
    }

    let limit = usize::try_from(req.limit).ok().filter(|limit| *limit > 0);
    let revisions = |least: i64, most: i64, revision: u64| {
        (least == 0 || number(revision) >= least) && (most == 0 || number(revision) <= most)
    };
    // The first ones are enough where nobody asked for another order
    // (`rangeLimit`). They are sorted if the target is not the key.
    let enough = limit.filter(|_| is_default_ordering(req) && !has_revision_filters(req));
    let mut kvs: Vec<&Arc<KeyValue>> = Vec::new();
    for kv in found {
        let has_enough = enough.is_some_and(|limit| kvs.len() > limit);
        if has_enough && !with_total {
            break;
        }
        // The filters do not change the count (`rr.Count`).
        resp.count += 1;
        if !has_enough
            && revisions(req.min_mod_revision, req.max_mod_revision, kv.mod_revision)
            && revisions(
                req.min_create_revision,
                req.max_create_revision,
                kv.create_revision,
            )
        {
            kvs.push(kv);
        }
    }
    sort(&mut kvs, req);
    if let Some(limit) = limit {
        resp.more = kvs.len() > limit;
        kvs.truncate(limit);
    }
    Ok((kvs, resp))
}

/// `IsDefaultOrdering`.
pub(crate) fn is_default_ordering(req: &pb::RangeRequest) -> bool {
    use pb::range_request::{SortOrder, SortTarget};
    match req.sort_order() {
        SortOrder::None => true,
        SortOrder::Ascend => req.sort_target() == SortTarget::Key,
        SortOrder::Descend => false,
    }
}

/// `HasRevisionFilters`.
pub(crate) fn has_revision_filters(req: &pb::RangeRequest) -> bool {
    let bounds = [
        req.min_mod_revision,
        req.max_mod_revision,
        req.min_create_revision,
        req.max_create_revision,
    ];
    bounds.iter().any(|bound| *bound != 0)
}

/// `EtcdServer.rangeStream`: a list in parts, each read on its own.
pub(crate) struct Parts {
    /// What the next part is of.
    req: pb::RangeRequest,
    /// The most keys there may be in all parts.
    most: i64,
    so_far: i64,
    /// The last revision when the list began, 0 before.
    began_in: i64,
}

impl Parts {
    /// `initialStreamChunkLimit`.
    const FIRST: i64 = 10;

    pub fn new(mut req: pb::RangeRequest) -> Self {
        let most = if req.limit == 0 { i64::MAX } else { req.limit };
        req.limit = most.min(Self::FIRST);
        Self {
            req,
            most,
            so_far: 0,
            began_in: 0,
        }
    }

    /// Reads a part of about `size` bytes, and says whether it is the last one.
    /// Only that one has a header, and the count of the whole range.
    pub fn next(&mut self, keys: &Mvcc, size: usize) -> EtcdResult<(pb::RangeResponse, bool)> {
        let now = keys.revision;
        let part = execute_range(keys, now, &self.req, false)?;
        if self.req.count_only {
            return Ok((part, true));
        }
        if self.began_in == 0 {
            // What is written later is not in the list.
            self.began_in = number(now);
            if self.req.revision == 0 {
                self.req.revision = self.began_in;
            }
        }
        self.so_far += part.kvs.len() as i64;
        let last = part.kvs.last().filter(|_| part.more);
        let behind = last.map(|kv| [kv.key.as_slice(), b"\0"].concat());
        let read = part.encoded_len();
        let mut part = pb::RangeResponse {
            kvs: part.kvs,
            ..Default::default()
        };
        let is_last = behind.is_none() || self.so_far == self.most;
        if is_last {
            part.header = at_revision(self.began_in.unsigned_abs());
            part.count = self.so_far;
        }
        let Some(behind) = behind else {
            return Ok((part, true));
        };
        self.req.key = behind;
        if is_last {
            part.more = true;
            let rest = pb::RangeRequest {
                count_only: true,
                ..self.req.clone()
            };
            part.count += execute_range(keys, now, &rest, false)?.count;
            return Ok((part, true));
        }
        // `adjustChunkLimit`: half or double where the size is far off.
        let limit = match read {
            read if read < size / 2 => self.req.limit * 2,
            read if read > size * 2 => self.req.limit / 2,
            _ => self.req.limit,
        };
        self.req.limit = limit.max(1).min(self.most - self.so_far);
        Ok((part, false))
    }
}

/// Another target than the key is sorted upwards if nothing is said. Where two
/// are alike, the order of the keys remains.
fn sort(kvs: &mut [&Arc<KeyValue>], req: &pb::RangeRequest) {
    use pb::range_request::{SortOrder, SortTarget};
    let compare = |a: &KeyValue, b: &KeyValue| match req.sort_target() {
        SortTarget::Key => a.key.cmp(&b.key),
        SortTarget::Version => a.version.cmp(&b.version),
        SortTarget::Create => a.create_revision.cmp(&b.create_revision),
        SortTarget::Mod => a.mod_revision.cmp(&b.mod_revision),
        SortTarget::Value => a.value.cmp(&b.value),
    };
    match (req.sort_order(), req.sort_target()) {
        // They come in this order.
        (SortOrder::None | SortOrder::Ascend, SortTarget::Key) => {}
        (SortOrder::Descend, _) => kvs.sort_by(|a, b| compare(b, a)),
        _ => kvs.sort_by(|a, b| compare(a, b)),
    }
}

/// So many bytes of values are enough for one answer to a watch.
const BYTES_AT_ONCE: usize = 1024 * 1024;

/// The changes from a revision on until another one that a watch has asked for,
/// in the order they were made. It stops at the end of a revision after `most` events or
/// [`BYTES_AT_ONCE`]; the second value is the revision to go on from.
pub(crate) fn events(
    keys: &Mvcc,
    watched: Keys,
    from: u64,
    until: u64,
    with_previous: bool,
    most: usize,
) -> (Vec<WatchEvent>, u64) {
    let mut events: Vec<WatchEvent> = Vec::new();
    let mut bytes = 0;
    for entry in keys.since(from) {
        let revision = entry.kv.mod_revision;
        if revision > until {
            break;
        }
        let is_enough = most != usize::MAX && (events.len() >= most || bytes >= BYTES_AT_ONCE);
        if is_enough && events.last().is_some_and(|e| e.kv.mod_revision < revision) {
            return (events, revision);
        }
        if !watched.contains(&entry.kv.key) {
            continue;
        }
        // What a key had before is not known any more once it is compacted.
        let previous = (with_previous && revision > keys.compacted)
            .then(|| keys.at(Keys::new(&entry.kv.key, b""), revision - 1).next())
            .flatten();
        bytes += entry.kv.value.len() + previous.map_or(0, |kv| kv.value.len());
        events.push(WatchEvent {
            event_type: entry.event_type.clone(),
            kv: KeyValue::clone(&entry.kv),
            prev_kv: previous.map(|kv| KeyValue::clone(kv)),
        });
    }
    (events, until + 1)
}

// ── Transactions ───────────────────────────────────────────────────────────

/// So many bytes one transaction may read, or all that there is once if that is
/// more.
const MOST_READ: u64 = 64 * 1024 * 1024;

/// What a transaction may still read.
struct Budget(u64);

impl Budget {
    /// For each key that is looked at, whatever the answer has of it.
    const LOOK: u64 = 8;

    fn spend(&mut self, bytes: u64) -> EtcdResult<()> {
        let left = self.0.checked_sub(bytes);
        self.0 = left.ok_or(EtcdError::RequestTooLarge)?;
        Ok(())
    }
}

/// `applyCompare`: it has to be so for every key there is in the range.
fn compare(keys: &Mvcc, compare: &pb::Compare, budget: &mut Budget) -> EtcdResult<bool> {
    let mut found = keys
        .live(Keys::new(&compare.key, &compare.range_end))
        .peekable();
    if found.peek().is_none() {
        // A key that is not there has version and revisions 0, which makes
        // "create it if it does not exist" possible, and no value at all.
        return Ok(compare.target() != pb::compare::CompareTarget::Value
            && is_so(compare, &pb::KeyValue::default(), b""));
    }
    for kv in found {
        budget.spend(Budget::LOOK)?;
        if !is_so(compare, &without_value(kv), &kv.value) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `compareKV`. A field that is for another target than the one that is named
/// does not count.
fn is_so(compare: &pb::Compare, kv: &pb::KeyValue, own_value: &[u8]) -> bool {
    use pb::compare::{CompareResult, CompareTarget, TargetUnion};
    let field = compare.target_union.as_ref();
    let order = match compare.target() {
        CompareTarget::Value => {
            let value = match field {
                Some(TargetUnion::Value(value)) => value.as_slice(),
                _ => &[],
            };
            own_value.cmp(value)
        }
        CompareTarget::Version => kv.version.cmp(&match field {
            Some(TargetUnion::Version(n)) => *n,
            _ => 0,
        }),
        CompareTarget::Create => kv.create_revision.cmp(&match field {
            Some(TargetUnion::CreateRevision(n)) => *n,
            _ => 0,
        }),
        CompareTarget::Mod => kv.mod_revision.cmp(&match field {
            Some(TargetUnion::ModRevision(n)) => *n,
            _ => 0,
        }),
        CompareTarget::Lease => kv.lease.cmp(&match field {
            Some(TargetUnion::Lease(n)) => *n,
            _ => 0,
        }),
    };
    match compare.result() {
        CompareResult::Equal => order.is_eq(),
        CompareResult::NotEqual => order.is_ne(),
        CompareResult::Greater => order.is_gt(),
        CompareResult::Less => order.is_lt(),
    }
}

/// The branch of a transaction that is taken. Every comparison is made before
/// anything is changed, those of the transactions within included.
struct Taken<'a> {
    succeeded: bool,
    /// So many comparisons were made: none after the first that does not hold.
    compared: u64,
    ops: Vec<Step<'a>>,
}

enum Step<'a> {
    Range(&'a pb::RangeRequest),
    Put(&'a pb::PutRequest),
    DeleteRange(&'a pb::DeleteRangeRequest),
    Txn(Taken<'a>),
}

fn taken<'a>(keys: &Mvcc, req: &'a pb::TxnRequest, budget: &mut Budget) -> EtcdResult<Taken<'a>> {
    let (mut succeeded, mut compared) = (true, 0);
    for c in &req.compare {
        if succeeded {
            succeeded = compare(keys, c, budget)?;
            compared += 1;
        }
    }
    let ops = if succeeded {
        &req.success
    } else {
        &req.failure
    };
    let ops = ops.iter().filter_map(|op| op.request.as_ref());
    let step = |op: &'a Request| {
        Ok(match op {
            Request::RequestRange(range) => Step::Range(range),
            Request::RequestPut(put) => Step::Put(put),
            Request::RequestDeleteRange(delete) => Step::DeleteRange(delete),
            Request::RequestTxn(txn) => Step::Txn(taken(keys, txn, budget)?),
        })
    };
    let ops = ops.map(step).collect::<EtcdResult<_>>()?;
    Ok(Taken {
        succeeded,
        compared,
        ops,
    })
}

// ── Changing ───────────────────────────────────────────────────────────────

/// One revision in the making. Nobody reads meanwhile; it is there for all of
/// them, and for the watches, at the [`Change::end`].
pub(crate) struct Change<'a> {
    store: &'a KvStore,
    keys: RwLockWriteGuard<'a, Mvcc>,
    /// The last revision there is.
    before: u64,
    events: Vec<WatchEvent>,
    done: Operations,
}

impl<'a> Change<'a> {
    /// Only the [`crate::store::Writer`] begins one.
    pub fn begin(store: &'a KvStore) -> Self {
        let keys = store.keys.write().unwrap_or_else(PoisonError::into_inner);
        Self {
            store,
            before: keys.revision,
            keys,
            events: Vec::new(),
            done: Operations::default(),
        }
    }

    fn revision(&self) -> u64 {
        self.before + u64::from(!self.events.is_empty())
    }

    fn next(&self) -> (u64, u64) {
        (self.before + 1, self.events.len() as u64)
    }

    /// `checkPut`: a put to a lease needs the lease, and one that keeps
    /// something needs the key.
    pub fn check_put(&self, req: &pb::PutRequest) -> EtcdResult<()> {
        self.store.lease_is_there(req.lease)?;
        if (req.ignore_value || req.ignore_lease) && self.keys.get(&req.key).is_none() {
            return Err(EtcdError::KeyNotFound(
                String::from_utf8_lossy(&req.key).into_owned(),
            ));
        }
        Ok(())
    }

    pub fn put(&mut self, req: &pb::PutRequest) -> pb::PutResponse {
        let kept = self.keys.get(&req.key).cloned();
        let value = kept.as_ref().filter(|_| req.ignore_value);
        let value = value.map_or_else(|| req.value.clone(), |kv| kv.value.clone());
        let lease = kept.as_ref().filter(|_| req.ignore_lease);
        let lease = lease.map_or(Some(req.lease), |kv| kv.lease);
        let lease = lease.filter(|lease| *lease != 0);
        self.done.puts += 1;
        self.done.put_bytes += req.key.len() + value.len();
        let next = self.next();
        let (kv, before) = self.keys.put(next, &req.key, value, lease);
        let before = before.map(Arc::unwrap_or_clone);
        self.events.push(WatchEvent {
            event_type: EventType::Put,
            kv: Arc::unwrap_or_clone(kv),
            prev_kv: before.clone(),
        });
        pb::PutResponse {
            header: at_revision(self.revision()),
            prev_kv: before.filter(|_| req.prev_kv).map(|kv| key_value(&kv)),
        }
    }

    pub fn delete_range(&mut self, req: &pb::DeleteRangeRequest) -> pb::DeleteRangeResponse {
        self.done.deletes += 1;
        let range = Keys::new(&req.key, &req.range_end);
        let keys: Vec<Vec<u8>> = self.keys.live(range).map(|kv| kv.key.clone()).collect();
        let before = self.delete(&keys);
        let prev_kvs = before.iter().filter(|_| req.prev_kv);
        pb::DeleteRangeResponse {
            header: at_revision(self.revision()),
            deleted: before.len() as i64,
            prev_kvs: prev_kvs.map(|kv| key_value(kv)).collect(),
        }
    }

    /// Deletes those of the keys that there are.
    pub fn delete(&mut self, keys: &[Vec<u8>]) -> Vec<Arc<KeyValue>> {
        let mut deleted = Vec::new();
        for key in keys {
            let next = self.next();
            let Some((kv, before)) = self.keys.delete(next, key) else {
                continue;
            };
            self.events.push(WatchEvent {
                event_type: EventType::Delete,
                kv: Arc::unwrap_or_clone(kv),
                prev_kv: Some(KeyValue::clone(&before)),
            });
            deleted.push(before);
        }
        deleted
    }

    /// The keys that are attached to a lease go with it, in one revision.
    pub fn delete_keys_of_lease(&mut self, lease: i64) {
        let keys: Vec<Vec<u8>> = self.keys.keys_of_lease(lease).cloned().collect();
        self.delete(&keys);
    }

    /// `txn.Txn`. If something in it cannot be done, nothing is.
    pub fn txn(&mut self, req: &pb::TxnRequest, checked: bool) -> EtcdResult<pb::TxnResponse> {
        let mut budget = Budget(match checked {
            // An entry has 64 bytes at least, so an eighth is for looking at all.
            true => (self.keys.size() + self.keys.size() / 8).max(MOST_READ),
            false => u64::MAX,
        });
        let taken = taken(&self.keys, req, &mut budget)?;
        if checked {
            self.check(&taken, &mut Vec::new(), &mut budget)?;
        }
        let mut resp = self.carry_out(taken);
        resp.header = at_revision(self.revision());
        Ok(resp)
    }

    /// Whether all of it can be done. `puts` has what is put before.
    fn check<'t>(
        &self,
        taken: &Taken<'t>,
        puts: &mut Vec<&'t pb::PutRequest>,
        budget: &mut Budget,
    ) -> EtcdResult<()> {
        for op in &taken.ops {
            match op {
                Step::Range(range) => self.check_range(range, puts, budget)?,
                Step::Put(put) => {
                    self.check_put(put)?;
                    puts.push(put);
                }
                Step::DeleteRange(_) => {}
                Step::Txn(txn) => self.check(txn, puts, budget)?,
            }
        }
        Ok(())
    }

    /// Adds up what the range will answer, without a copy of it.
    fn check_range(
        &self,
        req: &pb::RangeRequest,
        puts: &[&pb::PutRequest],
        budget: &mut Budget,
    ) -> EtcdResult<()> {
        let wanted = Keys::new(&req.key, &req.range_end);
        // Those that are not there in the revision are looked at too.
        budget.spend(self.keys.known(wanted) as u64 * Budget::LOOK)?;
        let (kvs, _) = found(&self.keys, self.before, req, true)?;
        let size = |key: &[u8], value: &[u8]| match (req.count_only, req.keys_only) {
            (true, _) => 0,
            (_, true) => key.len() as u64 + 64,
            _ => (key.len() + value.len()) as u64 + 64,
        };
        for kv in kvs {
            budget.spend(size(&kv.key, &kv.value))?;
        }
        for put in puts {
            budget.spend(Budget::LOOK)?;
            if wanted.contains(&put.key) {
                budget.spend(size(&put.key, &put.value))?;
            }
        }
        Ok(())
    }

    fn carry_out(&mut self, taken: Taken) -> pb::TxnResponse {
        // etcd looks for what it compares with a range.
        self.done.ranges += taken.compared;
        let ops = taken.ops.into_iter().map(|op| match op {
            // Only a range that was not checked can have no answer.
            Step::Range(req) => {
                self.done.ranges += 1;
                let resp = range(&self.keys, self.revision(), req);
                Response::ResponseRange(resp.unwrap_or_default())
            }
            Step::Put(req) => Response::ResponsePut(self.put(req)),
            Step::DeleteRange(req) => Response::ResponseDeleteRange(self.delete_range(req)),
            Step::Txn(txn) => Response::ResponseTxn(self.carry_out(txn)),
        });
        let response = |response| pb::ResponseOp {
            response: Some(response),
        };
        pb::TxnResponse {
            // `newTxnResp`: those within have an empty one.
            header: Some(pb::ResponseHeader::default()),
            succeeded: taken.succeeded,
            responses: ops.map(response).collect(),
        }
    }

    /// Makes it the last revision, if anything has changed, and tells those who
    /// watch.
    pub fn end(mut self) {
        self.store.numbers().add(&self.done);
        if self.events.is_empty() {
            return;
        }
        let revision = self.revision();
        self.keys.revision = revision;
        drop(self.keys);
        self.store.announce(revision, self.events);
    }
}

// ── What a request has to be like ──────────────────────────────────────────

fn has_key(key: &[u8]) -> EtcdResult<()> {
    if key.is_empty() {
        return Err(EtcdError::EmptyKey);
    }
    Ok(())
}

/// `checkRangeRequest` in `api/v3rpc/key.go`.
pub(crate) fn check_range(req: &pb::RangeRequest) -> EtcdResult<()> {
    has_key(&req.key)?;
    let order = pb::range_request::SortOrder::try_from(req.sort_order);
    let target = pb::range_request::SortTarget::try_from(req.sort_target);
    if order.is_err() || target.is_err() {
        return Err(EtcdError::InvalidSortOption);
    }
    Ok(())
}

/// `checkPutRequest`.
pub(crate) fn check_put(req: &pb::PutRequest) -> EtcdResult<()> {
    has_key(&req.key)?;
    if req.ignore_value && !req.value.is_empty() {
        return Err(EtcdError::ValueProvided);
    }
    if req.ignore_lease && req.lease != 0 {
        return Err(EtcdError::LeaseProvided);
    }
    Ok(())
}

/// `checkDeleteRequest`.
pub(crate) fn check_delete_range(req: &pb::DeleteRangeRequest) -> EtcdResult<()> {
    has_key(&req.key)
}

/// `checkTxnRequest` and `checkIntervals`.
pub(crate) fn check_txn(req: &pb::TxnRequest) -> EtcdResult<()> {
    check_ops_of(req, KvStore::MAX_TXN_OPS)?;
    changed_keys(&req.success)?;
    changed_keys(&req.failure)?;
    Ok(())
}

fn check_ops_of(req: &pb::TxnRequest, most: usize) -> EtcdResult<()> {
    let ops = [req.compare.len(), req.success.len(), req.failure.len()];
    let ops = ops.into_iter().max().unwrap_or(0);
    if ops > most {
        return Err(EtcdError::TooManyTxnOps { ops, max: most });
    }
    req.compare.iter().try_for_each(|c| has_key(&c.key))?;
    for op in req.success.iter().chain(&req.failure) {
        match &op.request {
            Some(Request::RequestRange(range)) => check_range(range)?,
            Some(Request::RequestPut(put)) => check_put(put)?,
            Some(Request::RequestDeleteRange(delete)) => check_delete_range(delete)?,
            Some(Request::RequestTxn(txn)) => check_ops_of(txn, most - ops)?,
            // `ErrGRPCKeyNotFound`, whatever it has to do with it.
            None => return Err(EtcdError::KeyNotFound(String::new())),
        }
    }
    Ok(())
}

/// The keys that a transaction puts, and those it deletes.
#[derive(Default)]
struct Changed<'a> {
    puts: BTreeSet<&'a [u8]>,
    /// Where each span of deleted keys ends. They neither meet nor overlap.
    deletes: BTreeMap<&'a [u8], Cow<'a, [u8]>>,
}

impl<'a> Changed<'a> {
    fn put(&mut self, key: &'a [u8]) -> EtcdResult<()> {
        if self.deletes_key(key) || !self.puts.insert(key) {
            return Err(EtcdError::DuplicateKey);
        }
        Ok(())
    }

    fn deletes_key(&self, key: &[u8]) -> bool {
        let span = self.deletes.range(..=key).next_back();
        span.is_some_and(|(_, end)| key < &**end)
    }

    fn delete(&mut self, mut start: &'a [u8], mut end: Cow<'a, [u8]>) {
        if let Some((before, until)) = self.deletes.range(..=start).next_back() {
            if start <= &**until {
                start = before;
            }
        }
        // The spans that this one meets are in it from now on.
        while let Some((next, until)) = self.deletes.range::<&[u8], _>(start..).next() {
            if *next > &*end {
                break;
            }
            if *until > end {
                end.clone_from(until);
            }
            let next = *next;
            self.deletes.remove(next);
        }
        self.deletes.insert(start, end);
    }

    /// Whether a key is put here that `deletes` has. The shorter of the two
    /// says which one is walked through.
    fn puts_one_of(&self, deletes: &BTreeMap<&[u8], Cow<[u8]>>) -> bool {
        if deletes.len() < self.puts.len() {
            return deletes.iter().any(|(start, end)| {
                let next = self.puts.range::<&[u8], _>(*start..).next();
                next.is_some_and(|key| *key < &**end)
            });
        }
        self.puts.iter().any(|key| {
            let span = deletes.range::<&[u8], _>(..=*key).next_back();
            span.is_some_and(|(_, end)| *key < &**end)
        })
    }

    fn add_deletes(&mut self, mut other: Self) {
        if other.deletes.len() > self.deletes.len() {
            std::mem::swap(&mut self.deletes, &mut other.deletes);
        }
        for (start, end) in other.deletes {
            self.delete(start, end);
        }
    }
}

/// `checkIntervals`: a key is changed once at most, except that both branches of
/// a transaction may put the same one.
///
/// The smaller of two sets goes into the larger one, so this takes about as long
/// as sorting the keys, however they are nested.
fn changed_keys(ops: &[pb::RequestOp]) -> EtcdResult<Changed<'_>> {
    let requests = || ops.iter().filter_map(|op| op.request.as_ref());
    let mut changed = Changed::default();
    for request in requests() {
        if let Request::RequestDeleteRange(delete) = request {
            let end = match delete.range_end.as_slice() {
                // The next key there can be.
                b"" => Cow::Owned([&delete.key, &b"\0"[..]].concat()),
                // `\0` is before every key here, and no span.
                end if end > &*delete.key => Cow::Borrowed(end),
                _ => continue,
            };
            changed.delete(&delete.key, end);
        }
    }
    for request in requests() {
        let Request::RequestTxn(txn) = request else {
            continue;
        };
        let mut within = changed_keys(&txn.success)?;
        let mut other = changed_keys(&txn.failure)?;
        if other.puts.len() > within.puts.len() {
            std::mem::swap(&mut within.puts, &mut other.puts);
        }
        within.puts.extend(std::mem::take(&mut other.puts));
        if within.puts_one_of(&changed.deletes) {
            return Err(EtcdError::DuplicateKey);
        }
        if within.puts.len() > changed.puts.len() {
            std::mem::swap(&mut within.puts, &mut changed.puts);
        }
        for key in std::mem::take(&mut within.puts) {
            if !changed.puts.insert(key) {
                return Err(EtcdError::DuplicateKey);
            }
        }
        changed.add_deletes(within);
        changed.add_deletes(other);
    }
    for request in requests() {
        if let Request::RequestPut(put) = request {
            changed.put(&put.key)?;
        }
    }
    Ok(changed)
}

// ── The requests of the HTTP routes ────────────────────────────────────────

fn bytes(text: &Option<String>) -> Vec<u8> {
    text.as_deref().unwrap_or_default().as_bytes().to_vec()
}

fn signed(n: Option<u64>) -> i64 {
    number(n.unwrap_or(0))
}

impl From<&models::RangeRequest> for pb::RangeRequest {
    fn from(req: &models::RangeRequest) -> Self {
        Self {
            key: req.key.as_bytes().to_vec(),
            range_end: bytes(&req.range_end),
            limit: signed(req.limit),
            revision: signed(req.revision),
            keys_only: req.keys_only,
            count_only: req.count_only,
            ..Self::default()
        }
    }
}

impl From<&models::PutRequest> for pb::PutRequest {
    fn from(req: &models::PutRequest) -> Self {
        Self {
            key: req.key.as_bytes().to_vec(),
            value: req.value.as_bytes().to_vec(),
            lease: req.lease.unwrap_or(0),
            prev_kv: req.prev_kv,
            ..Self::default()
        }
    }
}

impl From<&models::DeleteRangeRequest> for pb::DeleteRangeRequest {
    fn from(req: &models::DeleteRangeRequest) -> Self {
        Self {
            key: req.key.as_bytes().to_vec(),
            range_end: bytes(&req.range_end),
            prev_kv: req.prev_kv,
        }
    }
}

impl From<&models::Compare> for pb::Compare {
    fn from(req: &models::Compare) -> Self {
        use models::{CompareResult as Result, CompareTarget as Target};
        use pb::compare::{CompareResult, CompareTarget, TargetUnion};
        let (target, union) = match req.target {
            Target::Version => (
                CompareTarget::Version,
                TargetUnion::Version(signed(req.version)),
            ),
            Target::Create => (
                CompareTarget::Create,
                TargetUnion::CreateRevision(signed(req.mod_revision)),
            ),
            Target::Mod => (
                CompareTarget::Mod,
                TargetUnion::ModRevision(signed(req.mod_revision)),
            ),
            Target::Value => (CompareTarget::Value, TargetUnion::Value(bytes(&req.value))),
        };
        let result = match req.result {
            Result::Equal => CompareResult::Equal,
            Result::NotEqual => CompareResult::NotEqual,
            Result::Greater => CompareResult::Greater,
            Result::Less => CompareResult::Less,
        };
        Self {
            result: result.into(),
            target: target.into(),
            key: req.key.as_bytes().to_vec(),
            range_end: bytes(&req.range_end),
            target_union: Some(union),
        }
    }
}

impl From<&models::RequestOp> for pb::RequestOp {
    fn from(op: &models::RequestOp) -> Self {
        let request = match op {
            models::RequestOp::Range(req) => Request::RequestRange(req.into()),
            models::RequestOp::Put(req) => Request::RequestPut(req.into()),
            models::RequestOp::DeleteRange(req) => Request::RequestDeleteRange(req.into()),
            models::RequestOp::Txn(req) => Request::RequestTxn(req.into()),
        };
        Self {
            request: Some(request),
        }
    }
}

impl From<&models::TxnRequest> for pb::TxnRequest {
    fn from(req: &models::TxnRequest) -> Self {
        Self {
            compare: req.compare.iter().map(Into::into).collect(),
            success: req.success.iter().map(Into::into).collect(),
            failure: req.failure.iter().map(Into::into).collect(),
        }
    }
}

impl From<pb::KeyValue> for KeyValue {
    fn from(kv: pb::KeyValue) -> Self {
        Self {
            key: kv.key,
            value: kv.value,
            create_revision: kv.create_revision.unsigned_abs(),
            mod_revision: kv.mod_revision.unsigned_abs(),
            version: kv.version.unsigned_abs(),
            lease: Some(kv.lease).filter(|lease| *lease != 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `checkIntervals` as it is written in etcd's key.go: every key with every
    /// span.
    fn as_in_etcd(ops: &[pb::RequestOp]) -> Option<(Vec<Vec<u8>>, Vec<pb::DeleteRangeRequest>)> {
        let requests = || ops.iter().filter_map(|op| op.request.as_ref());
        let mut puts: Vec<Vec<u8>> = Vec::new();
        let mut deletes = Vec::new();
        for request in requests() {
            if let Request::RequestDeleteRange(delete) = request {
                deletes.push(delete.clone());
            }
        }
        let is_deleted = |deletes: &[pb::DeleteRangeRequest], key: &[u8]| {
            // `NewStringAffineInterval` has no meaning of its own for this end.
            let deletes = deletes.iter().filter(|d| d.range_end != b"\0");
            let mut spans = deletes.map(|d| Keys::new(&d.key, &d.range_end));
            spans.any(|span| span.contains(key))
        };
        for request in requests() {
            let Request::RequestTxn(txn) = request else {
                continue;
            };
            let (then, deletes_then) = as_in_etcd(&txn.success)?;
            let (or, deletes_or) = as_in_etcd(&txn.failure)?;
            for key in &then {
                if puts.contains(key) || is_deleted(&deletes, key) {
                    return None;
                }
            }
            for key in &or {
                if puts.contains(key) || is_deleted(&deletes, key) {
                    return None;
                }
            }
            puts.extend(then.into_iter().chain(or));
            deletes.extend(deletes_then.into_iter().chain(deletes_or));
        }
        for request in requests() {
            if let Request::RequestPut(put) = request {
                if puts.contains(&put.key) || is_deleted(&deletes, &put.key) {
                    return None;
                }
                puts.push(put.key.clone());
            }
        }
        Some((puts, deletes))
    }

    /// Numbers that look like chance and are the same in every run.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, most: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (self.0 >> 33) % most
        }

        fn key(&mut self) -> Vec<u8> {
            let length = 1 + self.below(2);
            (0..length)
                .map(|_| b"\0abc\xff"[self.below(5) as usize])
                .collect()
        }

        fn ops(&mut self, depth: u64) -> Vec<pb::RequestOp> {
            let count = self.below(4);
            let op = |numbers: &mut Self| match numbers.below(3 + depth.min(2)) {
                0 | 1 => Request::RequestPut(pb::PutRequest {
                    key: numbers.key(),
                    ..Default::default()
                }),
                2 => Request::RequestDeleteRange(pb::DeleteRangeRequest {
                    key: numbers.key(),
                    range_end: match numbers.below(4) {
                        0 | 1 => Vec::new(),
                        2 => vec![0],
                        _ => numbers.key(),
                    },
                    prev_kv: false,
                }),
                _ => Request::RequestTxn(pb::TxnRequest {
                    compare: Vec::new(),
                    success: numbers.ops(depth - 1),
                    failure: numbers.ops(depth - 1),
                }),
            };
            (0..count)
                .map(|_| pb::RequestOp {
                    request: Some(op(self)),
                })
                .collect()
        }
    }

    #[test]
    fn a_key_is_changed_once_as_etcd_understands_it() {
        let mut numbers = Numbers(7);
        let mut taken = 0;
        for _ in 0..60_000 {
            let ops = numbers.ops(3);
            let expected = as_in_etcd(&ops).is_some();
            assert_eq!(changed_keys(&ops).is_ok(), expected, "{ops:?}");
            taken += usize::from(expected && ops.len() > 1);
        }
        assert!((5_000..50_000).contains(&taken), "{taken}");
    }
}
