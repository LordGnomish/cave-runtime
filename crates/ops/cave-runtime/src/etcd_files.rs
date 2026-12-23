// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The etcd of a cluster on the disk. After a restart it has the last value of
//! every key, also if the process was killed.
//!
//! * `etcd/snapshot.bin` has every key with its revisions
//!   ([`cave_etcd::snap_db`]). It is written at every start, every minute and at
//!   the end.
//! * `etcd/wal.log` is the log. It has a record of every change of a key, over
//!   all runs of the program, and is only ever written at its end. Whoever asks
//!   for a change has the answer when the record is on the disk ([`keeping`]).
//!
//! In front of every snapshot the log gets a mark with the revision of that
//! moment. What stands before the mark is in the snapshot; what stands behind
//! it can be, if it happened while the snapshot was made. So a start puts the
//! snapshot back and repeats what stands behind the last mark that is not newer
//! than the snapshot, unless the key has a later change already.
//!
//! Without such a mark the log is repeated from its beginning. Its order says
//! what the last change of a key was, and the revisions in it say nothing: a
//! program from before there were marks began to count anew at every start. That
//! is what is done once with the files of such a program. The log it has left is
//! kept as `wal.log.before-<time>`, and is read again only if there is no
//! snapshot.
//!
//! Record framing (little-endian):
//! ```text
//! u32 record_len    (covers everything after this field)
//! u8  op_type       (0 = Put, 1 = Delete, 2 = Mark)
//! u64 revision      (of the change; of the store, for a mark)
//! u32 key_len
//! u32 value_len
//! key bytes (len = key_len)
//! value bytes (len = value_len)
//! ```

use crate::cluster_files;
use crate::cluster_runtime::persist_etcd_snapshot;
use anyhow::{Context, Result, anyhow};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use cave_etcd::models::{EventType, WatchEvent};
use cave_etcd::snap_db::{restore_into_store, save_from_store};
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

    /// The logs of programs from before there were marks, the oldest first.
    async fn logs_from_before(&self) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        let mut entries = match tokio::fs::read_dir(&self.folder).await {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(found),
            entries => entries.with_context(|| format!("read {}", self.folder.display()))?,
        };
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_name().to_string_lossy().starts_with(BEFORE) {
                found.push(entry.path());
            }
        }
        found.sort();
        Ok(found)
    }

    /// Puts a log with a mark alone in the place of the one that is there, which
    /// is kept.
    async fn begin_log(&self, revision: u64) -> Result<()> {
        let log = self.log();
        if tokio::fs::metadata(&log).await.is_ok_and(|m| m.len() > 0) {
            let time = chrono::Utc::now().format("%Y%m%dT%H%M%S%.6fZ");
            let kept = self.folder.join(format!("{BEFORE}{time}"));
            tokio::fs::rename(&log, &kept)
                .await
                .with_context(|| format!("move {} to {}", log.display(), kept.display()))?;
            info!(kept = %kept.display(), "the log of etcd begins anew; the one until now is kept");
        }
        cluster_files::replace(&log, || Ok(mark(revision))).await?;
        Ok(())
    }
}

/// How the log of a program from before there were marks is called when its
/// changes are in a snapshot; the time comes behind it.
const BEFORE: &str = "wal.log.before-";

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
}

impl Record<'_> {
    fn encode(&self) -> Vec<u8> {
        let length = 1 + 8 + 4 + 4 + self.key.len() + self.value.len();
        let mut out = Vec::with_capacity(4 + length);
        out.extend_from_slice(&(length as u32).to_le_bytes());
        out.push(self.op);
        out.extend_from_slice(&self.revision.to_le_bytes());
        out.extend_from_slice(&(self.key.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.value.len() as u32).to_le_bytes());
        out.extend_from_slice(self.key);
        out.extend_from_slice(self.value);
        out
    }
}

fn record_of(event: &WatchEvent) -> Vec<u8> {
    let op = match event.event_type {
        EventType::Put => PUT,
        EventType::Delete => DELETE,
    };
    let revision = event.kv.mod_revision;
    let (key, value) = (event.kv.key.as_slice(), event.kv.value.as_slice());
    Record {
        op,
        revision,
        key,
        value,
    }
    .encode()
}

