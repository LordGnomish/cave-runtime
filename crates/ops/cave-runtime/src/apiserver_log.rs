// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The log of the apiserver while it runs. A change is answered, and a watch
//! hears of it, when it is on the disk.
//!
//! The store remembers its last changes, up to a number and a size. The log is
//! written from there: everything that has changed since the last time in one
//! write and one sync, so those who wait at the same time wait together. If more
//! has changed meanwhile than the store remembers, a snapshot has it. That is so
//! too when the log cannot be written.

use crate::cluster_files;
use crate::cluster_runtime::apiserver_persist::{encode_change, end_of_records, persist_snapshot};
use crate::metrics::disk::Log;
use anyhow::{Context, Result, anyhow};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use cave_apiserver::api::refusal::Refusal;
use cave_apiserver::store::ResourceStore;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tracing::warn;

/// After so long it is tried again to write what could not be written.
const NEXT_TRY: Duration = match cfg!(test) {
    true => Duration::from_millis(100),
    false => Duration::from_secs(5),
};

/// How far it has come. A version is that of the last change.
#[derive(Debug, Clone, Default)]
struct Progress {
    /// Everything up to this version is on the disk.
    kept: u64,
    /// The last time that something could not be written it went up to this one.
    failed: u64,
    why: String,
}

/// What writes the log of a cluster that runs. There is one for a folder.
#[derive(Debug, Clone)]
pub struct ApiserverLog {
    progress: watch::Receiver<Progress>,
}

impl ApiserverLog {
    /// Keeps what changes in `store` from now on, and what has changed since it
    /// was filled from the disk. Whoever calls this has the ports of the cluster,
    /// so no other program writes this file.
    pub async fn open(data_dir: &Path, store: Arc<ResourceStore>, numbers: Log) -> Result<Self> {
        let folder = data_dir.join("apiserver");
        let path = folder.join("wal.log");
        let failed = || format!("open {}", path.display());
        let made = tokio::fs::create_dir_all(&folder).await;
        made.with_context(failed)?;
        let mut options = OpenOptions::new();
        let file = options.create(true).append(true).open(&path).await;
        let file = file.with_context(failed)?;
        let whole = end_of_records(&tokio::fs::read(&path).await.with_context(failed)?);
        if let Err(e) = cluster_files::cut(&path, &file, whole).await {
            // The disk can be full. What comes behind a part can be read, too.
            let error = format!("{e:#}");
            warn!(
                error,
                "the log of the apiserver goes on behind a part of a record"
            );
        }
        let log = Self::on(data_dir, store, file, numbers).await;
        log.with_context(failed)
    }

    async fn on(
        data_dir: &Path,
        store: Arc<ResourceStore>,
        file: File,
        numbers: Log,
    ) -> io::Result<Self> {
        let written = store.remembered_since();
        store.has_a_log(written);
        let length = file.metadata().await?.len();
        let (told, progress) = watch::channel(Progress {
            kept: written,
            ..Progress::default()
        });
        let writer = Writer {
            data_dir: data_dir.to_owned(),
            changed: store.changed(),
            store,
            file,
            length,
            written,
            told,
            numbers,
        };
        tokio::spawn(writer.run());
        Ok(Self { progress })
    }

    /// Waits until everything up to a version is on the disk.
    pub async fn is_kept(&self, version: u64) -> Result<()> {
        let mut progress = self.progress.clone();
        let is_decided = |p: &Progress| p.kept >= version || p.failed >= version;
        let progress = progress.wait_for(is_decided).await;
        let progress = progress.map_err(|_| anyhow!("nothing is written any more"))?;
        match progress.kept >= version {
            true => Ok(()),
            false => Err(anyhow!("{}", progress.why)),
        }
    }
}

struct Writer {
    data_dir: PathBuf,
    store: Arc<ResourceStore>,
    changed: watch::Receiver<u64>,
    file: File,
    /// Where the last whole record in the file ends.
    length: u64,
    /// The log has everything up to this version, or a snapshot that was written
    /// in its place has it.
    written: u64,
    told: watch::Sender<Progress>,
    numbers: Log,
}

impl Writer {
    async fn run(mut self) {
        loop {
            // What changes from here on wakes the wait below.
            let latest = *self.changed.borrow_and_update();
            let mut is_behind = false;
            if self.written < latest {
                match self.write().await {
                    Ok(kept) => {
                        self.store.is_kept_up_to(kept);
                        self.told.send_modify(|p| p.kept = p.kept.max(kept));
                    }
                    Err(e) => {
                        let why = format!("{e:#}");
                        warn!(
                            error = why,
                            "what has changed in the apiserver is not on the disk"
                        );
                        is_behind = true;
                        self.told.send_modify(|p| {
                            p.failed = latest;
                            p.why = why;
                        });
                    }
                }
            }
            tokio::select! {
                changed = self.changed.changed() => if changed.is_err() {
                    return;
                },
                () = tokio::time::sleep(NEXT_TRY), if is_behind => {}
            }
        }
    }

