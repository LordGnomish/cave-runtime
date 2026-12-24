// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How many requests there are at the same time, and where they wait.
//!
//! An object can be large, and what is done with it takes its time, so that is
//! done beside the threads that serve the network. There are only some places
//! for it. A request waits before it has one, and keeps no thread meanwhile.

use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How many changes wait or are made at most: `--max-mutating-requests-inflight`
/// of kube-apiserver.
const CHANGES: usize = 200;

/// The same for requests that only read: `--max-requests-inflight`.
const READS: usize = 400;

/// The requests of one store.
pub struct Queue {
    changes: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    places: Arc<Semaphore>,
}

/// The place of a request among those that wait. It is free again when this is
/// dropped.
pub struct Waiting(#[allow(dead_code)] OwnedSemaphorePermit);

impl Default for Queue {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            changes: Arc::new(Semaphore::new(CHANGES)),
            reads: Arc::new(Semaphore::new(READS)),
            places: Arc::new(Semaphore::new(2 * cores)),
        }
    }
}

impl Queue {
    /// `None` if there are too many already.
    pub fn enter(&self, only_reads: bool) -> Option<Waiting> {
        let all = if only_reads {
            &self.reads
        } else {
            &self.changes
        };
        all.clone().try_acquire_owned().ok().map(Waiting)
    }

    /// Waits for a place to work in. Nobody closes them, so there is one.
    pub async fn place(&self) -> Option<OwnedSemaphorePermit> {
        self.places.clone().acquire_owned().await.ok()
    }
}
