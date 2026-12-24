// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The etcd of a cluster on the disk. After a restart it has the last value of
//! every key, also if the process was killed.
//!
//! * `etcd/snapshot.bin` has what there is at one moment: every key with its
//!   revisions, the leases, and the users and roles ([`cave_etcd::snap_db`]). It is written
//!   at every start, every minute and at the end.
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
//! Record framing (little-endian):
//! ```text
//! u32 record_len    (covers everything after this field)
//! u8  op_type       (0 = Put, 1 = Delete, 2 = Mark, 3 = Changes, 5 = Lease,
//!                    6 = End of a lease)
//! u64 revision      (of the change; of the store, for a mark)
//! u32 key_len
//! u32 value_len
//! key bytes (len = key_len)
//! value bytes (len = value_len)
//! i64 lease         (only of a Put of a key that has one)
//! u32 checksum      (CRC-32 of everything from op_type to here)
//! u8  1             (what was cut off can have zeros at its end)
//! ```
//!
//! An older program has written the 1 without a checksum, and one from before there
//! were marks neither. Both go by the lengths and do not mind what is behind the
//! value.
//!
//! What one request has changed is one revision and one record, so a write that is
//! cut off leaves all of it or nothing. If that is more than one change, the
//! record is one of Changes: it has no key, and its value is one change after
//! another, each of them the op_type (0 or 1), the two lengths, the key and the
//! value. The op_type 4 is a Put with the lease behind its value.
//!
//! The key of the record of a lease is its ID, and the value its TTL; of its end
//! there is no value. Neither has a revision of its own, so all behind the mark are
//! repeated. A program that does not know the kinds 3, 5 and 6 passes them over.

use crate::cluster_access::{grpc_error, is_grpc};
use crate::cluster_files;
use crate::cluster_runtime::persist_etcd_snapshot;
use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use cave_etcd::models::{EventType, WatchConfig, WatchEvent};
use cave_etcd::snap_db::restore_into_store;
use cave_etcd::store::KvStore;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast::{self, error::TryRecvError};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Duration, Instant, MissedTickBehavior, interval_at};
use tracing::{info, warn};

/// The time between two snapshots.
const BETWEEN_SNAPSHOTS: Duration = Duration::from_secs(60);

const PUT: u8 = 0;
const DELETE: u8 = 1;
const MARK: u8 = 2;
const CHANGES: u8 = 3;
/// Among the changes of one revision: a put, with the lease behind the value.
const PUT_WITH_LEASE: u8 = 4;
const LEASE: u8 = 5;
const END_OF_LEASE: u8 = 6;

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
        let mut out = Vec::with_capacity(4 + length);
        out.extend_from_slice(&(length as u32).to_le_bytes());
        out.push(self.op);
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

