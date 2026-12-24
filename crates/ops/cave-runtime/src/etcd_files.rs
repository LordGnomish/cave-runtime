// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The etcd of a cluster on the disk. After a restart it has the last value of
//! every key, also if the process was killed.
//!
//! * `etcd/snapshot.bin` has what there is at one moment: every key with its
//!   revisions, and the users and roles ([`cave_etcd::snap_db`]). It is written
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
//! u8  op_type       (0 = Put, 1 = Delete, 2 = Mark, 3 = Changes)
//! u64 revision      (of the change; of the store, for a mark)
//! u32 key_len
//! u32 value_len
//! key bytes (len = key_len)
//! value bytes (len = value_len)
//! u8  1             (not in what a program from before there were marks has
//!                    written; it does not mind it when it reads the log)
//! ```
//!
//! What one request has changed is one revision and one record, so a write that is
//! cut off leaves all of it or nothing. If that is more than one change, the
//! record is one of Changes: it has no key, and its value is one change after
//! another, each of them the op_type (0 or 1), the two lengths, the key and the
//! value. A program that does not know this kind passes it over.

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
}

impl Record<'_> {
    fn encode(&self) -> Vec<u8> {
        let length = 1 + 8 + 4 + 4 + self.key.len() + self.value.len() + 1;
        let mut out = Vec::with_capacity(4 + length);
        out.extend_from_slice(&(length as u32).to_le_bytes());
        out.push(self.op);
        out.extend_from_slice(&self.revision.to_le_bytes());
        out.extend_from_slice(&(self.key.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.value.len() as u32).to_le_bytes());
        out.extend_from_slice(self.key);
        out.extend_from_slice(self.value);
        out.push(1);
        out
    }
}

fn parts_of(event: &WatchEvent) -> (u8, &[u8], &[u8]) {
    let op = match event.event_type {
        EventType::Put => PUT,
        EventType::Delete => DELETE,
    };
    (op, &event.kv.key, &event.kv.value)
}

/// The record of a revision, with everything that has changed in it.
fn record_of(changes: &[WatchEvent]) -> Vec<u8> {
    let revision = changes.first().map_or(0, |event| event.kv.mod_revision);
    let mut all = Vec::new();
    let (op, key, value) = match changes {
        [one] => parts_of(one),
        _ => {
            for (op, key, value) in changes.iter().map(parts_of) {
                all.push(op);
                all.extend_from_slice(&(key.len() as u32).to_le_bytes());
                all.extend_from_slice(&(value.len() as u32).to_le_bytes());
                all.extend_from_slice(key);
                all.extend_from_slice(value);
            }
            (CHANGES, &[][..], &all[..])
        }
    };
    Record {
        op,
        revision,
        key,
        value,
        older: false,
        continues: false,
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

/// The record in `body`, which is what stands behind its length. `None` if the
/// lengths in it do not fit.
fn record_in(body: &[u8]) -> Option<Record<'_>> {
    let (op, body) = body.split_first()?;
    let (revision, body) = body.split_first_chunk()?;
    let (key, value, end) = key_and_value(body)?;
    Some(Record {
        op: *op,
        revision: u64::from_le_bytes(*revision),
        key,
        value,
        older: end.is_empty(),
        continues: false,
    })
}

/// The changes of one revision, each as a record. `None` if one of them cannot be
/// read: then there is none of them.
fn changes_in<'a>(record: &Record<'a>) -> Option<Vec<Record<'a>>> {
    let mut changes = Vec::new();
    let mut rest = record.value;
    while let Some((op, behind)) = rest.split_first() {
        let (key, value, end) = key_and_value(behind)?;
        if !matches!(*op, PUT | DELETE) {
            return None;
        }
        changes.push(Record {
            op: *op,
            key,
            value,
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
    let behind = its_mark.map(|mark| &records[mark..]);
    let (records, saved) = match behind {
        // The revisions say what the snapshot does not have.
        Some(behind) if !behind.iter().any(|record| record.older) => (behind, saved),
        // Only the order says what came last.
        _ => (records.as_slice(), None),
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
            PUT => store.restore_put(record.key, record.value, revision),
            DELETE => store.restore_deletion(record.key, revision),
            MARK => continue,
            op => {
                warn!(op, "the log of etcd has a record of an unknown kind");
                continue;
            }
        }
        repeated += 1;
    }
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
        let mut writer = Writer {
            data_dir: data_dir.to_owned(),
            events: store.subscribe(),
            revision: store.current_revision(),
            store,
            asked,
            file,
            length: whole,
            gap: false,
            waits: false,
        };
        writer.snapshot().await?;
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
    /// Some of what came before it is only in the store. The next snapshot that
    /// is written has it.
    waits: bool,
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
            } = self.gather(first);
            let written = self.append(&records).await;
            if written.is_ok() {
                (self.revision, self.gap) = (revision, false);
                self.waits |= !is_all;
            }
            // A snapshot has what the log could not take.
            snapshot |= self.gap || self.waits || asks.iter().any(|ask| ask.snapshot);
            let done = match snapshot {
                true => self.snapshot().await,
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
        drop(nobody_else);
        let last = events.last().map_or(self.revision, |e| e.kv.mod_revision);
        let revisions = events.chunk_by(|a, b| a.kv.mod_revision == b.kv.mod_revision);
        let mut records: Vec<u8> = revisions.flat_map(record_of).collect();
        // What is not among the events has a revision, too, and nobody else gets
        // that one after a restart.
        if last < revision {
            records.extend(mark(revision));
        }
        Gathered {
            records,
            revision,
            is_all,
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
        persist_etcd_snapshot(&self.data_dir, &self.store).await?;
        self.waits = false;
        Ok(())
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
    let before = store.current_revision();
    let is_grpc = is_grpc(&request);
    let response = next.run(request).await;
    if store.current_revision() == before {
        return response;
    }
    match log.is_kept().await {
        Ok(()) => response,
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
            store.continue_after(store.current_revision() + 1);
        };
        let routes = Router::new().route("/", post(change));
        // Nobody writes this log.
        let (asks, _) = mpsc::unbounded_channel();
        let routes = keeping(routes.with_state(store.clone()), store, EtcdLog { asks });
        let ask = |kind: &str| {
            let request = Request::post("/").header("content-type", kind);
            routes
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
        };
        let answer = ask("application/json").await.unwrap();
        assert_eq!(answer.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let answer = ask("application/grpc").await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let header = |name: &str| answer.headers()[name].to_str().unwrap();
        assert_eq!(header("content-type"), "application/grpc");
        assert_eq!(header("grpc-status"), "13");
        assert!(header("grpc-message").contains("is not on the disk"));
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

    /// The same while no snapshot can be written. Nobody is told that they are
    /// kept, not after the next change either, until there is one.
    #[tokio::test]
    async fn what_only_a_snapshot_can_have_waits_for_one() {
        let folder = tempfile::TempDir::new().unwrap();
        let (store, found) = restore(folder.path()).await.unwrap();
        let log = EtcdLog::open(folder.path(), store.clone(), found);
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
        std::fs::remove_dir(&in_its_way).unwrap();
        log.is_kept().await.unwrap();
        let (again, _) = restore(folder.path()).await.unwrap();
        assert!(state_of(&again) == state_of(&store));
    }
}
