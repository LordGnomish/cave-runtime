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
//! The log of such a program can lack changes that its snapshot has. They come
//! from the snapshot ([`gaps`]) and are written into the log. The snapshot stays
//! as `etcd/snapshot.bin.kept-1` if anything in it is different afterwards. It
//! can also have a part of a record in its middle, which is left out. What a
//! start cuts off the end of a log is in `etcd/wal.log.cut-1`.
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
//! u8  1             (not in what a program from before there were marks has
//!                    written; it does not mind it when it reads the log)
//! ```

use crate::cluster_access::{grpc_error, is_grpc};
use crate::cluster_files::{self, Records};
use crate::cluster_runtime::persist_etcd_snapshot;
use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use cave_etcd::models::{EventType, KeyValue, RangeRequest, WatchConfig, WatchEvent};
use cave_etcd::snap_db::restore_into_store;
use cave_etcd::store::KvStore;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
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

fn record_of(event: &WatchEvent) -> Vec<u8> {
    let op = match event.event_type {
        EventType::Put => PUT,
        EventType::Delete => DELETE,
    };
    Record {
        op,
        revision: event.kv.mod_revision,
        key: &event.kv.key,
        value: &event.kv.value,
        older: false,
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
    }
    .encode()
}

/// The record that begins with these bytes and its length, the four bytes of that
/// included, if what it says about its lengths fits together. It can be longer
/// than what there is.
fn header(bytes: &[u8]) -> Option<(usize, bool)> {
    let number = |bytes: &[u8; 4]| u32::from_le_bytes(*bytes) as usize;
    let (length, bytes) = bytes.split_first_chunk()?;
    let (op, bytes) = bytes.split_first()?;
    let (_revision, bytes) = bytes.split_first_chunk::<8>()?;
    let (key_len, bytes) = bytes.split_first_chunk()?;
    let (value_len, _) = bytes.split_first_chunk()?;
    let (length, parts) = (number(length), 17 + number(key_len) + number(value_len));
    let older = length == parts;
    let fits = match *op {
        PUT | DELETE => older || length == parts + 1,
        MARK => length == 18 && parts == 17,
        _ => false,
    };
    fits.then_some((4 + length, older))
}

/// How long the whole record is that begins with these bytes, if one does.
fn whole_at(bytes: &[u8]) -> Option<usize> {
    let whole = |bytes: &[u8]| {
        let (length, older) = header(bytes)?;
        let record = bytes.get(..length)?;
        (older || record.ends_with(&[1])).then_some(length)
    };
    let length = whole(bytes)?;
    if length == bytes.len() || whole(&bytes[length..]).is_some() {
        return Some(length);
    }
    // One that was cut off takes what it lacks from the next one, which begins
    // inside it then.
    let another_inside = (1..length).any(|at| header(&bytes[at..]).is_some());
    (!another_inside).then_some(length)
}

/// The record in `body`, which is what stands behind its length.
fn record_in(body: &[u8]) -> Option<Record<'_>> {
    let number = |bytes: &[u8; 4]| u32::from_le_bytes(*bytes) as usize;
    let (op, body) = body.split_first()?;
    let (revision, body) = body.split_first_chunk()?;
    let (key_len, body) = body.split_first_chunk()?;
    let (value_len, body) = body.split_first_chunk()?;
    let (key, body) = body.split_at_checked(number(key_len))?;
    let (value, end) = body.split_at_checked(number(value_len))?;
    Some(Record {
        op: *op,
        revision: u64::from_le_bytes(*revision),
        key,
        value,
        older: end.is_empty(),
    })
}

