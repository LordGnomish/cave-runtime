// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The etcd of a cluster on the disk. After a restart it has the last value of
//! every key, also if the process was killed.
//!
//! * `etcd/snapshot.bin` has what there is at one moment: every key with its
//!   revisions, the leases, and the users and roles ([`cave_etcd::snap_db`]). It
//!   is written at every start, every minute, at the end, and before the answer to
//!   a change of the users and roles, which are not in the log.
//! * `etcd/wal.log` is the log. It has a record of every change of a key, over
//!   all runs of the program, and is only ever written at its end. Whoever asks
//!   for a change has the answer when the record is on the disk ([`keeping`]).
//!
//! A start puts the snapshot back and repeats what the log has after it, which
//! is what has a higher revision. A program from before there were marks began to
//! count anew at every start, so what such a one has written can only be taken in
//! its order. That is why there are marks: from one on, all revisions are higher
//! than those in front of it. There is one in front of every snapshot.
//!
//! If the snapshot is older than every mark, or such a program has written behind
//! its mark, the log is repeated from its beginning, with new revisions that are
//! higher than all in it. That happens once with the files of such a program, and
//! again if somebody has gone back to one. It is the same without a snapshot.
//!
//! The log of such a program can lack changes that its snapshot has. They come
//! from the snapshot ([`gaps`]) and are written into the log. The snapshot stays
//! as `etcd/snapshot.bin.kept-1` if anything in it is different afterwards. It
//! can also have a part of a record in its middle, which is left out. What a
//! start cuts off the end of a log is in `etcd/wal.log.cut-1`.
//!
//! Record framing (little-endian):
//! ```text
//! u32 record_len    (covers everything after this field)
//! u8  kind
//! u64 revision      (of the change; of the store, for a mark or a lease)
//! u32 key_len
//! u32 value_len
//! key bytes (len = key_len)
//! value bytes (len = value_len)
//! i64 lease         (only in kind 8)
//! u32 checksum      (CRC-32 of everything from the kind to here)
//! u8  1             (what was cut off can have zeros at its end)
//! ```
//!
//! | Kind | What it is |
//! |---|---|
//! | 4 | Put |
//! | 5 | Delete |
//! | 6 | Mark: no key and no value |
//! | 7 | Changes: more than one of one request |
//! | 8 | Put of a key that has a lease |
//! | 9 | Lease: the key is its ID, the value its TTL, eight bytes each |
//! | 10 | End of a lease: the key is its ID |
//! | 11 | Raft: the key is the index and the term of an entry in its log, eight bytes each; the revision is that of its change |
//! | 0 to 3 | the same as 4 to 7, from a program from before there were checksums: only the 1 is behind the value, and one from before there were marks has not written that either |
//!
//! What one request has changed is one revision and one record, so a write that is
//! cut off leaves all of it or nothing. The value of Changes is one change after
//! another, each of them its kind less four, the two lengths, the key and the
//! value, and the lease behind that in a put of a key that has one.
//!
//! A lease that comes or goes has no revision of its own. So all of them behind the
//! mark are repeated, and the order says what is last.
//!
//! With several nodes the changes come from the log of Raft, `raft/state.bin`, and a
//! start goes on behind the last entry whose change is here. The snapshot says which
//! one that is for its keys. In this log a record of kind 11 is in front of every
//! change: with the change everything up to its entry is carried out. If the change is
//! cut off, the entry does not count, and is carried out again. If this log does not go
//! on behind the snapshot without a hole, only the entry of the snapshot counts.

use crate::cluster_access::{grpc_error, is_grpc};
use crate::cluster_files::{self, Begins, Records};
use crate::cluster_runtime::persist_etcd_snapshot;
use crate::metrics::disk::Log;
use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use cave_etcd::cindex::ConsistentEntry;
use cave_etcd::models::{EventType, KeyValue, RangeRequest, WatchConfig, WatchEvent};
use cave_etcd::snap_db::restore_into_store;
use cave_etcd::store::KvStore;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast::{self, error::TryRecvError};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Duration, Instant, MissedTickBehavior, interval_at};
use tracing::{info, warn};

mod gaps;

/// The time between two snapshots.
const BETWEEN_SNAPSHOTS: Duration = Duration::from_secs(60);

const PUT: u8 = 0;
const DELETE: u8 = 1;
const MARK: u8 = 2;
const CHANGES: u8 = 3;
/// In the log and among the changes; in a [`Record`] it is a put with a lease.
const PUT_WITH_LEASE: u8 = 4;
const LEASE: u8 = 5;
const END_OF_LEASE: u8 = 6;
const CARRIED_OUT: u8 = 7;

/// A record with a checksum has this much more as its kind.
const WITH_CHECKSUM: u8 = 4;

// ── The files ────────────────────────────────────────────────────────────────

struct Files {
    folder: PathBuf,
}

impl Files {
    fn of(data_dir: &Path) -> Self {
        let folder = data_dir.join("etcd");
        Self { folder }
    }

    fn snapshot(&self) -> PathBuf {
        self.folder.join("snapshot.bin")
    }

    fn log(&self) -> PathBuf {
        self.folder.join("wal.log")
    }
}

async fn if_there(file: &Path) -> Result<Option<Vec<u8>>> {
    match tokio::fs::read(file).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", file.display())),
    }
}

// ── Records ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Record<'a> {
    op: u8,
    revision: u64,
    key: &'a [u8],
    value: &'a [u8],
    /// A program from before there were marks has written it.
    older: bool,
    /// The same request has changed what the record in front of it is about.
    continues: bool,
    /// What a key that is put is attached to.
    lease: Option<i64>,
}

impl Record<'_> {
    fn encode(&self) -> Vec<u8> {
        let lease = self.lease.map(i64::to_le_bytes);
        let lease = lease.as_ref().map_or(&[][..], |lease| lease);
        let length = 1 + 8 + 4 + 4 + self.key.len() + self.value.len() + lease.len() + 4 + 1;
        let op = if self.lease.is_some() {
            PUT_WITH_LEASE
        } else {
            self.op
        };
        let mut out = Vec::with_capacity(4 + length);
        out.extend_from_slice(&(length as u32).to_le_bytes());
        out.push(op + WITH_CHECKSUM);
        out.extend_from_slice(&self.revision.to_le_bytes());
        out.extend_from_slice(&(self.key.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.value.len() as u32).to_le_bytes());
        out.extend_from_slice(self.key);
        out.extend_from_slice(self.value);
        out.extend_from_slice(lease);
        out.extend_from_slice(&crc32fast::hash(&out[4..]).to_le_bytes());
        out.push(1);
        out
    }
}

fn parts_of(event: &WatchEvent) -> (u8, &[u8], &[u8], Option<i64>) {
    let (op, lease) = match event.event_type {
        EventType::Put => (PUT, event.kv.lease),
        EventType::Delete => (DELETE, None),
    };
    (op, &event.kv.key, &event.kv.value, lease)
}

/// The record of a revision, with everything that has changed in it.
fn record_of(changes: &[WatchEvent]) -> Vec<u8> {
    let revision = changes.first().map_or(0, |event| event.kv.mod_revision);
    let mut all = Vec::new();
    let (op, key, value, lease) = match changes {
        [one] => parts_of(one),
        _ => {
            for (op, key, value, lease) in changes.iter().map(parts_of) {
                all.push(if lease.is_some() { PUT_WITH_LEASE } else { op });
                all.extend_from_slice(&(key.len() as u32).to_le_bytes());
                all.extend_from_slice(&(value.len() as u32).to_le_bytes());
                all.extend_from_slice(key);
                all.extend_from_slice(value);
                all.extend(lease.into_iter().flat_map(i64::to_le_bytes));
            }
            (CHANGES, &[][..], &all[..], None)
        }
    };
    Record {
        op,
        revision,
        key,
        value,
        older: false,
        continues: false,
        lease,
    }
    .encode()
}

/// A record that a lease is there, with its TTL, or that it is not any more.
fn record_of_lease(id: i64, ttl: Option<i64>, revision: u64) -> Vec<u8> {
    let ttl = ttl.map(i64::to_le_bytes);
    Record {
        op: if ttl.is_some() { LEASE } else { END_OF_LEASE },
        revision,
        key: &id.to_le_bytes(),
        value: ttl.as_ref().map_or(&[], |ttl| ttl),
        older: false,
        continues: false,
        lease: None,
    }
    .encode()
}

/// A record that everything up to this entry of the log of Raft is carried out when
/// the store has this revision.
fn record_of_carried_out(entry: ConsistentEntry, revision: u64) -> Vec<u8> {
    Record {
        op: CARRIED_OUT,
        revision,
        key: &[entry.index.to_le_bytes(), entry.term.to_le_bytes()].concat(),
        value: b"",
        older: false,
        continues: false,
        lease: None,
    }
    .encode()
}

fn mark(revision: u64) -> Vec<u8> {
    Record {
        op: MARK,
        revision,
        key: b"",
        value: b"",
        older: false,
        continues: false,
        lease: None,
    }
    .encode()
}

/// What a kind of record is about, and whether it has a checksum.
fn op_of(kind: u8) -> Option<(u8, bool)> {
    match kind {
        PUT..=CHANGES => Some((kind, false)),
        _ => {
            let op = kind.checked_sub(WITH_CHECKSUM)?;
            (op <= CARRIED_OUT).then_some((op, true))
        }
    }
}

/// The record that begins with these bytes and its length, the four bytes of that
/// included, if what it says about its lengths fits together. It can be longer
/// than what there is.
fn header(bytes: &[u8]) -> Option<(usize, bool)> {
    let number = |bytes: &[u8; 4]| u32::from_le_bytes(*bytes) as usize;
    let (length, bytes) = bytes.split_first_chunk()?;
    let (kind, bytes) = bytes.split_first()?;
    let (_revision, bytes) = bytes.split_first_chunk::<8>()?;
    let (key_len, bytes) = bytes.split_first_chunk()?;
    let (value_len, _) = bytes.split_first_chunk()?;
    let (length, key_len, value_len) = (number(length), number(key_len), number(value_len));
    let (op, has_checksum) = op_of(*kind)?;
    let parts = 17 + key_len + value_len;
    let older = length == parts && matches!(op, PUT | DELETE) && !has_checksum;
    let behind = match (has_checksum, op) {
        (false, _) => 1,
        (true, PUT_WITH_LEASE) => 8 + 4 + 1,
        (true, _) => 4 + 1,
    };
    let fits = match op {
        MARK => (key_len, value_len) == (0, 0),
        CHANGES => key_len == 0,
        LEASE => (key_len, value_len) == (8, 8),
        END_OF_LEASE => (key_len, value_len) == (8, 0),
        CARRIED_OUT => (key_len, value_len) == (16, 0),
        _ => true,
    };
    (older || fits && length == parts + behind).then_some((4 + length, older))
}

