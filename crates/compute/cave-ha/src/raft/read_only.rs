// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use crate::error::HaResult;
use crate::raft::types::{LogIndex, NodeId};
use std::collections::{BTreeSet, HashMap};
use tokio::sync::oneshot;

/// Read-only request mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// Safe linearizable reads via leader heartbeat round-trip.
    ReadIndex,
    /// Low-latency reads using leader lease (clock-based, no extra round-trip).
    LeaseRead,
}

/// A pending read-only request waiting for confirmation.
pub struct ReadRequest {
    pub id: u64,
    /// The commit index at the time the read was received.
    pub index: LogIndex,
    /// Nodes that have confirmed the leader since then.
    pub acks: BTreeSet<NodeId>,
    /// The number of the first message to each node that was sent after the
    /// request: an answer to an earlier one confirms nothing.
    asked: HashMap<NodeId, u64>,
    /// Channel to notify the waiting client.
    pub resp: oneshot::Sender<HaResult<LogIndex>>,
}

/// Queue of pending ReadIndex requests on the leader.
pub struct ReadOnlyQueue {
    /// Ordered list of pending reads (FIFO).
    pending: Vec<ReadRequest>,
    /// Next request ID.
    next_id: u64,
    mode: ReadMode,
}

impl ReadOnlyQueue {
    pub fn new(mode: ReadMode) -> Self {
        Self {
            pending: Vec::new(),
            next_id: 1,
            mode,
        }
    }

    /// Add a new read request at the current commit index.
    pub fn add(&mut self, index: LogIndex, resp: oneshot::Sender<HaResult<LogIndex>>) -> u64 {
        self.add_after(index, HashMap::new(), resp)
    }

    /// Like [`Self::add`], where `asked` has the numbers of the next messages.
    pub fn add_after(
        &mut self,
        index: LogIndex,
        asked: HashMap<NodeId, u64>,
        resp: oneshot::Sender<HaResult<LogIndex>>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.push(ReadRequest {
            id,
            index,
            acks: BTreeSet::new(),
            asked,
            resp,
        });
        id
    }

    /// Record a heartbeat acknowledgement from `peer`.
    /// Returns list of requests that now have quorum (to be resolved).
    pub fn ack(&mut self, peer: NodeId, quorum: usize) -> Vec<ReadRequest> {
        self.ack_of(peer, u64::MAX, |acks| acks.len() >= quorum)
    }

    /// `peer` has answered the message with the number `seq`. Returns the
    /// requests that `has_quorum` now, in the order they came in (`recvAck` and
    /// `maybeAdvance`).
    pub fn ack_of(
        &mut self,
        peer: NodeId,
        seq: u64,
        has_quorum: impl Fn(&BTreeSet<NodeId>) -> bool,
    ) -> Vec<ReadRequest> {
        for req in &mut self.pending {
            if req.asked.get(&peer).is_none_or(|first| seq >= *first) {
                req.acks.insert(peer);
            }
        }
        // What confirms a request confirms those before it.
        let open = self.pending.iter().position(|req| !has_quorum(&req.acks));
        let ready = open.unwrap_or(self.pending.len());
        self.pending.drain(..ready).collect()
    }

    /// Check if LeaseRead is safe given last heartbeat time.
    pub fn lease_valid(
        &self,
        last_heartbeat: std::time::Instant,
        timeout: std::time::Duration,
    ) -> bool {
        self.mode == ReadMode::LeaseRead && last_heartbeat.elapsed() < timeout
    }

    /// Drain all requests (on leader step-down).
    pub fn drain_all(&mut self) -> Vec<ReadRequest> {
        std::mem::take(&mut self.pending)
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn mode(&self) -> ReadMode {
        self.mode
    }
}

/// Lease tracker for LeaseRead.
pub struct LeaderLease {
    granted_at: Option<std::time::Instant>,
    duration: std::time::Duration,
    round: Option<LeaseRound>,
}

/// The nodes were asked at `begin`, and `asked` has the numbers of the messages.
struct LeaseRound {
    begin: std::time::Instant,
    asked: HashMap<NodeId, u64>,
    acks: BTreeSet<NodeId>,
}

impl LeaderLease {
    pub fn new(duration: std::time::Duration) -> Self {
        Self {
            granted_at: None,
            duration,
            round: None,
        }
    }

    /// The nodes are asked now whether they still follow. A round that has no
    /// majority yet goes on until its lease would be over.
    pub fn ask(&mut self, now: std::time::Instant, asked: HashMap<NodeId, u64>) {
        let goes_on = |round: &LeaseRound| now.duration_since(round.begin) < self.duration;
        if !self.round.as_ref().is_some_and(goes_on) {
            self.round = Some(LeaseRound {
                begin: now,
                asked,
                acks: BTreeSet::new(),
            });
        }
    }

    /// `peer` has answered the message with the number `seq`. The lease counts
    /// from the question, once `has_quorum`.
    pub fn answered(
        &mut self,
        peer: NodeId,
        seq: u64,
        has_quorum: impl Fn(&BTreeSet<NodeId>) -> bool,
    ) {
        if let Some(round) = &mut self.round {
            if round.asked.get(&peer).is_some_and(|first| seq >= *first) {
                round.acks.insert(peer);
            }
            if has_quorum(&round.acks) {
                self.granted_at = Some(round.begin);
                self.round = None;
            }
        }
    }

    pub fn renew(&mut self) {
        self.granted_at = Some(std::time::Instant::now());
    }

    pub fn is_valid(&self) -> bool {
        self.granted_at
            .map(|t| t.elapsed() < self.duration)
            .unwrap_or(false)
    }

    pub fn invalidate(&mut self) {
        self.granted_at = None;
        self.round = None;
    }
}
