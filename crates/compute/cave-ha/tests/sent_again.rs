// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is sent more than once, late, or to a node that does not answer. One
//! node is real here, and the test speaks for the others.

use cave_ha::config::NodeConfig;
use cave_ha::metrics::Metrics;
use cave_ha::raft::log::LogEntry;
use cave_ha::raft::messages::{AppendEntries, AppendEntriesReply, RaftMessage, RequestVoteReply};
use cave_ha::raft::node::{RaftHandle, RaftNode};
use cave_ha::raft::state_machine::NoopStateMachine;
use cave_ha::raft::types::{LogIndex, NodeId, NodeInfo, Term};
use cave_ha::transport::memory::MemNetwork;
use cave_ha::transport::{TcpTransport, Transport};
use prometheus_client::registry::Registry;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::timeout;

const SOON: Duration = Duration::from_secs(5);

/// Node 1 of three, and what it sends to node 2.
fn node(config: NodeConfig) -> (RaftHandle, UnboundedReceiver<(NodeId, RaftMessage)>) {
    let network = MemNetwork::new();
    let members = (1..=3).map(|id| NodeInfo {
        id,
        addr: format!("mem:{id}"),
        is_learner: false,
    });
    let (transport, _) = network.register(1);
    let (_, sent) = network.register(2);
    let metrics = Metrics::new(&mut Registry::default());
    let machine = Arc::new(NoopStateMachine);
    let node = RaftNode::spawn(
        config,
        members.collect(),
        Arc::new(transport),
        machine,
        metrics,
    );
    (node, sent)
}

/// Asks nobody for a vote during the test.
fn follower() -> (RaftHandle, UnboundedReceiver<(NodeId, RaftMessage)>) {
    node(NodeConfig {
        election_timeout_min: 1_000_000,
        election_timeout_max: 2_000_000,
        ..Default::default()
    })
}

type Range = std::ops::RangeInclusive<LogIndex>;

fn append(term: Term, prev: (LogIndex, Term), entries: Range, commit: LogIndex) -> AppendEntries {
    AppendEntries {
        term,
        leader_id: 2,
        prev_log_index: prev.0,
        prev_log_term: prev.1,
        entries: entries
            .map(|index| LogEntry::new_normal(index, term, vec![index as u8]))
            .collect(),
        leader_commit: commit,
        seq: 1,
    }
}

async fn answer(
    (node, sent): &mut (RaftHandle, UnboundedReceiver<(NodeId, RaftMessage)>),
    message: AppendEntries,
) -> AppendEntriesReply {
    node.send_msg(2, RaftMessage::AppendEntries(message))
        .unwrap();
    match timeout(SOON, sent.recv()).await.unwrap().unwrap().1 {
        RaftMessage::AppendEntriesReply(reply) => reply,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn entries_that_come_again_take_nothing_away() {
    let mut follower = follower();
    answer(&mut follower, append(1, (0, 0), 1..=8, 8)).await;
    let reply = answer(&mut follower, append(1, (2, 1), 3..=4, 8)).await;
    // It speaks of what it was sent, as `handleAppendEntries` of raft.go does.
    assert_eq!((reply.success, reply.last_log_index), (true, 4));
    let status = follower.0.status().await.unwrap();
    assert_eq!((status.last_log_index, status.commit_index), (8, 8));
}

#[tokio::test]
async fn entries_of_another_term_take_the_place_of_the_old_ones() {
    let mut follower = follower();
    answer(&mut follower, append(1, (0, 0), 1..=8, 2)).await;
    answer(&mut follower, append(2, (3, 1), 4..=5, 2)).await;
    let status = follower.0.status().await.unwrap();
    assert_eq!((status.last_log_index, status.last_log_term), (5, 2));
}

#[tokio::test]
async fn only_what_the_leader_has_seen_here_is_committed() {
    let mut follower = follower();
    answer(&mut follower, append(1, (0, 0), 1..=3, 0)).await;
    // Another leader, whose entries 2 and 3 are others.
    let nothing = AppendEntries {
        entries: vec![],
        ..append(2, (1, 1), 2..=2, 3)
    };
    let reply = answer(&mut follower, nothing).await;
    assert_eq!((reply.success, reply.last_log_index), (true, 1));
    assert_eq!(follower.0.status().await.unwrap().commit_index, 1);
}

#[tokio::test]
async fn a_node_that_does_not_answer_gets_no_more_than_the_window() {
    let depth = 4;
    let (leader, mut sent) = node(NodeConfig {
        election_timeout_min: 1,
        election_timeout_max: 2,
        heartbeat_interval: 1,
        pipeline_depth: depth,
        pre_vote: false,
        check_quorum: false,
        tick_duration: Duration::from_millis(5),
        ..Default::default()
    });
    let (mut with_entries, mut without, mut last) = (0, 0, 0);
    let mut term = 0;
    while without < 20 {
        match timeout(SOON, sent.recv()).await.unwrap().unwrap().1 {
            RaftMessage::RequestVote(vote) => {
                term = vote.term;
                let reply = RequestVoteReply {
                    term,
                    vote_granted: true,
                    pre_vote: false,
                };
                let reply = RaftMessage::RequestVoteReply(reply);
                leader.send_msg(2, reply).unwrap();
            }
            RaftMessage::AppendEntries(append) => {
                last = append.seq;
                match append.entries.is_empty() {
                    true => without += 1,
                    false => with_entries += 1,
                }
                assert!(with_entries <= depth, "more than the window");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(with_entries, depth);

    // An answer to a later message says that the earlier ones are not on their
    // way any more.
    let reply = RaftMessage::AppendEntriesReply(AppendEntriesReply {
        term,
        success: true,
        conflict_index: 0,
        conflict_term: None,
        last_log_index: 0,
        seq: last,
    });
    leader.send_msg(2, reply).unwrap();
    let mut again = 0;
    while again < depth {
        let message = timeout(SOON, sent.recv())
            .await
            .expect("no entries")
            .unwrap();
        if let RaftMessage::AppendEntries(append) = message.1 {
            again += usize::from(!append.entries.is_empty());
        }
    }
}

#[tokio::test]
async fn nodes_understand_each_other_over_tcp() {
    let free = || {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    };
    let addresses: HashMap<NodeId, String> = HashMap::from([(1, free()), (2, free())]);
    let (to_one, mut one) = unbounded_channel();
    let (to_two, mut two) = unbounded_channel();
    let first = TcpTransport::new(1, &addresses[&1], addresses.clone(), to_one);
    let second = TcpTransport::new(2, &addresses[&2], addresses.clone(), to_two);
    let (first, second) = (first.await.unwrap(), second.await.unwrap());

    let message = append(3, (2, 1), 3..=4, 2);
    let message = RaftMessage::AppendEntries(message);
    first.send(2, message.clone()).await.unwrap();
    let (from, received) = timeout(SOON, two.recv()).await.expect("nothing").unwrap();
    assert_eq!((from, received.term()), (1, 3));
    second.send(1, message).await.unwrap();
    let (from, _) = timeout(SOON, one.recv()).await.expect("nothing").unwrap();
    assert_eq!(from, 2);
}
