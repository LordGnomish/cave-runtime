// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Linearizable reads: a leader answers once a majority has confirmed that it
//! still leads, after it was asked.
//!
//! `TestReadOnlyOptionSafe`, `TestReadOnlyForNewLeader`,
//! `TestReadOnlyDuplicateRequest` and `TestReadOnlyWithLearner` of
//! `raft_test.go` in go.etcd.io/raft (Apache-2.0). One node is real here, and the
//! test speaks for the others.

use cave_ha::config::NodeConfig;
use cave_ha::error::{HaError, HaResult};
use cave_ha::metrics::Metrics;
use cave_ha::raft::messages::{
    AppendEntries, AppendEntriesReply, RaftMessage, ReadIndexRequest, RequestVoteReply,
};
use cave_ha::raft::node::{RaftHandle, RaftNode};
use cave_ha::raft::state_machine::NoopStateMachine;
use cave_ha::raft::types::{LogIndex, NodeId, NodeInfo};
use cave_ha::transport::memory::MemNetwork;
use prometheus_client::registry::Registry;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const SOON: Duration = Duration::from_secs(5);

/// Node 1, which leads, and what it sends to the others.
struct Leader {
    node: RaftHandle,
    sent: HashMap<NodeId, UnboundedReceiver<(NodeId, RaftMessage)>>,
    term: u64,
}

impl Leader {
    /// It has not heard yet that anybody has its first entry.
    async fn new(voters: u64, learners: u64) -> Self {
        let network = Arc::new(MemNetwork::new());
        let members: Vec<NodeInfo> = (1..=voters + learners)
            .map(|id| NodeInfo {
                id,
                addr: format!("mem:{id}"),
                is_learner: id > voters,
            })
            .collect();
        let (transport, _) = network.register(1);
        let others = 2..=voters + learners;
        let sent = others.map(|id| (id, network.register(id).1)).collect();
        let config = NodeConfig {
            id: 1,
            election_timeout_min: 1,
            election_timeout_max: 2,
            // Only what a request needs is sent.
            heartbeat_interval: 1_000_000,
            pre_vote: false,
            check_quorum: false,
            tick_duration: Duration::from_millis(5),
            ..Default::default()
        };
        let metrics = Metrics::new(&mut Registry::default());
        let machine = Arc::new(NoopStateMachine);
        let node = RaftNode::spawn(config, members, Arc::new(transport), machine, metrics);
        let mut leader = Self {
            node,
            sent,
            term: 0,
        };
        if voters > 1 {
            leader.is_elected(voters).await;
        }
        leader
    }

    async fn is_elected(&mut self, voters: u64) {
        while self.node.status().await.unwrap().role != "Leader" {
            while let Ok((_, message)) = self.sent.get_mut(&2).unwrap().try_recv() {
                let term = message.term();
                for voter in 2..=voters {
                    let reply = RequestVoteReply {
                        term,
                        vote_granted: true,
                        pre_vote: false,
                    };
                    let reply = RaftMessage::RequestVoteReply(reply);
                    self.node.send_msg(voter, reply).unwrap();
                }
            }
            sleep(Duration::from_millis(1)).await;
        }
        self.term = self.node.status().await.unwrap().term;
    }

    /// The last thing a node was sent, once there is something.
    async fn last_sent(&mut self, to: NodeId) -> AppendEntries {
        let sent = self.sent.get_mut(&to).unwrap();
        let mut last = None;
        while let Ok(Some((_, message))) = timeout(Duration::from_millis(50), sent.recv()).await {
            if let RaftMessage::AppendEntries(append) = message {
                last = Some(append);
            }
        }
        last.expect("nothing was sent")
    }

    /// `from` has got `append` and has everything up to `last_log_index`.
    async fn confirms(&self, from: NodeId, append: &AppendEntries, last_log_index: LogIndex) {
        let reply = AppendEntriesReply {
            term: append.term,
            success: true,
            conflict_index: 0,
            conflict_term: None,
            last_log_index,
            seq: append.seq,
        };
        let reply = RaftMessage::AppendEntriesReply(reply);
        self.node.send_msg(from, reply).unwrap();
        self.node.status().await.unwrap();
    }

    async fn asks(&self) -> JoinHandle<HaResult<LogIndex>> {
        let node = self.node.clone();
        let read = tokio::spawn(async move { node.read_index().await });
        sleep(Duration::from_millis(20)).await;
        read
    }
}

async fn is_open(read: &mut JoinHandle<HaResult<LogIndex>>) -> bool {
    timeout(Duration::from_millis(100), read).await.is_err()
}

