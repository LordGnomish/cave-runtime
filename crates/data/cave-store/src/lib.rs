// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CAVE Store — Unified storage engine.
//!
//! Compatible with: etcd (KV store) + MinIO (S3 object storage).
//!
//! Features:
//! - Full etcd v3 HTTP/JSON API (KV, Watch, Lease, Auth, Cluster)
//! - Full S3/MinIO-compatible REST API
//! - File-based storage with Write-Ahead Log (WAL) for crash recovery
//! - MVCC (Multi-Version Concurrency Control) for etcd semantics
//! - SSE-S3 and SSE-C encryption for objects
//! - Bucket versioning, lifecycle rules, notifications, policies

pub mod engine;
pub mod error;
pub mod etcd;
pub mod s3;
pub mod wal;

use axum::Router;
use cave_core::secret_key::{self, SecretKey};
use etcd::auth::AuthManager;
use etcd::cluster::ClusterManager;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use tracing::info;

pub use error::{StoreError, StoreResult};

/// Shared state for the entire cave-store module.
pub struct StoreState {
    /// etcd-compatible MVCC key-value engine
    pub engine: Arc<engine::MvccEngine>,
    /// S3/MinIO object store
    pub s3: Arc<s3::ObjectStore>,
    /// Auth manager (etcd auth API)
    pub auth: Arc<AuthManager>,
    /// Cluster manager (etcd cluster API)
    pub cluster: Arc<ClusterManager>,
    /// Secret key for presigned URL signing
    pub s3_secret_key: SecretKey,
    /// The files of a store in memory.
    _folder: Option<TempDir>,
}

/// The variable with the key for presigned URLs.
const PRESIGN_VARIABLE: &str = "CAVE_STORE_SECRET";
/// The file in the data folder that has it otherwise.
const PRESIGN_FILE: &str = "s3-presign.key";

impl StoreState {
    /// Open or create a store rooted at `data_dir`, replaying the WAL.
    ///
    /// Presigned URLs are signed with the value of `CAVE_STORE_SECRET`, or
    /// else with the key in `data_dir`, which the first call makes.
    pub async fn open(data_dir: PathBuf) -> StoreResult<Arc<Self>> {
        std::fs::create_dir_all(&data_dir)?;
        let (s3_secret_key, origin) =
            secret_key::load(PRESIGN_VARIABLE, &data_dir.join(PRESIGN_FILE))?;
        info!(from = %origin, "key for presigned URLs");

        // Read WAL entries for replay
        let existing_entries = wal::read_wal(&data_dir)?;
        info!(entries = existing_entries.len(), "Replaying WAL");

        // Open WAL writer (append mode)
        let wal_writer = wal::WalWriter::open(&data_dir)?;
        let wal_arc = Arc::new(wal_writer);

        // Build MVCC engine and replay etcd entries
        let engine = Arc::new(engine::MvccEngine::new(
            wal::WalWriter::open(&data_dir)?, // separate writer instance
        ));
        engine.replay_wal(existing_entries.clone()).await;

        // Build S3 store and replay S3 WAL entries
        let s3_data = data_dir.join("objects");
        std::fs::create_dir_all(&s3_data)?;
        let s3 = Arc::new(s3::ObjectStore::new(s3_data, wal_arc));
        s3.replay_wal(&existing_entries).await;

        let state = Arc::new(Self {
            engine: engine.clone(),
            s3: s3.clone(),
            auth: Arc::new(AuthManager::default()),
            cluster: Arc::new(ClusterManager::default()),
            s3_secret_key,
            _folder: None,
        });

        // Spawn background tasks
        let engine_clone = engine.clone();
        tokio::spawn(engine::MvccEngine::run_lease_reaper(engine_clone));

        let s3_clone = s3.clone();
        tokio::spawn(s3::ObjectStore::run_lifecycle_enforcer(s3_clone));

        Ok(state)
    }

    /// Create a store that starts empty and is not opened again.
    ///
    /// Presigned URLs are signed with the value of `CAVE_STORE_SECRET`, or
    /// else with a new key: like the objects they lead to, they are good for
    /// as long as the process runs.
    ///
    /// # Panics
    ///
    /// If `CAVE_STORE_SECRET` is set and is no key, or the store has no place
    /// for its files.
    pub fn in_memory() -> Arc<Self> {
        Self::in_memory_with_files_in(&std::env::temp_dir()).unwrap_or_else(|e| panic!("{e}"))
    }

    /// The same, with its files in a folder in `parent`. The folder goes with
    /// the store.
    pub fn in_memory_with_files_in(parent: &Path) -> StoreResult<Arc<Self>> {
        let s3_secret_key = secret_key::from_environment(PRESIGN_VARIABLE)?;
        let s3_secret_key = s3_secret_key.map_or_else(SecretKey::random, Ok)?;
        let folder = tempfile::Builder::new()
            .prefix("cave-store-")
            .tempdir_in(parent)?;
        let wal = wal::WalWriter::open(folder.path())?;
        let wal_arc = Arc::new(wal::WalWriter::open(folder.path())?);
        let s3_data = folder.path().join("objects");
        std::fs::create_dir_all(&s3_data)?;

        Ok(Arc::new(Self {
            engine: Arc::new(engine::MvccEngine::new(wal)),
            s3: Arc::new(s3::ObjectStore::new(s3_data, wal_arc)),
            auth: Arc::new(AuthManager::default()),
            cluster: Arc::new(ClusterManager::default()),
            s3_secret_key,
            _folder: Some(folder),
        }))
    }
}

/// Build the unified router for both etcd and S3 APIs.
pub fn router(state: Arc<StoreState>) -> Router {
    Router::new()
        // etcd v3 API at /v3/*
        .merge(etcd::etcd_router(state.clone()))
        // S3/MinIO API at /s3/*
        .nest("/s3", s3::s3_router(state))
}

pub const MODULE_NAME: &str = "store";

#[cfg(test)]
mod tests;
