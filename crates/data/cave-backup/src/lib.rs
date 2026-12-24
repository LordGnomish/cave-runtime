// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CAVE Backup — Kubernetes backup/restore engine.
//!
//! Compatible with: Velero
//! Upstream tracking: see cave-upstream for monitored features.
//! Provides backup scheduling, storage location management, filesystem
//! backup via restic/kopia, and garbage collection of expired backups.

pub mod engine;
pub mod filesystem;
pub mod gc;
pub mod hooks;
pub mod includes_excludes;
pub mod models;
pub mod restore_order;
pub mod routes;
pub mod schedule;
pub mod storage;

use axum::Router;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

/// All in-memory collections for the backup module.
#[derive(Default)]
pub struct BackupStore {
    pub backups: HashMap<Uuid, models::Backup>,
    pub restores: HashMap<Uuid, models::Restore>,
    pub schedules: HashMap<Uuid, models::Schedule>,
    pub storage_locations: HashMap<Uuid, models::BackupStorageLocation>,
    pub volume_snapshot_locations: HashMap<Uuid, models::VolumeSnapshotLocation>,
    pub fs_backup_jobs: HashMap<Uuid, models::FsBackupJob>,
}

/// Shared state for the backup module, protected by a tokio RwLock.
pub struct BackupState {
    pub store: Arc<RwLock<BackupStore>>,
}

impl Default for BackupState {
    fn default() -> Self {
        Self {
            store: Arc::new(RwLock::new(BackupStore::default())),
        }
    }
}

/// Create the axum router for this module.
pub fn router(state: Arc<BackupState>) -> Router {
    routes::create_router(state)
}

pub const MODULE_NAME: &str = "backup";
