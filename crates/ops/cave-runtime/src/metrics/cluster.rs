// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The numbers of a cluster in a data folder.

use super::disk::{Folder, Logs};
use super::raft::Raft;
use crate::raft_transport::PeerRegistry;
use prometheus_client::registry::Registry;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone)]
pub struct Cluster {
    pub logs: Logs,
    /// What a [`Page`](super::Page) shows.
    pub part: Arc<Registry>,
}

impl Cluster {
    /// `raft` goes with the core of this node, if it is one of several.
    pub fn new(folder: &Path, raft: Option<&Raft>, peers: Arc<PeerRegistry>) -> Self {
        let logs = Logs::default();
        let mut registry = Registry::default();
        logs.register(&mut registry);
        registry.register_collector(Box::new(Folder(folder.to_owned())));
        match raft {
            Some(raft) => raft.register(&mut registry, peers),
            None => Raft::register_alone(&mut registry),
        }
        Self {
            logs,
            part: Arc::new(registry),
        }
    }
}