/// Whether the end of a record, which is given without its length, says that all
/// of it is there.
fn is_complete(record: &[u8]) -> bool {
    let Some((&1, record)) = record.split_last() else {
        return false;
    };
    match record.first().and_then(|kind| op_of(*kind)) {
        Some((_, true)) => record.split_last_chunk().is_some_and(|(summed, checksum)| {
            crc32fast::hash(summed) == u32::from_le_bytes(*checksum)
        }),
        _ => true,
    }
}

/// What begins with these bytes. A value can have any bytes, those of records
/// too.
fn what_is(bytes: &[u8]) -> Begins {
    let Some((length, older)) = header(bytes) else {
        return Begins::Something;
    };
    // The next record, or a part of it, or the end of the log, which a write
    // that was cut off can leave as zeros.
    let next = |behind: &[u8]| header(behind).is_some() || behind.iter().all(|byte| *byte == 0);
    let ends_there = bytes.get(length..).is_none_or(next);
    let is_whole = bytes.get(..length).is_some_and(|record| match older {
        false => is_complete(&record[4..]),
        // One that was cut off takes what it lacks from the next one, which
        // begins inside it then.
        true => ends_there || !(1..length).any(|at| header(&bytes[at..]).is_some()),
    });
    match is_whole {
        true => Begins::Whole(length),
        // A program with marks never goes on behind a part of a record.
        false if ends_there && !older => Begins::Part(length),
        false => Begins::Something,
    }
}

/// A key and a value behind their lengths, and what comes after them. `None` if
/// the lengths do not fit.
fn key_and_value(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let number = |bytes: &[u8; 4]| u32::from_le_bytes(*bytes) as usize;
    let (key_len, bytes) = bytes.split_first_chunk()?;
    let (value_len, bytes) = bytes.split_first_chunk()?;
    let (key, bytes) = bytes.split_at_checked(number(key_len))?;
    let (value, end) = bytes.split_at_checked(number(value_len))?;
    Some((key, value, end))
}

fn number_in(bytes: &[u8]) -> Option<i64> {
    bytes.try_into().ok().map(i64::from_le_bytes)
}

fn entry_in(bytes: &[u8]) -> Option<ConsistentEntry> {
    let (index, term) = bytes.split_first_chunk()?;
    let (index, term) = (u64::from_le_bytes(*index), term.try_into().ok()?);
    let term = u64::from_le_bytes(term);
    Some(ConsistentEntry { index, term })
}

/// The record in `body`, which is what stands behind its length. `None` if the
/// lengths in it do not fit.
fn record_in(body: &[u8]) -> Option<Record<'_>> {
    let (kind, body) = body.split_first()?;
    let (revision, body) = body.split_first_chunk()?;
    let (key, value, end) = key_and_value(body)?;
    let (op, lease) = match op_of(*kind)?.0 {
        PUT_WITH_LEASE => (PUT, Some(i64::from_le_bytes(*end.first_chunk()?))),
        op => (op, None),
    };
    Some(Record {
        op,
        revision: u64::from_le_bytes(*revision),
        key,
        value,
        older: end.is_empty(),
        continues: false,
        lease,
    })
}

/// The changes of one revision, each as a record. `None` if one of them cannot be
/// read: then there is none of them.
fn changes_in<'a>(record: &Record<'a>) -> Option<Vec<Record<'a>>> {
    let mut changes = Vec::new();
    let mut rest = record.value;
    while let Some((op, behind)) = rest.split_first() {
        let (key, value, mut end) = key_and_value(behind)?;
        let (op, lease) = match *op {
            PUT | DELETE => (*op, None),
            PUT_WITH_LEASE => {
                let (lease, behind) = end.split_first_chunk()?;
                end = behind;
                (PUT, Some(i64::from_le_bytes(*lease)))
            }
            _ => return None,
        };
        changes.push(Record {
            op,
            key,
            value,
            lease,
            continues: !changes.is_empty(),
            ..*record
        });
        rest = end;
    }
    Some(changes)
}

/// The records in a log, those of one revision one by one, with the place where
/// each begins, and what else there is.
fn read(log: &[u8]) -> (Vec<(usize, Record<'_>)>, Records<'_>) {
    let found = cluster_files::records(log, what_is);
    let mut records = Vec::with_capacity(found.bodies.len());
    for (at, body) in &found.bodies {
        let read = record_in(body).and_then(|record| match record.op {
            CHANGES => changes_in(&record),
            _ => Some(vec![record]),
        });
        match read {
            Some(read) => records.extend(read.into_iter().map(|record| (*at, record))),
            None => warn!(
                bytes = body.len(),
                "the log of etcd has a record that cannot be read"
            ),
        }
    }
    (records, found)
}

// ── A start ──────────────────────────────────────────────────────────────────

/// What a start has found out about the log.
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// How long it is.
    length: u64,
    /// Where its last whole record ends.
    whole: u64,
    /// The entry of the log of Raft that it names last, whether that counts or not.
    carried_out: ConsistentEntry,
    /// The snapshot that the whole log was repeated over, if there was one.
    before: Option<Before>,
}

#[derive(Debug, Clone)]
struct Before {
    snapshot: Vec<u8>,
    /// How many keys are different in it from what they are now.
    different: usize,
    /// Records of what only the snapshot had.
    lacking: Vec<u8>,
    /// How many of these are about a key that has another state in the log.
    newer: usize,
}

/// Every key there is, as it is now.
fn everything(store: &KvStore) -> Vec<KeyValue> {
    let all = RangeRequest {
        key: "\0".into(),
        range_end: Some("\0".into()),
        limit: None,
        revision: None,
        keys_only: false,
        count_only: false,
    };
    store.range(&all).map(|all| all.kvs).unwrap_or_default()
}

/// Every key there is, by its name.
fn by_key(store: &KvStore) -> gaps::Saved {
    let keys = everything(store).into_iter();
    keys.map(|kv| (kv.key.clone(), kv)).collect()
}

/// Records of every lease there is. They go in front of the keys.
fn records_of_leases(store: &KvStore) -> Vec<u8> {
    let revision = store.current_revision();
    let leases = store.leases_and_ttls().into_iter();
    let records = leases.flat_map(|(id, ttl)| record_of_lease(id, Some(ttl), revision));
    records.collect()
}

/// A record that puts a key where it is, with its lease.
fn record_of_key(kv: &KeyValue) -> Vec<u8> {
    Record {
        op: PUT,
        revision: kv.mod_revision,
        key: &kv.key,
        value: &kv.value,
        older: false,
        continues: false,
        lease: kv.lease,
    }
    .encode()
}

/// Reads the store of a cluster. Changes nothing on the disk, so it does no harm
/// while another program runs on the same folder.
pub async fn restore(data_dir: &Path) -> Result<(Arc<KvStore>, Found)> {
    let files = Files::of(data_dir);
    let (snapshot, log) = (files.snapshot(), files.log());
    let saved_bytes = if_there(&snapshot).await?;
    let (store, saved) = match &saved_bytes {
        None => (KvStore::new(), None),
        Some(bytes) => {
            let restored = restore_into_store(bytes).map_err(|e| anyhow!("{e}"));
            let unreadable = || {
                let what_to_do = cluster_files::unreadable(&snapshot, &log);
                format!("{what_to_do}. Users and roles are in the snapshot alone")
            };
            let (store, header) = restored.with_context(unreadable)?;
            info!(
                revision = header.revision,
                bytes = bytes.len(),
                "cave-etcd restored from snapshot"
            );
            (store, Some(header.revision))
        }
    };
    let bytes = if_there(&log).await?.unwrap_or_default();
    let (all, read) = read(&bytes);
    let (places, all): (Vec<usize>, Vec<Record>) = all.into_iter().unzip();
    // The next change comes after everything that somebody can have seen.
    let but_for_raft = all.iter().filter(|record| record.op != CARRIED_OUT);
    let highest = but_for_raft.map(|record| record.revision).max();
    store.continue_after(highest.unwrap_or(0));

    let is_its_mark = |saved| move |r: &Record| r.op == MARK && r.revision <= saved;
    let its_mark = saved.and_then(|saved| all.iter().rposition(is_its_mark(saved)));
    // Behind it the revisions say what the snapshot does not have.
    let its_mark = its_mark.filter(|mark| !all[*mark..].iter().any(|record| record.older));
    let repeated_from = its_mark.map_or(0, |mark| places[mark]);
    if read.unread > repeated_from {
        warn!(
            log = %log.display(),
            before = read.unread,
            "the log of etcd has something in it that is no whole record: a change may be missing"
        );
    }
    let (mut before, mut leases_from) = (None, 0);
    let repeated = match (its_mark, saved) {
        (Some(mark), Some(saved)) => {
            // The mark can be about a snapshot that was not written, and the one that
            // was can be newer than its own mark, which is in front then. What has
            // come and gone without a revision is taken from there on.
            let is_older = |r: &Record| r.op == MARK && r.revision < all[mark].revision;
            leases_from = all[..mark].iter().rposition(is_older).unwrap_or(0);
            let behind = all[mark..].iter();
            repeat(&store, behind.filter(|r| r.revision > saved), |r| {
                r.revision
            })
        }
        // Only the order says what came last.
        _ => {
            let kvs = by_key(&store);
            // What one request has changed is one revision here, too.
            let next = |r: &Record| store.current_revision() + u64::from(!r.continues);
            let repeated = repeat(&store, all.iter(), next);
            if let (Some(saved), Some(snapshot)) = (saved, saved_bytes) {
                before = Some(add_what_it_lacks(&store, snapshot, &kvs, saved, &all));
            }
            repeated
        }
    };
    for record in &all[leases_from..] {
        match (record.op, number_in(record.key), number_in(record.value)) {
            (LEASE, Some(id), Some(ttl)) => store.restore_lease(id, ttl),
            (END_OF_LEASE, Some(id), _) => store.restore_end_of_lease(id),
            _ => {}
        }
    }
    store.forget_unknown_leases();
    let changes = all.iter().filter(|r| matches!(r.op, PUT | DELETE));
    let reached = changes.map(|change| change.revision).max().max(saved);
    let mut of_raft = all.iter().rev().filter(|r| r.op == CARRIED_OUT).peekable();
    let last_named = of_raft.peek().and_then(|record| entry_in(record.key));
    let counts = of_raft.find(|record| Some(record.revision) <= reached);
    // If the log lacks something behind the snapshot, that is in the log of Raft.
    let goes_on = its_mark.is_some() && read.unread <= repeated_from;
    let counts = counts.filter(|_| goes_on);
    if let Some(entry) = counts.and_then(|record| entry_in(record.key))
        && entry.index > store.carried_out().index
    {
        store.restore_carried_out(entry);
    }
    if repeated > 0 {
        info!(repeated, bytes = bytes.len(), "cave-etcd log repeated");
    }
    let found = Found {
        length: bytes.len() as u64,
        whole: read.whole as u64,
        carried_out: last_named.unwrap_or_default(),
        before,
    };
    Ok((Arc::new(store), found))
}