async fn answer(read: JoinHandle<HaResult<LogIndex>>) -> HaResult<LogIndex> {
    let answer = timeout(SOON, read).await;
    answer.expect("the read has no answer").unwrap()
}

#[tokio::test]
async fn a_read_waits_for_a_majority() {
    let mut leader = Leader::new(5, 0).await;
    for id in 2..=5 {
        let first = leader.last_sent(id).await;
        leader.confirms(id, &first, 1).await;
    }
    let mut read = leader.asks().await;
    let sent = leader.last_sent(2).await;
    leader.confirms(2, &sent, 1).await;
    // The same node again is not another one.
    leader.confirms(2, &sent, 1).await;
    assert!(is_open(&mut read).await);
    let sent = leader.last_sent(3).await;
    leader.confirms(3, &sent, 1).await;
    assert_eq!(answer(read).await.unwrap(), 1);
}

/// What a node confirms is what it was sent, and not what the leader was asked
/// since then.
#[tokio::test]
async fn an_earlier_confirmation_is_not_for_a_later_read() {
    let mut leader = Leader::new(3, 0).await;
    let first = leader.last_sent(2).await;
    leader.confirms(2, &first, 1).await;
    let one = leader.asks().await;
    let to_one = leader.last_sent(2).await;
    let mut two = leader.asks().await;
    let to_two = leader.last_sent(2).await;
    leader.confirms(2, &first, 1).await;
    leader.confirms(2, &to_one, 1).await;
    assert_eq!(answer(one).await.unwrap(), 1);
    assert!(is_open(&mut two).await);
    leader.confirms(2, &to_two, 1).await;
    assert_eq!(answer(two).await.unwrap(), 1);
}

/// Before an entry of its own term is committed, a new leader does not know how
/// much is.
#[tokio::test]
async fn a_new_leader_commits_before_it_answers() {
    let mut leader = Leader::new(3, 0).await;
    let first = leader.last_sent(2).await;
    let mut read = leader.asks().await;
    leader.confirms(2, &first, 0).await;
    assert!(is_open(&mut read).await);
    let again = leader.last_sent(2).await;
    leader.confirms(2, &again, 1).await;
    let sent = leader.last_sent(2).await;
    leader.confirms(2, &sent, 1).await;
    assert_eq!(answer(read).await.unwrap(), 1);
}

#[tokio::test]
async fn a_learner_does_not_count() {
    let mut leader = Leader::new(3, 2).await;
    let first = leader.last_sent(2).await;
    leader.confirms(2, &first, 1).await;
    let mut read = leader.asks().await;
    for id in [4, 5] {
        let sent = leader.last_sent(id).await;
        leader.confirms(id, &sent, 1).await;
    }
    assert!(is_open(&mut read).await);
    let sent = leader.last_sent(3).await;
    leader.confirms(3, &sent, 1).await;
    assert_eq!(answer(read).await.unwrap(), 1);
}

/// A leader that hears of a later term has nothing to say any more.
#[tokio::test]
async fn a_read_ends_with_the_leadership() {
    let mut leader = Leader::new(3, 0).await;
    let first = leader.last_sent(2).await;
    let postponed = leader.asks().await;
    leader.confirms(2, &first, 1).await;
    let read = leader.asks().await;
    let later = RaftMessage::AppendEntries(AppendEntries {
        term: leader.term + 1,
        leader_id: 3,
        ..first
    });
    leader.node.send_msg(3, later).unwrap();
    for read in [postponed, read] {
        let ended = answer(read).await;
        assert!(matches!(ended, Err(HaError::NotLeader { .. })), "{ended:?}");
    }
}

/// Another node that asks has to wait as well.
#[tokio::test]
async fn a_read_for_another_node_waits_too() {
    let mut leader = Leader::new(3, 0).await;
    let first = leader.last_sent(2).await;
    leader.confirms(2, &first, 1).await;
    leader.last_sent(3).await;
    let request = ReadIndexRequest {
        term: leader.term,
        from: 3,
        id: 7,
    };
    let request = RaftMessage::ReadIndexRequest(request);
    leader.node.send_msg(3, request).unwrap();
    let reply = async |leader: &mut Leader| {
        let sent = leader.sent.get_mut(&3).unwrap();
        while let Ok(Some((_, message))) = timeout(Duration::from_millis(100), sent.recv()).await {
            if let RaftMessage::ReadIndexReply(reply) = message {
                return Some(reply);
            }
        }
        None
    };
    assert!(reply(&mut leader).await.is_none());
    let sent = leader.last_sent(2).await;
    leader.confirms(2, &sent, 1).await;
    let reply = reply(&mut leader).await.expect("an answer");
    assert_eq!((reply.id, reply.read_index, reply.success), (7, 1, true));
}
