// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What Raft does. The names are those of etcd 3.7.5
//! (`server/etcdserver/metrics.go` and `server/etcdserver/api/rafthttp/metrics.go`,
//! Apache-2.0), which has some totals as gauges; those that begin with `cave_`
//! have no like there.
//!
//! How far the nodes agree is in the memory only. After a start a node hears it
//! from the leader, and until then the two totals have no series.

use super::process::write;
use crate::raft_core::{NodeId, RaftCore, Role};
use crate::raft_transport::PeerRegistry;
use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::gauge::{ConstGauge, Gauge};
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Another node counts as there when it has said so within this time. It does
/// once a second.
const SILENT: Duration = Duration::from_secs(5);

/// Goes with a [`RaftCore`], which notes here what it does.
#[derive(Debug, Clone)]
pub struct Raft {
    has_leader: Gauge,
    is_leader: Gauge,
    leader_changes: Counter,
    committed: Gauge,
    applied: Gauge,
    pending: Gauge,
    failed: Counter,
    /// Whether [`crate::raft_driver::run_driver`] runs.
    driver: Gauge,
    term: Gauge,
    entries: Gauge,
    commit_seconds: Histogram,
    /// The one that was there last, or 0.
    leader: Arc<AtomicU64>,
}

impl Default for Raft {
    fn default() -> Self {
        Self {
            has_leader: Gauge::default(),
            is_leader: Gauge::default(),
            leader_changes: Counter::default(),
            committed: Gauge::default(),
            applied: Gauge::default(),
            pending: Gauge::default(),
            failed: Counter::default(),
            driver: Gauge::default(),
            term: Gauge::default(),
            entries: Gauge::default(),
            // Those of etcd_disk_backend_commit_duration_seconds.
            commit_seconds: Histogram::new(exponential_buckets(0.001, 2.0, 14)),
            leader: Arc::default(),
        }
    }
}

impl Raft {
    /// Looks at what has become of `core`.
    pub fn note(&self, core: &RaftCore) {
        // The nodes are numbered from 1 on.
        let leader = core.leader().unwrap_or(0);
        // As in etcd, it counts, too, when the same one leads again.
        if self.leader.swap(leader, Relaxed) != leader && leader != 0 {
            self.leader_changes.inc();
        }
        self.has_leader.set((leader != 0).into());
        self.is_leader.set((core.role() == Role::Leader).into());
        self.committed.set(core.commit_index() as i64);
        self.applied.set(core.last_applied() as i64);
        self.term.set(core.current_term() as i64);
        self.entries.set(core.log_len() as i64);
    }

    /// Somebody has proposed something since `begun`, and waits until it is
    /// applied. What a node that does not lead is asked for is no proposal.
    pub fn proposed(&self, begun: Instant) -> Proposal {
        self.pending.inc();
        Proposal {
            raft: self.clone(),
            begun,
            is_applied: false,
        }
    }

    /// This node leads and could not write down what was proposed.
    pub fn not_written(&self) {
        self.failed.inc();
    }

    /// What sends the messages of this node runs until this is dropped.
    pub fn driver_runs(&self) -> Driver {
        self.driver.set(1);
        Driver(self.driver.clone())
    }

    /// The numbers of a node that is one of several.
    pub fn register(&self, registry: &mut Registry, peers: Arc<PeerRegistry>) {
        registry.register(
            "etcd_server_has_leader",
            "Whether or not a leader exists. 1 is existence, 0 is not",
            self.has_leader.clone(),
        );
        registry.register(
            "etcd_server_is_leader",
            "Whether or not this member is a leader. 1 if is, 0 otherwise",
            self.is_leader.clone(),
        );
        registry.register(
            "etcd_server_leader_changes_seen",
            "The number of leader changes seen",
            self.leader_changes.clone(),
        );
        registry.register_collector(Box::new(Agreed(self.clone())));
        registry.register(
            "etcd_server_proposals_pending",
            "The current number of pending proposals to commit",
            self.pending.clone(),
        );
        registry.register(
            "etcd_server_proposals_failed",
            "The total number of failed proposals seen",
            self.failed.clone(),
        );
        registry.register(
            "cave_raft_driver_up",
            "Whether this node sends messages of Raft and asks for votes; 0 when that has ended",
            self.driver.clone(),
        );
        registry.register("cave_raft_term", "The term of Raft", self.term.clone());
        registry.register(
            "cave_raft_log_entries",
            "Entries in the log of Raft, which has all since the cluster was made",
            self.entries.clone(),
        );
        registry.register(
            "cave_raft_commit_duration_seconds",
            "Time from a proposal at this node until it is applied here",
            self.commit_seconds.clone(),
        );
        registry.register_collector(Box::new(Peers(peers)));
    }

    /// Those of a node that is alone: it leads, and there is no Raft.
    pub fn register_alone(registry: &mut Registry) {
        let (has_leader, is_leader): (Gauge, Gauge) = Default::default();
        has_leader.set(1);
        is_leader.set(1);
        registry.register(
            "etcd_server_has_leader",
            "Whether or not a leader exists. 1 is existence, 0 is not",
            has_leader,
        );
        registry.register(
            "etcd_server_is_leader",
            "Whether or not this member is a leader. 1 if is, 0 otherwise",
            is_leader,
        );
    }
}

/// A proposal that somebody waits for. It has failed if it is dropped before
/// [`Proposal::is_applied`].
pub struct Proposal {
    raft: Raft,
    begun: Instant,
    is_applied: bool,
}

impl Proposal {
    pub fn is_applied(mut self) {
        self.is_applied = true;
    }
}

impl Drop for Proposal {
    fn drop(&mut self) {
        self.raft.pending.dec();
        match self.is_applied {
            true => {
                let seconds = self.begun.elapsed().as_secs_f64();
                self.raft.commit_seconds.observe(seconds);
            }
            false => {
                self.raft.failed.inc();
            }
        }
    }
}

/// It is over when this is dropped.
pub struct Driver(Gauge);

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.set(0);
    }
}

/// How far the nodes agree, once this one knows.
#[derive(Debug)]
struct Agreed(Raft);

impl Collector for Agreed {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let Raft {
            committed,
            applied,
            entries,
            ..
        } = &self.0;
        if committed.get() == 0 && entries.get() != 0 {
            return Ok(());
        }
        write(
            &mut encoder,
            "etcd_server_proposals_committed_total",
            "The total number of consensus proposals committed.",
            committed,
        )?;
        write(
            &mut encoder,
            "etcd_server_proposals_applied_total",
            "The total number of consensus proposals applied.",
            applied,
        )
    }
}

struct Peers(Arc<PeerRegistry>);

impl fmt::Debug for Peers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Peers of {}", self.0.local_id)
    }
}

impl Collector for Peers {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let mut others = self.0.known_peer_ids();
        others.retain(|id| *id != self.0.local_id);
        if others.is_empty() {
            return Ok(());
        }
        // etcd writes the number of a member in hexadecimal, too.
        let hex = |id: NodeId| format!("{id:x}");
        let local = hex(self.0.local_id);
        let mut family = encoder.encode_descriptor(
            "etcd_network_active_peers",
            "The current number of active peer connections.",
            None,
            ConstGauge::new(0i64).metric_type(),
        )?;
        for peer in others {
            let is_there = self.0.is_heard(peer, SILENT);
            let labels = [("Local", local.clone()), ("Remote", hex(peer))];
            let gauge = ConstGauge::new(i64::from(is_there));
            gauge.encode(family.encode_family(&labels)?)?;
        }
        Ok(())
    }
}
