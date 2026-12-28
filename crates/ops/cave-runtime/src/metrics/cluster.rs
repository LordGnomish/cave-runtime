// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The numbers of a cluster in a data folder.

use super::Page;
use super::disk::{Folder, Logs};
use super::raft::Raft;
use crate::raft_transport::PeerRegistry;
use cave_etcd::store::KvStore;
use prometheus_client::registry::Registry;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone)]
pub struct Cluster {
    pub logs: Logs,
    /// The files and Raft.
    pub part: Arc<Registry>,
    /// The store of etcd.
    pub etcd: Arc<Registry>,
}

impl Cluster {
    /// `raft` goes with the core of this node, if it is one of several.
    pub fn new(
        folder: &Path,
        raft: Option<&Raft>,
        peers: Arc<PeerRegistry>,
        etcd: &Arc<KvStore>,
    ) -> Self {
        let logs = Logs::default();
        let mut registry = Registry::default();
        logs.register(&mut registry);
        registry.register_collector(Box::new(Folder(folder.to_owned())));
        match raft {
            Some(raft) => raft.register(&mut registry, peers),
            None => Raft::register_alone(&mut registry),
        }
        let mut of_etcd = Registry::default();
        cave_etcd::metrics::register(etcd, &mut of_etcd);
        Self {
            logs,
            part: Arc::new(registry),
            etcd: Arc::new(of_etcd),
        }
    }

    /// Puts all of it on a page.
    pub fn show_on(&self, page: &Page) {
        for part in [&self.part, &self.etcd] {
            page.add(part.clone());
        }
    }

    /// What the port of etcd shows: the store with its files, and the process.
    pub fn page_of_etcd(&self) -> Page {
        let page = Page::default();
        page.add(super::the_process());
        self.show_on(&page);
        page
    }
}