/// Repeats changes, with the revisions that `revision` gives them. Returns how
/// many there are.
fn repeat<'a>(
    store: &KvStore,
    records: impl Iterator<Item = &'a Record<'a>>,
    revision: impl Fn(&Record) -> u64,
) -> usize {
    let mut repeated = 0;
    for record in records {
        match record.op {
            PUT => {
                store.restore_put(record.key, record.value, revision(record));
                if let Some(lease) = record.lease {
                    store.restore_attachment(record.key, lease);
                }
            }
            DELETE => store.restore_deletion(record.key, revision(record)),
            _ => continue,
        }
        repeated += 1;
    }
    repeated
}

/// Puts back what the snapshot `kvs` knows better than the log that was repeated
/// over it.
fn add_what_it_lacks(
    store: &KvStore,
    snapshot: Vec<u8>,
    kvs: &gaps::Saved,
    revision: u64,
    log: &[Record],
) -> Before {
    let of_keys = log.iter().filter(|r| matches!(r.op, PUT | DELETE | MARK));
    let of_keys: Vec<Record> = of_keys.copied().collect();
    let known = gaps::known_to_the_snapshot(kvs, revision, &of_keys);
    let repeated = by_key(store);
    let (mut lacking, mut newer) = (Vec::new(), 0);
    for (key, value) in &known {
        let is = repeated.get(*key).map(|kv| &kv.value[..]);
        let revision = store.current_revision() + 1;
        let record = match value {
            // It is there, because the log has nothing about it.
            Some(value) if is == Some(value) => record_of_key(&repeated[*key]),
            value => {
                newer += 1;
                let (op, value, lease) = match value {
                    Some(value) => (PUT, *value, kvs.get(*key).and_then(|kv| kv.lease)),
                    None => (DELETE, &b""[..], None),
                };
                let change = Record {
                    op,
                    revision,
                    key,
                    value,
                    older: false,
                    continues: false,
                    lease,
                };
                repeat(store, [change].iter(), |change| change.revision);
                change.encode()
            }
        };
        lacking.extend(record);
    }
    let now = by_key(store);
    let names: BTreeSet<&Vec<u8>> = kvs.keys().chain(now.keys()).collect();
    let value = |kv: Option<&KeyValue>| kv.map(|kv| kv.value.clone());
    let is_different = |name: &&&Vec<u8>| value(kvs.get(**name)) != value(now.get(**name));
    Before {
        snapshot,
        different: names.iter().filter(is_different).count(),
        lacking,
        newer,
    }
}

// ── While it runs ────────────────────────────────────────────────────────────

/// What writes the files of a cluster that runs. There is one for a folder.
#[derive(Debug, Clone)]
pub struct EtcdLog {
    asks: mpsc::UnboundedSender<Ask>,
}

#[derive(Debug)]
struct Ask {
    snapshot: bool,
    answer: oneshot::Sender<Result<(), String>>,
}

impl EtcdLog {
    /// Keeps what changes in `store` from now on. Whoever calls this has the
    /// ports of the cluster, so no other program writes these files.
    pub async fn open(
        data_dir: &Path,
        store: Arc<KvStore>,
        found: Found,
        numbers: Log,
    ) -> Result<Self> {
        let files = Files::of(data_dir);
        let log = files.log();
        let failed = || format!("open {}", log.display());
        let made = tokio::fs::create_dir_all(&files.folder).await;
        made.with_context(failed)?;
        let mut options = OpenOptions::new();
        let file = options.create(true).append(true).open(&log).await;
        let file = file.with_context(failed)?;
        let Found {
            length,
            whole,
            carried_out,
            before,
        } = found;
        if file.metadata().await.with_context(failed)?.len() != length {
            bail!(
                "{} has changed while this program started: another one was still running on this \
                 folder. Nothing is lost; start this one again",
                log.display()
            );
        }
        if whole < length {
            cluster_files::cut(&log, &file, whole).await?;
        }
        let (asks, asked) = mpsc::unbounded_channel();
        store.has_a_log();
        let mut writer = Writer {
            data_dir: data_dir.to_owned(),
            events: store.subscribe(),
            asked,
            file,
            length: whole,
            revision: store.current_revision(),
            gap: false,
            numbers,
            lacks_keys: false,
            waits: false,
            auth: None,
            store,
        };
        if let Some(before) = before {
            before.keep(&files.snapshot()).await?;
            let records = [records_of_leases(&writer.store), before.lacking].concat();
            writer.append(&records).await.with_context(failed)?;
        }
        // What it names last can be about a change that was cut off, or about another
        // log of Raft.
        let is_carried_out = writer.store.carried_out();
        if is_carried_out != carried_out {
            let record = record_of_carried_out(is_carried_out, writer.revision);
            writer.append(&record).await.with_context(failed)?;
        }
        writer.snapshot().await?;
        writer.store.is_kept_up_to(writer.revision);
        tokio::spawn(writer.run());
        Ok(Self { asks })
    }

    /// Waits until everything that has changed so far is on the disk.
    pub async fn is_kept(&self) -> Result<()> {
        self.ask(false).await
    }

    /// Writes a snapshot.
    pub async fn snapshot(&self) -> Result<()> {
        self.ask(true).await
    }

    async fn ask(&self, snapshot: bool) -> Result<()> {
        let (answer, answered) = oneshot::channel();
        let ended = || anyhow!("nothing is written any more");
        self.asks
            .send(Ask { snapshot, answer })
            .map_err(|_| ended())?;
        answered.await.map_err(|_| ended())?.map_err(|e| anyhow!(e))
    }
}

impl Before {
    /// Nothing takes the place of the snapshot before there is a copy of it, if
    /// anything in it is different now.
    async fn keep(&self, snapshot: &Path) -> Result<()> {
        if self.newer > 0 {
            warn!(
                keys = self.newer,
                "the log of etcd lacks changes; these keys are as in the snapshot, and the log \
                 gets that"
            );
        }
        if self.different > 0 {
            let kept = cluster_files::keep(snapshot, "kept", &self.snapshot).await?;
            warn!(
                keys = self.different,
                kept = %kept.display(),
                "the whole log of etcd was repeated over a snapshot, and some keys are different \
                 from what they were in it; it is kept"
            );
        }
        Ok(())
    }
}

/// What has changed, for the log.
struct Gathered {
    records: Vec<u8>,
    /// They go up to this one.
    revision: u64,
    /// The leases that are among them.
    leases: Vec<i64>,
    /// The entries of the log of Raft that are, each at the revision of its change.
    of_raft: BTreeMap<u64, ConsistentEntry>,
}

struct Writer {
    data_dir: PathBuf,
    store: Arc<KvStore>,
    events: broadcast::Receiver<WatchEvent>,
    asked: mpsc::UnboundedReceiver<Ask>,
    file: File,
    /// Where the last whole record in the file ends.
    length: u64,
    /// The log has everything up to this revision, or a snapshot that was written
    /// since has it.
    revision: u64,
    /// The log could not take what came after that revision.
    gap: bool,
    numbers: Log,
    /// The log lacks keys that have not changed since. It gets all there are.
    lacks_keys: bool,
    /// It does not get what was deleted among them. The next snapshot that is
    /// written says so.
    waits: bool,
    /// The [`KvStore::auth_state`] of the last snapshot. Users and roles are not
    /// in the log, so a change of them asks for a snapshot at once.
    auth: Option<u64>,
}