/// The record in `all`, which is what stands behind its length. `None` if the
/// lengths in it do not fit, or its checksum.
fn record_in(all: &[u8]) -> Option<Record<'_>> {
    let (op, body) = all.split_first()?;
    let (revision, body) = body.split_first_chunk()?;
    let (key, value, end) = key_and_value(body)?;
    let lease = match end {
        // From before there were checksums, and from before there were marks.
        [1] | [] => None,
        [lease @ .., _, _, _, _, 1] => {
            let (summed, checksum) = all[..all.len() - 1].split_last_chunk()?;
            if crc32fast::hash(summed) != u32::from_le_bytes(*checksum) {
                return None;
            }
            match lease {
                [] => None,
                lease => Some(number_in(lease)?),
            }
        }
        _ => return None,
    };
    Some(Record {
        op: *op,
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

/// The records in a log, those of one revision one by one, and where the last
/// whole one ends.
fn records_in(log: &[u8]) -> (Vec<Record<'_>>, usize) {
    let (bodies, whole) = cluster_files::records(log);
    let mut records = Vec::with_capacity(bodies.len());
    for body in bodies {
        let read = record_in(body).and_then(|record| match record.op {
            CHANGES => changes_in(&record),
            _ => Some(vec![record]),
        });
        match read {
            Some(read) => records.extend(read),
            None => warn!(
                bytes = body.len(),
                "the log of etcd has a record that cannot be read"
            ),
        }
    }
    (records, whole)
}

// ── A start ──────────────────────────────────────────────────────────────────

/// What a start has found out about the log.
#[derive(Debug, Clone, Copy)]
pub struct Found {
    /// How long it is.
    length: u64,
    /// Where its last whole record ends.
    whole: u64,
}

/// Reads the store of a cluster. Changes nothing on the disk, so it does no harm
/// while another program runs on the same folder.
pub async fn restore(data_dir: &Path) -> Result<(Arc<KvStore>, Found)> {
    let files = Files::of(data_dir);
    let (snapshot, log) = (files.snapshot(), files.log());
    let (store, saved) = match if_there(&snapshot).await? {
        None => (KvStore::new(), None),
        Some(bytes) => {
            let restored = restore_into_store(&bytes).map_err(|e| anyhow!("{e}"));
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
    let (records, whole) = records_in(&bytes);
    // The next change comes after everything that somebody can have seen.
    let highest = records.iter().map(|record| record.revision).max();
    store.continue_after(highest.unwrap_or(0));

    let is_its_mark = |saved| move |r: &Record| r.op == MARK && r.revision <= saved;
    let its_mark = saved.and_then(|saved| records.iter().rposition(is_its_mark(saved)));
    // The mark can be about a snapshot that was not written. What has come and gone
    // since the one that was, without a revision, is behind the first of those that
    // say the same.
    let the_same = |mark: usize| {
        let same = |r: &Record| r.op == MARK && r.revision == records[mark].revision;
        records.iter().position(same).unwrap_or(mark)
    };
    let behind = its_mark.map(|mark| (&records[mark..], &records[the_same(mark)..]));
    let (records, of_leases, saved) = match behind {
        // The revisions say what the snapshot does not have.
        Some((behind, of_leases)) if !behind.iter().any(|record| record.older) => {
            (behind, of_leases, saved)
        }
        // Only the order says what came last.
        _ => (records.as_slice(), records.as_slice(), None),
    };
    let mut repeated = 0;
    for record in records {
        let revision = match saved {
            Some(saved) if record.revision <= saved => continue,
            Some(_) => record.revision,
            None if record.continues => store.current_revision(),
            None => store.current_revision() + 1,
        };
        match record.op {
            PUT => {
                store.restore_put(record.key, record.value, revision);
                if let Some(lease) = record.lease {
                    store.restore_attachment(record.key, lease);
                }
            }
            DELETE => store.restore_deletion(record.key, revision),
            MARK | LEASE | END_OF_LEASE => continue,
            op => {
                warn!(op, "the log of etcd has a record of an unknown kind");
                continue;
            }
        }
        repeated += 1;
    }
    for record in of_leases {
        match (record.op, number_in(record.key), number_in(record.value)) {
            (LEASE, Some(id), Some(ttl)) => store.restore_lease(id, ttl),
            (END_OF_LEASE, Some(id), _) => store.restore_end_of_lease(id),
            _ => {}
        }
    }
    store.forget_unknown_leases();
    if repeated > 0 {
        info!(repeated, bytes = bytes.len(), "cave-etcd log repeated");
    }
    if whole < bytes.len() {
        let behind = bytes.len() - whole;
        warn!(log = %log.display(), whole, behind, "the log of etcd ends with a part of a record");
    }
    let (length, whole) = (bytes.len() as u64, whole as u64);
    Ok((Arc::new(store), Found { length, whole }))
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
    pub async fn open(data_dir: &Path, store: Arc<KvStore>, found: Found) -> Result<Self> {
        let files = Files::of(data_dir);
        let log = files.log();
        let failed = || format!("open {}", log.display());
        let made = tokio::fs::create_dir_all(&files.folder).await;
        made.with_context(failed)?;
        let mut options = OpenOptions::new();
        let file = options.create(true).append(true).open(&log).await;
        let file = file.with_context(failed)?;
        let Found { length, whole } = found;
        if file.metadata().await.with_context(failed)?.len() != length {
            bail!(
                "{} has changed while this program started: another one was still running on this \
                 folder. Nothing is lost; start this one again",
                log.display()
            );
        }
        if whole < length {
            // Whatever comes behind a part of a record could not be read.
            file.set_len(whole).await.with_context(failed)?;
        }
        let (asks, asked) = mpsc::unbounded_channel();
        store.has_a_log();
        let mut writer = Writer {
            data_dir: data_dir.to_owned(),
            events: store.subscribe(),
            revision: store.current_revision(),
            store,
            asked,
            file,
            length: whole,
            gap: false,
        };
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

/// What has changed, for the log.
struct Gathered {
    records: Vec<u8>,
    /// They go up to this one.
    revision: u64,
    /// Nothing is missing. If something is, the next snapshot has it.
    is_all: bool,
    /// The leases that are among them.
    leases: Vec<i64>,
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
                is_all,
                leases,
            } = self.gather(first);
            let written = self.append(&records).await;
            if written.is_ok() {
                (self.revision, self.gap) = (revision, !is_all);
                if is_all {
                    self.store.is_kept_up_to(revision);
                }
            } else {
                self.store.put_back_lease_changes(leases);
            }
            // A snapshot has what the log could not take.
            snapshot |= self.gap || asks.iter().any(|ask| ask.snapshot);
            let done = match snapshot {
                true => {
                    let done = self.snapshot().await;
                    if done.is_ok() {
                        self.store.is_kept_up_to(revision);
                    }
                    done
                }
                false => written.map_err(anyhow::Error::from),
            };
            let done = done.map_err(|e| format!("{e:#}"));
            if let Err(error) = &done {
                warn!(error, "what has changed in etcd is not on the disk");
            }
            for ask in asks {
                let _ = ask.answer.send(done.clone());
            }
        }
    }

    /// Records of everything that has changed so far, `first` before the others.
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
        let mut is_all = true;
        if self.gap {
            let missed = self.changes_from(self.revision + 1);
            is_all = missed.is_some();
            events = missed.unwrap_or_default();
        }
        let revision = self.store.current_revision();
        let leases = self.store.take_lease_changes();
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
        let mut records: Vec<u8> = of_leases(come).collect();
        records.extend(revisions.flat_map(record_of));
        // What is not among the events has a revision, too, and nobody else gets
        // that one after a restart.
        if last < revision {
            records.extend(mark(revision));
        }
        records.extend(of_leases(gone));
        Gathered {
            records,
            revision,
            is_all,
            leases: leases.into_iter().map(|(id, _)| id).collect(),
        }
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
    /// disk. If that fails, the log is as it was, and there is a gap.
    async fn append(&mut self, records: &[u8]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let written = async {
            // Behind the last whole record, whatever happened the last time.
            if self.file.metadata().await?.len() != self.length {
                self.file.set_len(self.length).await?;
            }
            self.file.write_all(records).await?;
            self.file.flush().await?;
            self.file.sync_data().await
        };
        match written.await {
            Ok(()) => self.length += records.len() as u64,
            Err(e) => {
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
        persist_etcd_snapshot(&self.data_dir, &self.store).await
    }
}

// ── The answers ──────────────────────────────────────────────────────────────

/// The `routes` of etcd, with the answer to a change when it is on the disk.
pub fn keeping(routes: Router, store: Arc<KvStore>, log: EtcdLog) -> Router {
    routes.layer(from_fn_with_state((store, log), until_it_is_kept))
}

async fn until_it_is_kept(
    State((store, log)): State<(Arc<KvStore>, EtcdLog)>,
    request: Request,
    next: Next,
) -> Response {
    let before = store.state();
    let is_grpc = is_grpc(&request);
    let response = next.run(request).await;
    // Also for one that has changed nothing: it can tell of a change that
    // somebody else has made at this moment.
    if store.is_kept() {
        return response;
    }
    let has_changed = store.state() != before;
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
mod tests {
    use super::*;
    use cave_etcd::models::KeyValue;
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

    fn everything_in(store: &KvStore) -> Vec<KeyValue> {
        let all = cave_etcd::models::RangeRequest {
            key: "\0".into(),
            range_end: Some("\0".into()),
            limit: None,
            revision: None,
            keys_only: false,
            count_only: false,
        };
        store.range(&all).unwrap().kvs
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
        let kvs = everything_in(&store);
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
        let first = EtcdLog::open(folder.path(), store.clone(), found).await;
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
        let error = EtcdLog::open(folder.path(), second, found).await;
        let error = format!("{:#}", error.unwrap_err());
        assert!(error.contains("start this one again"), "{error}");
        assert_eq!(std::fs::read(&log).unwrap(), written);
        let (third, found) = restore(folder.path()).await.unwrap();
        assert_eq!(third.current_revision(), store.current_revision());
        EtcdLog::open(folder.path(), third, found).await.unwrap();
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
        let state = (everything_in(store), store.current_revision());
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
            let log = EtcdLog::open(folder.path(), store.clone(), found);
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
        let kvs = everything_in(&store);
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
        for _ in 0..2 {
            assert!(log.is_kept().await.is_err());
            assert!(!store.is_kept());
        }
        assert_eq!(store.take_lease_changes(), [(7, Some(60))]);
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
            for begin in first.len() + 4..whole.len() {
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

    /// One from before there were checksums has the 1 alone behind the value.
    #[test]
    fn a_record_without_a_checksum_is_read() {
        let new = put(2, "key", "value");
        let mut old = older(&[new]);
        old.push(1);
        let length = old.len() as u32 - 4;
        old[..4].copy_from_slice(&length.to_le_bytes());
        assert_eq!(records_in(&old), (vec![new], old.len()));
    }
}