    /// Writes what has changed, and returns the version up to which everything is
    /// on the disk.
    async fn write(&mut self) -> Result<u64> {
        let in_the_log = match self.store.all_changes_since(self.written) {
            Ok((version, changes)) => {
                let mut records = Vec::new();
                for change in &changes {
                    encode_change(change, &mut records)?;
                }
                drop(changes);
                self.append(&records).await.map(|()| version)
            }
            Err(forgotten) => {
                let (written, oldest) = (self.written, forgotten.oldest);
                warn!(
                    written,
                    oldest,
                    "more has changed at once than the store remembers; a snapshot has it, and the \
                     log lacks it"
                );
                Err(io::Error::other("the log lacks changes"))
            }
        };
        let version = match in_the_log {
            Ok(version) => version,
            Err(e) => {
                self.numbers.failures.inc();
                let snapshot = persist_snapshot(&self.data_dir, &self.store).await;
                snapshot.with_context(|| format!("write the log: {e}"))?
            }
        };
        self.written = version;
        Ok(version)
    }

    /// Writes `records` at the end of the log and waits until they are on the
    /// disk. If that fails, the log is as it was.
    async fn append(&mut self, records: &[u8]) -> io::Result<()> {
        let written = async {
            let length = self.file.metadata().await?.len();
            if length > self.length {
                self.file.set_len(self.length).await?;
            }
            // Somebody can have emptied it.
            self.length = self.length.min(length);
            let begun = Instant::now();
            self.file.write_all(records).await?;
            self.file.flush().await?;
            self.file.sync_data().await?;
            self.numbers.sync.observe(begun.elapsed().as_secs_f64());
            io::Result::Ok(())
        };
        match written.await {
            Ok(()) => self.length += records.len() as u64,
            Err(e) => {
                let _ = self.file.set_len(self.length).await;
                return Err(e);
            }
        }
        Ok(())
    }
}

// ── The answers ──────────────────────────────────────────────────────────────

/// Whether the program is alive, and what nodes say to each other, is no matter of
/// the disk. Whether it is ready is one, as in etcd: `/readyz` there reads what a
/// write has to be done for, and `/livez` does not (`etcdhttp/health.go`).
const WAIT_FOR_NO_DISK: &[&str] = &["/healthz", "/livez", "/version", "/raft/message"];

/// A log that is not open yet. The ports of the cluster open it, and port 8080,
/// which has the same objects, opens after them.
pub type Later = Arc<OnceLock<ApiserverLog>>;

/// The `routes` of the apiserver behind [`until_it_is_kept`].
pub fn keeping(routes: Router, store: Arc<ResourceStore>, log: Later) -> Router {
    routes.layer(from_fn_with_state((store, log), until_it_is_kept))
}

/// Every parameter of that name says so: which of several counts is not known here.
fn is_dry_run(query: &str) -> bool {
    let parameters = query.split('&').filter(|p| p.starts_with("dryRun="));
    let is_all = parameters.map(|parameter| parameter == "dryRun=All");
    is_all.reduce(|a, b| a && b).unwrap_or(false)
}

/// Lets a request through, and the answer when what has changed until then is on
/// the disk. As long as there is no log that is at once.
pub async fn until_it_is_kept(
    State((store, log)): State<(Arc<ResourceStore>, Later)>,
    request: Request,
    next: Next,
) -> Response {
    let log = match log.get() {
        Some(log) if !WAIT_FOR_NO_DISK.contains(&request.uri().path()) => log,
        _ => return next.run(request).await,
    };
    let query = request.uri().query().unwrap_or_default();
    let reads = matches!(*request.method(), Method::GET | Method::HEAD) || is_dry_run(query);
    let before = store.version();
    let response = next.run(request).await;
    let now = store.version();
    // Also for one that has changed nothing: it can tell of a change that
    // somebody else has made at this moment.
    let is_kept = log.is_kept(now).await.is_ok();
    if is_kept || reads || now == before || !response.status().is_success() {
        return response;
    }
    let message = "this has changed, but it is not on the disk; the log of the server says why";
    Refusal::internal(message).into_response()
}

#[cfg(test)]
mod tests;