impl Writer {
    async fn run(mut self) {
        let mut due = interval_at(Instant::now() + BETWEEN_SNAPSHOTS, BETWEEN_SNAPSHOTS);
        due.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let mut first = None;
            let mut asks = Vec::new();
            let mut snapshot = false;
            tokio::select! {
                event = self.events.recv() => match event {
                    Ok(event) => first = Some(event),
                    Err(_) => self.gap = true,
                },
                Some(ask) = self.asked.recv() => asks.push(ask),
                _ = due.tick() => snapshot = true,
            }
            // First those who ask: what they have changed is among the events
            // that are there afterwards.
            while let Ok(ask) = self.asked.try_recv() {
                asks.push(ask);
            }
            let Gathered {
                records,
                revision,
                leases,
                of_raft,
            } = self.gather(first);
            let mut written = self.append(&records).await;
            if written.is_ok() {
                (self.revision, self.gap) = (revision, false);
            } else {
                self.store.put_back_lease_changes(leases);
                self.store.put_back_carried_out(of_raft);
            }
            if self.lacks_keys {
                self.waits = true;
                let keys = everything(&self.store);
                let mut records = records_of_leases(&self.store);
                records.extend(keys.iter().flat_map(record_of_key));
                let all = self.append(&records).await;
                self.lacks_keys = all.is_err();
                written = written.and(all);
            }
            // Those who watch hear of it now, and of what the log lacks when there is
            // a snapshot that has it.
            if !self.gap && !self.waits {
                self.store.is_kept_up_to(revision);
            }
            // A snapshot has what the log could not take.
            snapshot |= self.auth != Some(self.store.auth_state());
            snapshot |= self.gap || self.waits || asks.iter().any(|ask| ask.snapshot);
            let done = match snapshot {
                true => self.snapshot().await,
                false => written.map_err(anyhow::Error::from),
            };
            let done = done.map_err(|e| format!("{e:#}"));
            if done.is_ok() {
                self.store.is_kept_up_to(revision);
            }
            if let Err(error) = &done {
                warn!(error, "what has changed in etcd is not on the disk");
            }
            for ask in asks {
                let _ = ask.answer.send(done.clone());
            }
        }
    }

    /// Records of everything that has changed so far, `first` before the others,
    /// the revision they go up to, and the leases that are among them.
    fn gather(&mut self, first: Option<WatchEvent>) -> Gathered {
        let mut events: Vec<WatchEvent> = first.into_iter().collect();
        // Nobody is in the middle of telling what a revision has changed.
        let nobody_else = self.store.writer();
        loop {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                // More has changed at once than the channel holds.
                Err(TryRecvError::Lagged(_)) => self.gap = true,
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        if self.gap {
            let missed = self.changes_from(self.revision + 1);
            events = missed.unwrap_or_else(|| {
                warn!(
                    "the log of etcd lacks changes that were compacted before it had them; it \
                     gets every key there is, and the snapshot has everything"
                );
                self.lacks_keys = true;
                Vec::new()
            });
        }
        let revision = self.store.current_revision();
        let leases = self.store.take_lease_changes();
        let of_raft = self.store.take_carried_out();
        drop(nobody_else);
        let last = events.last().map_or(self.revision, |e| e.kv.mod_revision);
        let revisions = events.chunk_by(|a, b| a.kv.mod_revision == b.kv.mod_revision);
        // A lease comes before the keys that are attached to it, and goes after
        // them: wherever a write is cut off, no key is without its lease.
        let (come, gone): (Vec<_>, Vec<_>) = leases.iter().partition(|(_, ttl)| ttl.is_some());
        let of_leases = |leases: Vec<(i64, Option<i64>)>| {
            let records = leases.into_iter();
            records.flat_map(|(id, ttl)| record_of_lease(id, ttl, revision))
        };
        // The last entry of Raft that belongs to these revisions.
        let named = |revisions: RangeInclusive<u64>| {
            let last = of_raft.range(revisions).next_back();
            let last = last.filter(|_| !self.lacks_changes());
            last.map_or(Vec::new(), |(at, entry)| record_of_carried_out(*entry, *at))
        };
        let mut records: Vec<u8> = of_leases(come).collect();
        records.extend(named(0..=self.revision));
        for changes in revisions {
            let revision = changes[0].kv.mod_revision;
            records.extend(named(revision..=revision));
            records.extend(record_of(changes));
        }
        // What is not among the events has a revision, too, and nobody else gets
        // that one after a restart.
        if last < revision {
            records.extend(mark(revision));
        }
        records.extend(of_leases(gone));
        Gathered {
            records,
            revision,
            leases: leases.into_iter().map(|(id, _)| id).collect(),
            of_raft,
        }
    }

    /// Something that has changed is not in the log, and will be in the next snapshot
    /// alone. So nothing behind it counts as carried out before there is one, and that
    /// says itself how far it goes.
    fn lacks_changes(&self) -> bool {
        self.lacks_keys || self.waits
    }

    /// What has changed from a revision on; `None` if some of it is compacted.
    fn changes_from(&self, revision: u64) -> Option<Vec<WatchEvent>> {
        let every_key = WatchConfig {
            watch_id: 0,
            key: b"\0".to_vec(),
            range_end: Some(b"\0".to_vec()),
            start_revision: None,
            prev_kv: false,
        };
        let changes = self.store.events_since(&every_key, revision).ok()?;
        // Of the deletions at the revision itself a compaction leaves nothing.
        (self.store.compaction_revision() < revision).then_some(changes)
    }

    /// Writes `records` at the end of the log and waits until they are on the
    /// disk. If that fails, the log is as it was, and there is a gap. A log that
    /// somebody has made shorter goes on at its end.
    async fn append(&mut self, records: &[u8]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let written = async {
            // Behind the last whole record, whatever happened the last time.
            let length = self.file.metadata().await?.len();
            if length < self.length {
                warn!(
                    length,
                    was = self.length,
                    "somebody has made the log of etcd shorter"
                );
                (self.length, self.lacks_keys) = (length, true);
            } else if length > self.length {
                self.file.set_len(self.length).await?;
            }
            let begun = Instant::now();
            self.file.write_all(records).await?;
            self.file.flush().await?;
            let written = Instant::now();
            self.numbers.write.observe((written - begun).as_secs_f64());
            self.file.sync_data().await?;
            self.numbers.sync.observe(written.elapsed().as_secs_f64());
            io::Result::Ok(())
        };
        match written.await {
            Ok(()) => {
                self.length += records.len() as u64;
                self.numbers.bytes.inc_by(records.len() as i64);
            }
            Err(e) => {
                self.numbers.failures.inc();
                self.gap = true;
                let _ = self.file.set_len(self.length).await;
                return Err(e);
            }
        }
        Ok(())
    }

    /// Writes a mark and then the snapshot it is about.
    async fn snapshot(&mut self) -> Result<()> {
        let mark = mark(self.store.current_revision());
        self.append(&mark).await?;
        let auth = self.store.auth_state();
        persist_etcd_snapshot(&self.data_dir, &self.store).await?;
        (self.waits, self.auth) = (false, Some(auth));
        self.store.auth_is_kept(auth);
        Ok(())
    }
}

// ── The answers ──────────────────────────────────────────────────────────────

/// The `routes` of etcd, with the answer to a change when it is on the disk.
pub fn keeping(routes: Router, store: Arc<KvStore>, log: EtcdLog) -> Router {
    routes.layer(from_fn_with_state((store, log), until_it_is_kept))
}

/// They are answered with success if it is so already, and that can be from a
/// request before that did not get to the disk.
const SAY_THAT_IT_IS_SO: [&str; 6] = [
    "/etcdserverpb.Auth/AuthEnable",
    "/etcdserverpb.Auth/AuthDisable",
    "/etcdserverpb.Auth/UserGrantRole",
    "/api/etcd/v3/auth/enable",
    "/api/etcd/v3/auth/disable",
    "/api/etcd/v3/auth/user/grant",
];

async fn until_it_is_kept(
    State((store, log)): State<(Arc<KvStore>, EtcdLog)>,
    request: Request,
    next: Next,
) -> Response {
    let before = store.state();
    let is_grpc = is_grpc(&request);
    let says_so = SAY_THAT_IT_IS_SO.contains(&request.uri().path());
    let response = next.run(request).await;
    // Also for one that has changed nothing: it can tell of a change that
    // somebody else has made at this moment.
    if store.is_kept() {
        return response;
    }
    let says_so = says_so && response.status().is_success();
    let has_changed = says_so || store.state() != before;
    match log.is_kept().await {
        Ok(()) => response,
        Err(_) if !has_changed => response,
        Err(e) => {
            let message = format!("this has changed, but it is not on the disk: {e:#}");
            if is_grpc {
                // Internal.
                return grpc_error(13, &message);
            }
            (StatusCode::INTERNAL_SERVER_ERROR, message + "\n").into_response()
        }
    }
}

#[cfg(test)]
mod older_logs;

#[cfg(test)]
mod tests {
    use super::*;
    use cave_etcd::snap_db::save_from_store;

    fn record<'a>(op: u8, revision: u64, key: &'a str, value: &'a str) -> Record<'a> {
        Record {
            op,
            revision,
            key: key.as_bytes(),
            value: value.as_bytes(),
            older: false,
            continues: false,
            lease: None,
        }
    }

    fn put<'a>(revision: u64, key: &'a str, value: &'a str) -> Record<'a> {
        record(PUT, revision, key, value)
    }