fn mark(revision: u64) -> Vec<u8> {
    let (op, key, value) = (MARK, b"".as_slice(), b"".as_slice());
    Record {
        op,
        revision,
        key,
        value,
    }
    .encode()
}

/// The record at the beginning of `bytes`, and what stands behind it. `None` if
/// there is no whole one.
fn first_record(bytes: &[u8]) -> Option<(Record<'_>, &[u8])> {
    let number = |bytes: &[u8; 4]| u32::from_le_bytes(*bytes) as usize;
    let (length, rest) = bytes.split_first_chunk()?;
    let (body, rest) = rest.split_at_checked(number(length))?;
    let (op, body) = body.split_first()?;
    let (revision, body) = body.split_first_chunk()?;
    let (key_len, body) = body.split_first_chunk()?;
    let (value_len, body) = body.split_first_chunk()?;
    let (key, value) = body.split_at_checked(number(key_len))?;
    let record = Record {
        op: *op,
        revision: u64::from_le_bytes(*revision),
        key,
        value,
    };
    (value.len() == number(value_len)).then_some((record, rest))
}

/// The records in a log, and where the last whole one ends.
fn records_in(log: &[u8]) -> (Vec<Record<'_>>, usize) {
    let mut records = Vec::new();
    let mut rest = log;
    while let Some((record, behind)) = first_record(rest) {
        records.push(record);
        rest = behind;
    }
    (records, log.len() - rest.len())
}

// ── A start ──────────────────────────────────────────────────────────────────

/// What a start has found out about the log.
#[derive(Debug, Clone, Copy)]
pub struct Found {
    /// There is a mark in it: its revisions go on from one run to the next.
    marked: bool,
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
            let restored = restored.with_context(|| cluster_files::unreadable(&snapshot, &log));
            let (store, header) = restored?;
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
    let is_mark = |record: &Record| record.op == MARK;
    let not_newer = |saved| move |r: &Record| is_mark(r) && r.revision <= saved;
    let repeated = match saved.and_then(|saved| records.iter().rposition(not_newer(saved))) {
        Some(mark) => repeat(&store, &records[mark..]),
        None => {
            let mut logs = Vec::new();
            if saved.is_none() {
                for file in files.logs_from_before().await? {
                    logs.push(if_there(&file).await?.unwrap_or_default());
                }
            }
            let before = logs.iter().flat_map(|log| records_in(log).0);
            repeat_in_order(
                &store,
                &before.chain(records.iter().copied()).collect::<Vec<_>>(),
            )
        }
    };
    if repeated > 0 {
        info!(repeated, bytes = bytes.len(), "cave-etcd log repeated");
    }
    if whole < bytes.len() {
        let behind = bytes.len() - whole;
        warn!(log = %log.display(), whole, behind, "the log of etcd ends with a part of a record");
    }
    let found = Found {
        marked: records.iter().any(is_mark),
        whole: whole as u64,
    };
    Ok((Arc::new(store), found))
}

/// Repeats what stands behind a mark. The snapshot can have some of it already.
fn repeat(store: &KvStore, records: &[Record]) -> usize {
    let mut repeated = 0;
    for record in records {
        let Record {
            op,
            revision,
            key,
            value,
        } = *record;
        let is_new = store.revision_of(key).is_none_or(|there| there < revision);
        match op {
            PUT if is_new => store.restore_put(key, value, revision),
            DELETE if is_new => store.restore_deletion(key, revision),
            PUT | DELETE | MARK => {
                store.continue_after(revision);
                continue;
            }
            _ => {
                warn!(
                    op,
                    "the log of etcd has a record of a kind that is not known here"
                );
                continue;
            }
        }
        repeated += 1;
    }
    repeated
}