/// The records in a log with the place where each begins, and what else there is.
fn read(log: &[u8]) -> (Vec<Record<'_>>, Records<'_>) {
    let found = cluster_files::records(log, whole_at);
    let bodies = found.bodies.iter();
    let records = bodies.filter_map(|(_, body)| record_in(body)).collect();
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

/// A record that puts a key where it is.
fn record_of_key(kv: &KeyValue) -> Vec<u8> {
    Record {
        op: PUT,
        revision: kv.mod_revision,
        key: &kv.key,
        value: &kv.value,
        older: false,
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
    // The next change comes after everything that somebody can have seen.
    let highest = all.iter().map(|record| record.revision).max();
    store.continue_after(highest.unwrap_or(0));

    let is_its_mark = |saved| move |r: &Record| r.op == MARK && r.revision <= saved;
    let its_mark = saved.and_then(|saved| all.iter().rposition(is_its_mark(saved)));
    // Behind it the revisions say what the snapshot does not have.
    let its_mark = its_mark.filter(|mark| !all[*mark..].iter().any(|record| record.older));
    let repeated_from = its_mark.map_or(0, |mark| read.bodies[mark].0);
    if read.unread > repeated_from {
        warn!(
            log = %log.display(),
            before = read.unread,
            "the log of etcd has something in it that is no whole record: a change may be missing"
        );
    }
    let mut before = None;
    let repeated = match (its_mark, saved) {
        (Some(mark), Some(saved)) => {
            let behind = all[mark..].iter();
            repeat(&store, behind.filter(|r| r.revision > saved), |r| {
                r.revision
            })
        }
        // Only the order says what came last.
        _ => {
            let kvs = by_key(&store);
            let next = |_: &Record| store.current_revision() + 1;
            let repeated = repeat(&store, all.iter(), next);
            if let (Some(saved), Some(snapshot)) = (saved, saved_bytes) {
                before = Some(add_what_it_lacks(&store, snapshot, &kvs, saved, &all));
            }
            repeated
        }
    };
    if repeated > 0 {
        info!(repeated, bytes = bytes.len(), "cave-etcd log repeated");
    }
    let found = Found {
        length: bytes.len() as u64,
        whole: read.whole as u64,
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
            PUT => store.restore_put(record.key, record.value, revision(record)),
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
    let known = gaps::known_to_the_snapshot(kvs, revision, log);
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
                let (op, value) = match value {
                    Some(value) => (PUT, *value),
                    None => (DELETE, &b""[..]),
                };
                let change = Record {
                    op,
                    revision,
                    key,
                    value,
                    older: false,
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
    pub async fn open(data_dir: &Path, store: Arc<KvStore>, found: Found) -> Result<Self> {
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
        let mut writer = Writer {
            data_dir: data_dir.to_owned(),
            events: store.subscribe(),
            asked,
            file,
            length: whole,
            revision: store.current_revision(),
            gap: false,
            lacks_keys: false,
            store,
        };
        if let Some(before) = before {
            before.keep(&files.snapshot()).await?;
            writer.append(&before.lacking).await.with_context(failed)?;
        }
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

struct Writer {
    data_dir: PathBuf,
    store: Arc<KvStore>,
    events: broadcast::Receiver<WatchEvent>,
    asked: mpsc::UnboundedReceiver<Ask>,
    file: File,
    /// Where the last whole record in the file ends.
    length: u64,
    /// The log has every change up to this revision.
    revision: u64,
    /// There are changes behind that which did not come here or could not be
    /// written. The store still knows them.
    gap: bool,
    /// The log lacks keys that have not changed since. It gets all there are.
    lacks_keys: bool,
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
            let (records, revision) = self.gather(first);
            let mut written = self.append(&records).await;
            if written.is_ok() {
                (self.revision, self.gap) = (revision, false);
            }
            if self.lacks_keys {
                snapshot = true;
                let keys = everything(&self.store);
                let keys: Vec<u8> = keys.iter().flat_map(record_of_key).collect();
                let all = self.append(&keys).await;
                self.lacks_keys = all.is_err();
                written = written.and(all);
            }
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

    /// Records of everything that has changed so far, `first` before the others,
    /// and the revision they go up to.
    fn gather(&mut self, first: Option<WatchEvent>) -> (Vec<u8>, u64) {
        let mut events: Vec<WatchEvent> = first.into_iter().collect();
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
        // Whatever has a revision is among the events. The mark says so, if it
        // is not: nobody else gets that revision after a restart.
        let now = self.store.current_revision();
        drop(nobody_else);
        let last = events.last().map_or(self.revision, |e| e.kv.mod_revision);
        let mut records: Vec<u8> = events.iter().flat_map(record_of).collect();
        if last < now {
            records.extend(mark(now));
        }
        (records, now)
    }

    /// What has changed from a revision on; `None` if some of it is compacted.
    fn changes_from(&self, revision: u64) -> Option<Vec<WatchEvent>> {
        let every_key = WatchConfig {
            watch_id: 0,
            key: Vec::new(),
            range_end: Some(b"\0".to_vec()),
            start_revision: None,
            prev_kv: false,
        };
        let changes = self.store.events_since(&every_key, revision).ok()?;
        // Nobody has compacted them meanwhile.
        (self.store.compaction_revision() <= revision).then_some(changes)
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
        (records, found.whole)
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
        assert_eq!(third.current_revision(), store.current_revision());
        EtcdLog::open(folder.path(), third, found).await.unwrap();
    }
}