    fn mark_at(revision: u64) -> Record<'static> {
        record(MARK, revision, "", "")
    }

    fn log(records: &[Record]) -> Vec<u8> {
        records.iter().flat_map(Record::encode).collect()
    }

    /// The records in a log, and where the last whole one ends.
    fn records_in(log: &[u8]) -> (Vec<Record<'_>>, usize) {
        let (records, found) = read(log);
        let records = records.into_iter().map(|(_, record)| record);
        (records.collect(), found.whole)
    }

    /// A client of etcd looks for it in the status of gRPC.
    #[tokio::test]
    async fn who_asks_is_told_that_a_change_is_not_kept() {
        use axum::routing::post;
        use tower::ServiceExt;
        let store = Arc::new(KvStore::new());
        let change = |State(store): State<Arc<KvStore>>| async move {
            store.put(&put_request("k", "x"));
        };
        let routes = Router::new().route("/", post(change));
        let routes = routes.route("/look", post(|| async {}));
        // Nobody writes this log.
        store.has_a_log();
        let (asks, _) = mpsc::unbounded_channel();
        let routes = keeping(routes.with_state(store.clone()), store, EtcdLog { asks });
        let ask_at = |path: &str, kind: &str| {
            let request = Request::post(path).header("content-type", kind);
            routes
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
        };
        let ask = |kind| ask_at("/", kind);
        let answer = ask("application/json").await.unwrap();
        assert_eq!(answer.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let answer = ask("application/grpc").await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let header = |name: &str| answer.headers()[name].to_str().unwrap();
        assert_eq!(header("content-type"), "application/grpc");
        assert_eq!(header("grpc-status"), "13");
        assert!(header("grpc-message").contains("is not on the disk"));
        // Whoever only looks has an answer all the same.
        let answer = ask_at("/look", "application/json").await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
    }

    #[test]
    fn record_roundtrips_through_decode() {
        let new = put(42, "hello", "world");
        let bytes = new.encode();
        assert_eq!(records_in(&bytes), (vec![new], bytes.len()));
        let bytes = older(&[new]);
        let old = Record { older: true, ..new };
        assert_eq!(records_in(&bytes), (vec![old], bytes.len()));
    }

    #[test]
    fn replay_handles_partial_trailing_record() {
        let mut bytes = log(&[put(1, "a", "v1"), put(2, "b", "v2")]);
        // truncate the last byte to simulate a partial fsync
        bytes.pop();
        let (records, whole) = records_in(&bytes);
        assert_eq!(records, [put(1, "a", "v1")]);
        assert_eq!(whole, put(1, "a", "v1").encode().len());
    }

    /// The lengths in a record have to fit each other.
    #[test]
    fn what_is_no_record_is_left_out() {
        let good = put(1, "a", "v1");
        for length in [0, 1, 16, 18, 19, u32::MAX] {
            let mut bad = put(2, "b", "v2").encode();
            bad[..4].copy_from_slice(&length.to_le_bytes());
            bad.extend([0; 40]);
            let bytes = [good.encode(), bad].concat();
            assert_eq!(records_in(&bytes).0, [good], "{length}");
        }
    }

    /// The records of a program from before there were marks, as it writes them.
    fn older(records: &[Record]) -> Vec<u8> {
        let mut log = Vec::new();
        for record in records {
            let (key, value) = (record.key, record.value);
            let length = |bytes: &[u8]| (bytes.len() as u32).to_le_bytes();
            log.extend((17 + (key.len() + value.len()) as u32).to_le_bytes());
            log.push(record.op);
            log.extend(record.revision.to_le_bytes());
            log.extend([length(key), length(value)].concat());
            log.extend([key, value].concat());
        }
        log
    }

    /// The store that a start finds, with a snapshot that `saved` was in and a
    /// log.
    async fn found(saved: Option<&[Record<'_>]>, log: Vec<u8>) -> Vec<String> {
        let folder = tempfile::TempDir::new().unwrap();
        let files = Files::of(folder.path());
        std::fs::create_dir(&files.folder).unwrap();
        if let Some(saved) = saved {
            let store = KvStore::new();
            for record in saved {
                match record.op {
                    PUT => store.restore_put(record.key, record.value, record.revision),
                    _ => store.continue_after(record.revision),
                }
            }
            std::fs::write(files.snapshot(), save_from_store(&store, 0)).unwrap();
        }
        std::fs::write(files.log(), log).unwrap();
        let (store, _) = restore(folder.path()).await.unwrap();
        let kvs = everything(&store);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let shown = kvs.iter().map(|kv| {
            let (key, value) = (text(&kv.key), text(&kv.value));
            format!("{key}={value} at {}", kv.mod_revision)
        });
        let end = format!("then {}", store.current_revision() + 1);
        shown.chain([end]).collect()
    }

    /// What stands before the mark is in the snapshot, whatever the snapshot
    /// says about it: `b` is gone.
    #[tokio::test]
    async fn what_stands_before_the_mark_is_not_repeated() {
        let saved = [put(2, "a", "v2"), mark_at(4)];
        let log = log(&[
            put(2, "a", "v2"),
            put(3, "b", "v3"),
            mark_at(4),
            put(5, "c", "v5"),
        ]);
        let expected = ["a=v2 at 2", "c=v5 at 5", "then 6"];
        assert_eq!(found(Some(&saved), log).await, expected);
    }

    /// Between the mark and the snapshot more can happen. The snapshot has it,
    /// and says so with its revision.
    #[tokio::test]
    async fn what_the_snapshot_does_not_have_is_repeated() {
        let saved = [put(2, "a", "v2"), put(3, "b", "v3"), mark_at(5)];
        let log = log(&[
            mark_at(3),
            put(4, "gone", "v4"),
            record(DELETE, 5, "gone", ""),
            put(6, "a", "v6"),
            record(DELETE, 7, "b", ""),
            put(8, "c", "v8"),
        ]);
        let expected = ["a=v6 at 6", "c=v8 at 8", "then 9"];
        assert_eq!(found(Some(&saved), log).await, expected);
    }

    /// The mark stands there before its snapshot is written, and that can fail.
    #[tokio::test]
    async fn a_mark_without_its_snapshot_does_not_count() {
        let saved = [put(2, "a", "v2")];
        let log = log(&[mark_at(2), put(3, "a", "v3"), mark_at(3), put(4, "b", "v4")]);
        let expected = ["a=v3 at 3", "b=v4 at 4", "then 5"];
        assert_eq!(found(Some(&saved), log).await, expected);
    }

    /// In a copy that was made while the cluster ran the snapshot can be newer
    /// than all of the log: `b` was deleted in between.
    #[tokio::test]
    async fn a_log_that_ends_before_the_snapshot_adds_nothing() {
        let saved = [put(2, "a", "v2"), mark_at(9)];
        let log = log(&[mark_at(1), put(2, "a", "v2"), put(3, "b", "v3")]);
        let expected = ["a=v2 at 2", "then 10"];
        assert_eq!(found(Some(&saved), log).await, expected);
    }

    /// A program from before there were marks began to count anew at every
    /// start: 3 comes after 11.
    #[tokio::test]
    async fn without_a_mark_the_order_of_the_log_counts() {
        let log = older(&[
            put(10, "a", "first"),
            put(11, "b", "first"),
            put(3, "a", "last"),
            record(DELETE, 4, "b", ""),
        ]);
        let expected = ["a=last at 14", "then 16"];
        assert_eq!(found(None, log.clone()).await, expected);
        let saved = [put(2, "a", "first"), put(3, "b", "first")];
        assert_eq!(found(Some(&saved), log).await, expected);
    }

    /// Somebody goes back to such a program, and forward again. What that one
    /// has written came last, whatever its numbers say.
    #[tokio::test]
    async fn what_an_older_program_has_written_in_between_counts() {
        let [a, b, c] = [(2, "a"), (3, "b"), (4, "c")].map(|(n, key)| put(n, key, "first"));
        let first = log(&[mark_at(1), a, b, c, mark_at(4)]);
        let then = older(&[put(4, "a", "last"), record(DELETE, 5, "b", "")]);
        let log = [first, then].concat();
        let expected = ["a=last at 9", "c=first at 8", "then 11"];
        // It ended before its first snapshot.
        assert_eq!(found(Some(&[a, b, c]), log.clone()).await, expected);
        // Its snapshot has numbers of its own.
        let last = [put(1, "c", "first"), put(4, "a", "last")];
        assert_eq!(found(Some(&last), log.clone()).await, expected);
        assert_eq!(found(None, log).await, expected);
    }

    /// The snapshot is one from a backup, older than every mark.
    #[tokio::test]
    async fn an_older_snapshot_gets_everything_from_the_log() {
        let saved = [put(2, "a", "first"), put(3, "b", "first")];
        let before = older(&[put(2, "a", "second"), put(3, "c", "second")]);
        let log = [before, log(&[mark_at(7), put(8, "c", "last")])].concat();
        let expected = ["a=second at 9", "b=first at 3", "c=last at 11", "then 12"];
        assert_eq!(found(Some(&saved), log).await, expected);
    }

    /// A record that cannot be read is no reason to give up those behind it.
    #[tokio::test]
    async fn what_stands_behind_a_damaged_record_is_repeated() {
        let mut damaged = put(3, "b", "v3").encode();
        damaged[4 + 9] = 200;
        let zeros = vec![0; 8];
        let (first, last) = (put(2, "a", "v2"), put(4, "c", "v4"));
        let log = [first.encode(), damaged, zeros, last.encode()].concat();
        let expected = ["a=v2 at 5", "c=v4 at 6", "then 7"];
        assert_eq!(found(None, log).await, expected);
    }

    /// One program ends while the next one starts. What the first one has
    /// written meanwhile is not in the store of the second one.
    #[tokio::test]
    async fn a_log_that_somebody_else_writes_is_left_alone() {
        let folder = tempfile::TempDir::new().unwrap();
        let log = Files::of(folder.path()).log();
        let (store, found) = restore(folder.path()).await.unwrap();
        let first = EtcdLog::open(folder.path(), store.clone(), found, Log::default()).await;
        let first = first.unwrap();
        let (second, found) = restore(folder.path()).await.unwrap();
        store.put(&cave_etcd::models::PutRequest {
            key: "k".into(),
            value: "x".into(),
            lease: None,
            prev_kv: false,
        });
        first.is_kept().await.unwrap();
        let written = std::fs::read(&log).unwrap();
        let error = EtcdLog::open(folder.path(), second, found, Log::default()).await;
        let error = format!("{:#}", error.unwrap_err());
        assert!(error.contains("start this one again"), "{error}");
        assert_eq!(std::fs::read(&log).unwrap(), written);
        let (third, found) = restore(folder.path()).await.unwrap();
        assert_eq!(third.current_revision(), store.current_revision());
        EtcdLog::open(folder.path(), third, found, Log::default())
            .await
            .unwrap();
    }

    // ── Whole revisions ──────────────────────────────────────────────────

    fn put_request(key: &str, value: &str) -> cave_etcd::models::PutRequest {
        cave_etcd::models::PutRequest {
            key: key.into(),
            value: value.into(),
            lease: None,
            prev_kv: false,
        }
    }

    fn delete_request(key: &str, end: &str) -> cave_etcd::models::DeleteRangeRequest {
        cave_etcd::models::DeleteRangeRequest {
            key: key.into(),
            range_end: Some(end.into()),
            prev_kv: false,
        }
    }

    /// Every key with its revisions, and the revision of the store.
    fn state_of(store: &KvStore) -> String {
        let state = (everything(store), store.current_revision());
        serde_json::to_string(&state).unwrap()
    }

    /// The last thing that a cluster has done before it was killed.
    struct LastRequest {
        folder: tempfile::TempDir,
        log: Vec<u8>,
        /// Where what it has written begins.
        begin: usize,
        before: String,
        after: String,
    }

    impl LastRequest {
        async fn of(prepare: impl FnOnce(&KvStore), last: impl FnOnce(&KvStore)) -> Self {
            let folder = tempfile::TempDir::new().unwrap();
            let (store, found) = restore(folder.path()).await.unwrap();
            let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
            let log = log.await.unwrap();
            let file = Files::of(folder.path()).log();
            prepare(&store);
            log.is_kept().await.unwrap();
            let begin = std::fs::read(&file).unwrap().len();
            let before = state_of(&store);
            last(&store);
            log.is_kept().await.unwrap();
            let after = state_of(&store);
            assert_ne!(after, before);
            Self {
                log: std::fs::read(&file).unwrap(),
                folder,
                begin,
                before,
                after,
            }
        }

        /// What a start finds, with every revision, if only so much of the log
        /// is there.
        async fn cut_at(&self, length: usize) -> String {
            let file = Files::of(self.folder.path()).log();
            std::fs::write(file, &self.log[..length]).unwrap();
            let (store, _) = restore(self.folder.path()).await.unwrap();
            state_of(&store)
        }
    }

    /// The transaction deletes `c` and puts it again, so a part of it would be a
    /// store without `c`, which there never was.
    #[tokio::test]
    async fn a_transaction_is_there_as_a_whole_or_not_at_all() {
        use cave_etcd::models::{RequestOp, TxnRequest};
        let prepare = |store: &KvStore| {
            for key in ["a", "b", "c", "d"] {
                store.put(&put_request(key, "before"));
            }
        };
        let last = LastRequest::of(prepare, |store| {
            let success = vec![
                RequestOp::DeleteRange(delete_request("b", "\0")),
                RequestOp::Put(put_request("c", "after")),
                RequestOp::Put(put_request("e", "after")),
            ];
            let (compare, failure) = (Vec::new(), Vec::new());
            store.txn(&TxnRequest {
                compare,
                success,
                failure,
            });
        })
        .await;
        assert!(last.log.len() > last.begin + 40);
        for length in last.begin..last.log.len() {
            assert!(last.cut_at(length).await == last.before, "{length}");
        }
        assert!(last.cut_at(last.log.len()).await == last.after);
    }

    /// The same with more keys than the channel holds.
    #[tokio::test]
    async fn a_deletion_of_many_keys_is_there_as_a_whole_or_not_at_all() {
        let prepare = |store: &KvStore| {
            for n in 0..6000 {
                store.put(&put_request(&format!("{n:04}"), "x"));
            }
        };
        let last = LastRequest::of(prepare, |store| {
            store.delete_range(&delete_request("0", "\0"));
        })
        .await;
        let length = last.log.len();
        let some = (last.begin..length).step_by((length - last.begin) / 20);
        for length in some.chain([length - 1]) {
            assert!(last.cut_at(length).await == last.before, "{length}");
        }
        assert!(last.cut_at(length).await == last.after);
    }

    /// Also when the log is repeated from its beginning, with new revisions.
    #[tokio::test]
    async fn a_transaction_that_is_repeated_is_one_revision() {
        use cave_etcd::models::{RequestOp, TxnRequest};
        let last = LastRequest::of(
            |store| {
                store.put(&put_request("a", "x"));
            },
            |store| {
                let puts = ["b", "c"].map(|key| RequestOp::Put(put_request(key, "x")));
                store.txn(&TxnRequest {
                    compare: Vec::new(),
                    success: puts.to_vec(),
                    failure: Vec::new(),
                });
            },
        )
        .await;
        let expected = ["a=x at 4", "b=x at 5", "c=x at 5", "then 6"];
        assert_eq!(found(None, last.log).await, expected);
    }

    /// They are compacted before the log has them, so the snapshot has to.
    #[tokio::test]
    async fn many_changes_that_are_compacted_at_once_are_kept() {
        let last = LastRequest::of(
            |store| {
                store.put(&put_request("gone", "x"));
            },
            |store| {
                for n in 0..6000 {
                    store.put(&put_request(&format!("{n:04}"), "x"));
                }
                store.delete_range(&delete_request("g", "\0"));
                store.compact(store.current_revision());
            },
        )
        .await;
        assert!(last.cut_at(last.log.len()).await == last.after);
    }

    /// The same with one request that deletes a key and puts it again: at its
    /// own revision a compaction leaves only the put.
    #[tokio::test]
    async fn a_transaction_that_is_compacted_at_once_is_kept() {
        use cave_etcd::models::{RequestOp, TxnRequest};
        let prepare = |store: &KvStore| {
            for n in 0..6000 {
                store.put(&put_request(&format!("{n:04}"), "x"));
            }
        };
        let last = LastRequest::of(prepare, |store| {
            let success = vec![
                RequestOp::DeleteRange(delete_request("0", "\0")),
                RequestOp::Put(put_request("0000", "x")),
            ];
            let (compare, failure) = (Vec::new(), Vec::new());
            store.txn(&TxnRequest {
                compare,
                success,
                failure,
            });
            store.compact(store.current_revision());
        })
        .await;
        assert!(last.cut_at(last.log.len()).await == last.after);
    }

    /// The same while no snapshot can be written. Nobody is told that they are
    /// kept, not after the next change either, until there is one.
    #[tokio::test]
    async fn what_only_a_snapshot_can_have_waits_for_one() {
        let folder = tempfile::TempDir::new().unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let log = log.await.unwrap();
        // The draft of a snapshot has this name.
        let in_its_way = Files::of(folder.path()).folder.join("snapshot.bin.tmp");
        std::fs::create_dir(&in_its_way).unwrap();
        for n in 0..6000 {
            store.put(&put_request(&format!("{n:04}"), "x"));
        }
        store.compact(store.current_revision());
        assert!(log.is_kept().await.is_err());
        store.put(&put_request("later", "x"));
        assert!(log.is_kept().await.is_err());
        // Nor does anybody who watches hear of them.
        assert_eq!(store.kept_revision(), 1);
        std::fs::remove_dir(&in_its_way).unwrap();
        log.is_kept().await.unwrap();
        assert_eq!(store.kept_revision(), store.current_revision());
        let (again, _) = restore(folder.path()).await.unwrap();
        assert!(state_of(&again) == state_of(&store));
    }

    // ── How far it is in the log of Raft ─────────────────────────────────

    /// What the entry of the log of Raft with this index does.
    fn carry_out(store: &KvStore, index: u64) {
        let writer = store.writer();
        let put = |key| drop(writer.put(&put_request(key, &index.to_string())));
        match index % 6 {
            _ if index == 1 => put("ONCE"),
            1 | 5 => put("a"),
            2 => put("b"),
            3 => drop(writer.delete_range(&delete_request("b", "\0"))),
            // Nothing is there, so there is no revision either.
            4 => drop(writer.delete_range(&delete_request("c", "\0"))),
            // What a new leader begins with.
            _ => {}
        }
        writer.has_carried_out(ConsistentEntry { index, term: 3 });
    }

    /// What some entries have left: the files, and for each entry the store and the
    /// snapshot with it.
    struct Entries {
        folder: tempfile::TempDir,
        states: Vec<String>,
        snapshots: Vec<Vec<u8>>,
        /// Where what they have written begins.
        begin: usize,
        log: Vec<u8>,
    }

    impl Entries {
        const LAST: u64 = 12;

        /// So many of them are written at once.
        async fn of(at_once: u64) -> Self {
            let folder = tempfile::TempDir::new().unwrap();
            let (store, found) = restore(folder.path()).await.unwrap();
            let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
            let log = log.await.unwrap();
            let file = Files::of(folder.path()).log();
            let begin = std::fs::read(&file).unwrap().len();
            let mut states = vec![state_of(&store)];
            let mut snapshots = vec![save_from_store(&store, 0)];
            for index in 1..=Self::LAST {
                carry_out(&store, index);
                states.push(state_of(&store));
                snapshots.push(save_from_store(&store, 0));
                if index % at_once == 0 {
                    log.is_kept().await.unwrap();
                }
            }
            Self {
                log: std::fs::read(&file).unwrap(),
                folder,
                states,
                snapshots,
                begin,
            }
        }

        /// What a start finds with so much of the log and with the snapshot that was
        /// made after this entry.
        async fn start(&self, length: usize, snapshot: usize) -> (Arc<KvStore>, Found) {
            self.start_with(&self.log[..length], snapshot).await
        }

        async fn start_with(&self, log: &[u8], snapshot: usize) -> (Arc<KvStore>, Found) {
            let files = Files::of(self.folder.path());
            std::fs::write(files.log(), log).unwrap();
            std::fs::write(files.snapshot(), &self.snapshots[snapshot]).unwrap();
            restore(self.folder.path()).await.unwrap()
        }

        /// The node goes on with all entries that are not carried out yet.
        async fn go_on(&self, store: &Arc<KvStore>, found: Found) {
            let folder = self.folder.path();
            let log = EtcdLog::open(folder, store.clone(), found, Log::default());
            let log = log.await.unwrap();
            for index in store.carried_out().index + 1..=Self::LAST {
                carry_out(store, index);
            }
            log.is_kept().await.unwrap();
        }
    }

    /// Wherever the last write is cut off, and also when the snapshot is newer than
    /// the log: it is the store that there was with the entry that it names.
    #[tokio::test]
    async fn a_start_has_the_changes_up_to_the_entry_that_it_names() {
        for at_once in [1, 4] {
            let entries = Entries::of(at_once).await;
            for length in entries.begin..=entries.log.len() {
                // Every record is longer than three bytes, so all of them meet it.
                let snapshot = [0, 5, 9][length % 3];
                let (store, _) = entries.start(length, snapshot).await;
                let named = store.carried_out().index as usize;
                let what = format!("{length} of the log, snapshot {snapshot}: {named}");
                assert!(named >= snapshot, "{what}");
                assert_eq!(state_of(&store), entries.states[named], "{what}");
            }
            let (store, _) = entries.start(entries.log.len(), 0).await;
            assert_eq!(store.carried_out().index, Entries::LAST);
        }
    }

    /// So a node that was stopped has every revision that the others have.
    #[tokio::test]
    async fn a_node_that_was_stopped_goes_on_like_one_that_was_not() {
        let entries = Entries::of(4).await;
        let whole = entries.log.len();
        for length in (entries.begin..whole).step_by(23).chain([whole]) {
            let (store, found) = entries.start(length, 0).await;
            entries.go_on(&store, found).await;
            let last = entries.states.last().unwrap();
            assert_eq!(&state_of(&store), last, "{length}");
            let (again, _) = restore(entries.folder.path()).await.unwrap();
            assert_eq!(&state_of(&again), last, "{length}");
            assert_eq!(again.carried_out().index, Entries::LAST, "{length}");
        }
    }

    /// The keys with their values, without the revisions.
    fn values(store: &KvStore) -> Vec<(Vec<u8>, Vec<u8>)> {
        let all = everything(store).into_iter();
        all.map(|kv| (kv.key, kv.value)).collect()
    }

    /// After a power cut a write can have zeros in its middle, and its end is there.
    /// Then a change is missing in front of entries that are named.
    #[tokio::test]
    async fn a_change_that_is_missing_in_the_log_is_carried_out_again() {
        let entries = Entries::of(Entries::LAST).await;
        let (whole, _) = entries.start(entries.log.len(), 0).await;
        let (records, _) = read(&entries.log);
        let mut hidden = 0;
        for (at, record) in records.iter().filter(|(at, _)| *at >= entries.begin) {
            let mut log = entries.log.clone();
            log[*at..at + record.encode().len()].fill(0);
            let (store, found) = entries.start_with(&log, 0).await;
            hidden += usize::from(values(&store) != values(&whole));
            entries.go_on(&store, found).await;
            assert_eq!(values(&store), values(&whole), "{at}: {record:?}");
            let (again, _) = restore(entries.folder.path()).await.unwrap();
            assert_eq!(values(&again), values(&whole), "{at}: {record:?}");
            assert_eq!(again.carried_out().index, Entries::LAST);
        }
        assert!(hidden > 1);
    }

    /// Somebody has removed the log once, and puts an older snapshot back, or none.
    #[tokio::test]
    async fn what_a_log_does_not_reach_back_to_is_carried_out_again() {
        let entries = Entries::of(1).await;
        let (whole, _) = entries.start(entries.log.len(), 0).await;
        let (records, _) = read(&entries.log);
        let is_later = |(_, record): &&(usize, Record)| {
            record.op == CARRIED_OUT && entry_in(record.key).unwrap().index == 5
        };
        let (later, _) = *records.iter().find(is_later).unwrap();
        for with_a_snapshot in [true, false] {
            let (mut store, mut found) = entries.start_with(&entries.log[later..], 0).await;
            if !with_a_snapshot {
                let folder = entries.folder.path();
                std::fs::remove_file(Files::of(folder).snapshot()).unwrap();
                (store, found) = restore(folder).await.unwrap();
            }
            assert_ne!(values(&store), values(&whole));
            entries.go_on(&store, found).await;
            assert_eq!(values(&store), values(&whole), "{with_a_snapshot}");
        }
    }

    /// An entry whose change was cut off, and then the node is alone and changes
    /// something without Raft: that is not the change of the entry.
    #[tokio::test]
    async fn an_entry_without_its_change_does_not_count_later_either() {
        let entries = Entries::of(1).await;
        let (records, _) = read(&entries.log);
        let of_raft = records.iter().filter(|(_, r)| r.op == CARRIED_OUT);
        let mut dangling = 0;
        for (at, record) in of_raft {
            let length = at + record.encode().len();
            let (store, found) = entries.start(length, 0).await;
            let before = store.carried_out();
            let last_named = entry_in(record.key).unwrap();
            dangling += usize::from(before != last_named);
            let folder = entries.folder.path();
            let log = EtcdLog::open(folder, store.clone(), found, Log::default());
            let log = log.await.unwrap();
            store.put(&put_request("a", "without Raft"));
            log.is_kept().await.unwrap();
            let (again, _) = restore(folder).await.unwrap();
            assert_eq!(again.carried_out(), before, "{last_named:?}");
        }
        assert!(dangling > 3);
    }

    /// What was compacted before the log had it is in the next snapshot alone.
    #[tokio::test]
    async fn what_waits_for_a_snapshot_is_not_named_before() {
        let folder = tempfile::TempDir::new().unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let log = log.await.unwrap();
        carry_out(&store, 1);
        log.is_kept().await.unwrap();
        let in_its_way = Files::of(folder.path()).folder.join("snapshot.bin.tmp");
        std::fs::create_dir(&in_its_way).unwrap();
        for index in 2..=9000 {
            carry_out(&store, index);
        }
        store.compact(store.current_revision());
        for index in 9001..=9003 {
            carry_out(&store, index);
            assert!(log.is_kept().await.is_err());
            let (now, _) = restore(folder.path()).await.unwrap();
            assert_eq!(now.carried_out().index, 1);
        }
        std::fs::remove_dir(&in_its_way).unwrap();
        for index in 9004..=9006 {
            carry_out(&store, index);
            log.is_kept().await.unwrap();
            let (now, _) = restore(folder.path()).await.unwrap();
            assert_eq!(now.carried_out().index, index);
            assert_eq!(state_of(&now), state_of(&store));
        }
    }

    /// The files of one node alone are as they were.
    #[tokio::test]
    async fn without_raft_there_is_no_entry() {
        let folder = tempfile::TempDir::new().unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let log = log.await.unwrap();
        store.put(&put_request("a", "x"));
        log.snapshot().await.unwrap();
        let files = Files::of(folder.path());
        let written = std::fs::read(files.log()).unwrap();
        assert!(read(&written).0.iter().all(|(_, r)| r.op != CARRIED_OUT));
        let snapshot = std::fs::read(files.snapshot()).unwrap();
        let (_, header) = restore_into_store(&snapshot).unwrap();
        assert_eq!(header.version, cave_etcd::snap_db::SNAP_VERSION);
    }

    // ── Leases ───────────────────────────────────────────────────────────

    /// What a start finds: the leases with their TTL, and the keys of each.
    async fn leases_in(snapshot: Option<Vec<u8>>, log: Vec<u8>) -> Vec<(i64, i64, Vec<String>)> {
        let folder = tempfile::TempDir::new().unwrap();
        let files = Files::of(folder.path());
        std::fs::create_dir(&files.folder).unwrap();
        if let Some(snapshot) = snapshot {
            std::fs::write(files.snapshot(), snapshot).unwrap();
        }
        std::fs::write(files.log(), log).unwrap();
        let (store, _) = restore(folder.path()).await.unwrap();
        let mut leases = store.leases_and_ttls();
        leases.sort();
        let kvs = everything(&store);
        let known = |kv: &KeyValue| kv.lease.is_none_or(|id| leases.iter().any(|l| l.0 == id));
        assert!(kvs.iter().all(known));
        let keys = |id| {
            let keys = kvs.iter().filter(move |kv| kv.lease == Some(id));
            keys.map(KeyValue::key_str).collect()
        };
        let leases = leases.iter().map(|(id, ttl)| (*id, *ttl, keys(*id)));
        leases.collect()
    }

    fn event(revision: u64, key: &str, lease: Option<i64>) -> WatchEvent {
        WatchEvent {
            event_type: EventType::Put,
            kv: KeyValue {
                key: key.into(),
                value: "x".into(),
                create_revision: revision,
                mod_revision: revision,
                version: 1,
                lease,
            },
            prev_kv: None,
        }
    }

    fn keys(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|key| key.to_string()).collect()
    }

    #[tokio::test]
    async fn leases_are_in_the_log() {
        let lease = |id, ttl| record_of_lease(id, ttl, 1);
        let log = [
            mark(1),
            lease(7, Some(60)),
            lease(8, Some(90)),
            record_of(&[event(2, "a", Some(7))]),
            record_of(&[event(3, "b", Some(8))]),
            record_of(&[
                event(4, "c", Some(7)),
                event(4, "d", None),
                event(4, "e", Some(7)),
            ]),
            record_of(&[event(5, "c", None)]),
            lease(8, None),
        ]
        .concat();
        let expected = vec![(7, 60, keys(&["a", "e"]))];
        assert_eq!(leases_in(None, log.clone()).await, expected);
        // The mark is about a snapshot, but the leases have no revision.
        let empty = save_from_store(&KvStore::new(), 0);
        assert_eq!(leases_in(Some(empty), log).await, expected);
    }

    #[tokio::test]
    async fn no_key_is_there_without_its_lease() {
        let first = [mark(1), record_of_lease(7, Some(60), 1)].concat();
        let one = record_of(&[event(2, "a", Some(7))]);
        let two = record_of(&[event(2, "a", Some(7)), event(2, "b", Some(7))]);
        for (put, expected) in [(one, keys(&["a"])), (two, keys(&["a", "b"]))] {
            let log = [&first[..], &put].concat();
            for length in first.len()..log.len() {
                let log = log[..length].to_vec();
                assert_eq!(records_in(&log).0.len(), 2, "{length}");
                assert_eq!(leases_in(None, log).await, [(7, 60, Vec::new())]);
            }
            assert_eq!(leases_in(None, log).await, [(7, 60, expected)]);
        }
    }

    #[tokio::test]
    async fn leases_are_in_the_snapshot() {
        let store = KvStore::new();
        store.restore_lease(7, 60);
        store.restore_put(b"a", b"x", 2);
        store.restore_attachment(b"a", 7);
        store.restore_put(b"b", b"x", 3);
        let snapshot = save_from_store(&store, 0);
        let expected = vec![(7, 60, keys(&["a"]))];
        assert_eq!(leases_in(Some(snapshot.clone()), mark(3)).await, expected);
        // The second mark is about a snapshot that was not written.
        let log = [mark(3), record_of_lease(8, Some(90), 3), mark(3)].concat();
        let both = [expected[0].clone(), (8, 90, Vec::new())];
        assert_eq!(leases_in(Some(snapshot.clone()), log).await, both);
        // It ended behind the snapshot, and nothing else has changed.
        let log = [mark(3), record_of_lease(7, None, 3)].concat();
        assert_eq!(leases_in(Some(snapshot), log).await, []);
    }

    /// Nothing is kept, and nothing is forgotten: it is written when there is
    /// room again.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_disk_that_is_full_keeps_nothing() {
        let folder = tempfile::TempDir::new().unwrap();
        let store = Arc::new(KvStore::new());
        store.has_a_log();
        let (asks, asked) = mpsc::unbounded_channel();
        let file = OpenOptions::new().append(true).open("/dev/full").await;
        let writer = Writer {
            data_dir: folder.path().to_owned(),
            events: store.subscribe(),
            asked,
            file: file.unwrap(),
            length: 0,
            revision: store.current_revision(),
            gap: false,
            numbers: Log::default(),
            lacks_keys: false,
            waits: false,
            auth: Some(store.auth_state()),
            store: store.clone(),
        };
        tokio::spawn(writer.run());
        let log = EtcdLog { asks };
        assert!(log.is_kept().await.is_ok(), "nothing has changed");
        let lease = cave_etcd::models::LeaseGrantRequest {
            ttl: 60,
            id: Some(7),
        };
        store.writer().lease_grant(&lease).unwrap();
        carry_out(&store, 1);
        for _ in 0..2 {
            assert!(log.is_kept().await.is_err());
            assert!(!store.is_kept());
        }
        assert_eq!(store.take_lease_changes(), [(7, Some(60))]);
        let entry = ConsistentEntry { index: 1, term: 3 };
        assert_eq!(store.take_carried_out(), [(2, entry)].into());
    }

    // ── What a record says about itself ──────────────────────────────────

    /// The power can go while a write is on its way: some of its bytes are zeros
    /// then, at the end or in the middle, and the lengths are right.
    #[tokio::test]
    async fn a_record_with_zeros_in_it_is_no_record() {
        let first = [mark(1), record_of_lease(7, Some(60), 1)].concat();
        let one = record_of(&[event(2, "key", Some(7))]);
        let two = record_of(&[event(2, "key", Some(7)), event(2, "other", None)]);
        let lease = record_of_lease(8, Some(90), 1);
        for last in [one, two, lease, put(2, "key", "value").encode()] {
            let whole = [&first[..], &last].concat();
            for begin in first.len()..whole.len() {
                for end in begin + 1..=whole.len() {
                    let mut log = whole.clone();
                    log[begin..end].fill(0);
                    if log == whole {
                        continue;
                    }
                    let left = leases_in(None, log.clone()).await;
                    assert_eq!(left, [(7, 60, Vec::new())], "{begin}..{end}");
                    let keys = found(None, log).await;
                    assert_eq!(keys.len(), 1, "{begin}..{end}: {keys:?}");
                }
            }
        }
    }

    /// Whether a write was cut off is seen at the last byte.
    #[test]
    fn the_last_byte_of_every_record_is_one() {
        let of_a_key = record_of(&[event(2, "key", Some(7))]);
        for record in [of_a_key, mark(1), record_of_lease(7, None, 1)] {
            assert_eq!(record.last(), Some(&1));
        }
    }

    /// The records of a program from before there were checksums, as it writes
    /// them.
    fn without_checksums(records: &[Record]) -> Vec<u8> {
        let mut log = Vec::new();
        for record in records {
            let mut one = older(&[*record]);
            one.push(1);
            let length = one.len() as u32 - 4;
            one[..4].copy_from_slice(&length.to_le_bytes());
            log.extend(one);
        }
        log
    }

    #[tokio::test]
    async fn records_without_a_checksum_are_read() {
        let change = |op: u8, key: &[u8]| {
            let lengths = [(key.len() as u32).to_le_bytes(), 1u32.to_le_bytes()].concat();
            [&[op], &lengths[..], key, b"x"].concat()
        };
        let changes = [change(PUT, b"b"), change(PUT, b"c")].concat();
        let changes = String::from_utf8(changes).unwrap();
        let old = without_checksums(&[
            mark_at(1),
            put(2, "a", "v2"),
            record(CHANGES, 3, "", &changes),
            record(DELETE, 4, "a", ""),
        ]);
        let expected = ["b=x at 3", "c=x at 3", "d=v5 at 5", "then 6"];
        let log = [old, put(5, "d", "v5").encode()].concat();
        assert_eq!(found(Some(&[mark_at(1)]), log).await, expected);
    }

    /// The number of its kind says how a record ends.
    #[test]
    fn every_record_has_a_checksum() {
        let changes = record_of(&[event(2, "a", Some(7)), event(2, "b", None)]);
        let records = [
            (4, put(2, "a", "x").encode()),
            (5, record(DELETE, 2, "a", "").encode()),
            (6, mark(1)),
            (7, changes),
            (8, record_of(&[event(2, "a", Some(7))])),
            (9, record_of_lease(7, Some(60), 1)),
            (10, record_of_lease(7, None, 1)),
        ];
        for (kind, record) in records {
            assert_eq!(record[4], kind);
            assert!(is_complete(&record[4..]), "{kind}");
            for at in 4..record.len() {
                let mut other = record.clone();
                other[at] ^= 1;
                assert_eq!(records_in(&other).0, [], "{kind}, byte {at}");
            }
        }
    }

    /// The last record is cut off if its bytes are not what was written, and is
    /// kept in a file of its own.
    #[tokio::test]
    async fn a_record_that_does_not_fit_its_checksum_is_cut_off() {
        let folder = tempfile::TempDir::new().unwrap();
        let files = Files::of(folder.path());
        std::fs::create_dir(&files.folder).unwrap();
        let first = log(&[mark_at(1), put(2, "a", "v2")]);
        let mut last = put(3, "b", "a longer value").encode();
        last[30..34].fill(0);
        std::fs::write(files.log(), [&first[..], &last].concat()).unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let _log = log.await.unwrap();
        let written = std::fs::read(files.log()).unwrap();
        // Without a snapshot the revisions are new ones.
        assert_eq!(written, [first, mark(store.current_revision())].concat());
        let cut = std::fs::read(files.folder.join("wal.log.cut-1")).unwrap();
        assert_eq!(cut, last);
    }

    /// More had changed when the first snapshot was made than its mark says, and
    /// the second one was not written.
    #[tokio::test]
    async fn a_lease_behind_a_snapshot_that_is_newer_than_its_mark_is_there() {
        let store = KvStore::new();
        store.restore_put(b"a", b"x", 6);
        let snapshot = save_from_store(&store, 0);
        let log = [
            mark(5),
            record_of(&[event(6, "a", None)]),
            record_of_lease(8, Some(90), 6),
            mark(6),
            record_of(&[event(7, "b", Some(8))]),
        ];
        let expected = [(8, 90, keys(&["b"]))];
        assert_eq!(leases_in(Some(snapshot), log.concat()).await, expected);
    }

    /// A lease that ended and was granted again with its number.
    #[tokio::test]
    async fn a_lease_that_comes_again_keeps_its_keys() {
        let log = [
            mark(1),
            record_of_lease(7, Some(60), 1),
            record_of_lease(7, None, 1),
            record_of_lease(7, Some(90), 1),
            record_of(&[event(2, "a", Some(7))]),
        ];
        assert_eq!(leases_in(None, log.concat()).await, [(7, 90, keys(&["a"]))]);
    }

    /// The log gets every key there is when somebody has emptied it, and the
    /// leases with them: it has everything without a snapshot, too.
    #[tokio::test]
    async fn a_log_that_was_emptied_gets_the_leases_too() {
        let folder = tempfile::TempDir::new().unwrap();
        let files = Files::of(folder.path());
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let log = log.await.unwrap();
        let lease = cave_etcd::models::LeaseGrantRequest {
            ttl: 60,
            id: Some(7),
        };
        store.writer().lease_grant(&lease).unwrap();
        let mut request = put_request("leased", "x");
        request.lease = Some(7);
        store.put(&request);
        log.is_kept().await.unwrap();
        std::fs::write(files.log(), b"").unwrap();
        store.put(&put_request("other", "x"));
        log.is_kept().await.unwrap();
        let written = std::fs::read(files.log()).unwrap();
        assert_eq!(leases_in(None, written).await, [(7, 60, keys(&["leased"]))]);
    }

    /// Somebody has taken the log away, and later the snapshot is gone: the new
    /// log has what the snapshot had.
    #[tokio::test]
    async fn a_new_log_gets_the_leases_of_the_snapshot() {
        let store = KvStore::new();
        store.restore_lease(7, 60);
        store.restore_put(b"a", b"x", 2);
        store.restore_attachment(b"a", 7);
        let folder = tempfile::TempDir::new().unwrap();
        let files = Files::of(folder.path());
        std::fs::create_dir(&files.folder).unwrap();
        std::fs::write(files.snapshot(), save_from_store(&store, 0)).unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let _log = EtcdLog::open(folder.path(), store, found, Log::default())
            .await
            .unwrap();
        let written = std::fs::read(files.log()).unwrap();
        assert_eq!(leases_in(None, written).await, [(7, 60, keys(&["a"]))]);
    }

    /// They are in the snapshot alone, so an answer waits for one.
    #[tokio::test]
    async fn users_wait_for_a_snapshot() {
        let folder = tempfile::TempDir::new().unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let log = log.await.unwrap();
        let in_its_way = Files::of(folder.path()).folder.join("snapshot.bin.tmp");
        std::fs::create_dir(&in_its_way).unwrap();
        let ann = cave_etcd::models::AuthUserAddRequest {
            name: "ann".into(),
            password: "ann's".into(),
        };
        store.user_add(&ann).unwrap();
        for _ in 0..2 {
            assert!(log.is_kept().await.is_err());
        }
        std::fs::remove_dir(&in_its_way).unwrap();
        log.is_kept().await.unwrap();
        let (again, _) = restore(folder.path()).await.unwrap();
        assert_eq!(again.auth_snapshot().unwrap().users.len(), 1);
    }

    /// Whoever asks again after a 500 is told the same, until it is on the disk.
    #[tokio::test]
    async fn a_change_of_users_that_is_asked_for_again_is_not_kept_either() {
        use tower::ServiceExt;
        let folder = tempfile::TempDir::new().unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let root = |name: &str| cave_etcd::models::AuthUserAddRequest {
            name: name.into(),
            password: "a password".into(),
        };
        store.user_add(&root("root")).unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default());
        let log = log.await.unwrap();
        let routes = cave_etcd::routes::create_router(store.clone());
        let routes = keeping(routes, store.clone(), log);
        let ask = async |path: &str, body: serde_json::Value| {
            let request = Request::post(format!("/api/etcd/v3/auth/{path}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()));
            let answer = routes.clone().oneshot(request.unwrap()).await;
            answer.unwrap().status().as_u16()
        };
        let in_its_way = Files::of(folder.path()).folder.join("snapshot.bin.tmp");
        std::fs::create_dir(&in_its_way).unwrap();
        let grant = serde_json::json!({"user": "root", "role": "root"});
        for _ in 0..2 {
            assert_eq!(ask("user/grant", grant.clone()).await, 500);
        }
        std::fs::remove_dir(&in_its_way).unwrap();
        assert_eq!(ask("user/grant", grant).await, 200);
        let (again, _) = restore(folder.path()).await.unwrap();
        assert_eq!(again.auth_snapshot().unwrap().users[0].roles, ["root"]);
    }
}