/// Repeats logs from their beginning, in their order. Their revisions only say
/// what the new ones have to be above.
fn repeat_in_order(store: &KvStore, records: &[Record]) -> usize {
    let highest = records.iter().map(|record| record.revision).max();
    store.continue_after(highest.unwrap_or(0));
    let mut repeated = 0;
    for record in records {
        let revision = store.current_revision() + 1;
        match record.op {
            PUT => store.restore_put(record.key, record.value, revision),
            DELETE => store.restore_deletion(record.key, revision),
            _ => continue,
        }
        repeated += 1;
    }
    repeated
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
        let events = store.subscribe();
        if !found.marked {
            // What the log has is in a snapshot before it goes out of the way.
            persist_etcd_snapshot(data_dir, &store).await?;
            files.begin_log(store.current_revision()).await?;
        }
        let log = files.log();
        let failed = || format!("open {}", log.display());
        let file = OpenOptions::new().append(true).open(&log).await;
        let file = file.with_context(failed)?;
        let length = file.metadata().await.with_context(failed)?.len();
        let whole = match found.marked {
            true => found.whole.min(length),
            false => length,
        };
        if whole < length {
            // Whatever comes behind a part of a record could not be read.
            file.set_len(whole).await.with_context(failed)?;
        }
        let (asks, asked) = mpsc::unbounded_channel();
        let mut writer = Writer {
            data_dir: data_dir.to_owned(),
            store,
            events,
            asked,
            file,
            length: whole,
            gap: false,
        };
        if found.marked {
            writer.snapshot().await?;
        }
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

struct Writer {
    data_dir: PathBuf,
    store: Arc<KvStore>,
    events: broadcast::Receiver<WatchEvent>,
    asked: mpsc::UnboundedReceiver<Ask>,
    file: File,
    /// Where the last whole record in the file ends.
    length: u64,
    /// There are changes that the log does not have. The next snapshot has them.
    gap: bool,
}

impl Writer {
    async fn run(mut self) {
        let mut due = interval_at(Instant::now() + BETWEEN_SNAPSHOTS, BETWEEN_SNAPSHOTS);
        due.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let mut records = Vec::new();
            let mut asks = Vec::new();
            let mut snapshot = false;
            tokio::select! {
                event = self.events.recv() => match event {
                    Ok(event) => records = record_of(&event),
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
            self.gather(&mut records);
            let written = self.append(&records).await;
            // A snapshot has what the log could not take.
            snapshot |= self.gap || asks.iter().any(|ask| ask.snapshot);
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

    /// Adds a record of everything that has changed so far.
    fn gather(&mut self, records: &mut Vec<u8>) {
        loop {
            match self.events.try_recv() {
                Ok(event) => records.extend(record_of(&event)),
                // More has changed at once than the channel holds.
                Err(TryRecvError::Lagged(_)) => self.gap = true,
                Err(TryRecvError::Empty | TryRecvError::Closed) => return,
            }
        }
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
        self.append(&mark(self.store.current_revision())).await?;
        persist_etcd_snapshot(&self.data_dir, &self.store).await?;
        self.gap = false;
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
    let response = next.run(request).await;
    if store.current_revision() == before {
        return response;
    }
    match log.is_kept().await {
        Ok(()) => response,
        Err(e) => {
            let message = format!("this has changed, but it is not on the disk: {e:#}\n");
            (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record<'a>(op: u8, revision: u64, key: &'a str, value: &'a str) -> Record<'a> {
        let (key, value) = (key.as_bytes(), value.as_bytes());
        Record {
            op,
            revision,
            key,
            value,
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

    #[test]
    fn record_roundtrips_through_decode() {
        let bytes = put(42, "hello", "world").encode();
        let (read, rest) = first_record(&bytes).unwrap();
        assert_eq!(read, put(42, "hello", "world"));
        assert!(rest.is_empty());
    }

    #[test]
    fn replay_handles_partial_trailing_record() {
        let mut bytes = log(&[put(1, "a", "v1"), put(2, "b", "v2")]);
        // truncate the last byte to simulate a partial fsync
        bytes.pop();
        let (records, whole) = records_in(&bytes);
        assert_eq!(records, [put(1, "a", "v1")]);
        assert_eq!(whole, put(1, "a", "v1").encode().len());
        assert_eq!(whole, cluster_files::whole_records(&bytes));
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
        let all = cave_etcd::models::RangeRequest {
            key: "\0".into(),
            range_end: Some("\0".into()),
            limit: None,
            revision: None,
            keys_only: false,
            count_only: false,
        };
        let kvs = store.range(&all).unwrap().kvs;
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
        assert_eq!(third.revision_of(b"k"), Some(store.current_revision()));
        EtcdLog::open(folder.path(), third, found).await.unwrap();
    }
}
