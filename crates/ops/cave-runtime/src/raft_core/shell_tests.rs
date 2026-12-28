// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `raft_core` adds to the rules: the file, the time, and how much is sent
//! at once.

use super::*;
use crate::raft_driver::{RaftRpc, RaftRpcReply};
use tempfile::TempDir;

/// Node 1, 2 or 3 of three, in a folder of its own below `folder`.
fn node(folder: &TempDir, number: NodeId) -> RaftCore {
    let folder = folder.path().join(number.to_string());
    RaftCore::load_or_init(number, vec![1, 2, 3], &folder, Instant::now()).unwrap()
}

/// What the leader has for node `to` now, or an empty message.
fn to(leader: &mut RaftCore, to: NodeId) -> AppendEntriesArgs {
    let now = leader.next_heartbeat_deadline;
    let messages = leader.tick(now).unwrap().into_iter();
    let mut for_it = messages.filter(|(message, _)| message.to == to);
    match for_it.next().map(|(message, _)| message.msg) {
        Some(OutboundMessage::AppendEntries(args)) => args,
        other => panic!("{other:?}"),
    }
}

/// A node that was away is given what it lacks, however much that is: each
/// message is one that a node of any version takes.
#[test]
fn a_node_that_was_away_gets_everything_in_parts() {
    let folder = TempDir::new().unwrap();
    let now = Instant::now();
    let (mut leader, mut away) = (node(&folder, 1), node(&folder, 2));
    leader.become_leader_for_test(now);
    // 3 MiB together, and one change that is larger than what is sent at once.
    for size in [100, 100, 700, 100, 100, 100, 100, 1772] {
        leader.propose(vec![b'x'; size * 1024]).unwrap();
    }
    // Some other node has led since, so nobody knows what this one has.
    leader.become_candidate_for_test(now);
    leader.become_leader_for_test(now);
    let mut messages = 0;
    while away.log_len() < leader.log_len() {
        let args = to(&mut leader, 2);
        let (prev, entries) = (args.prev_log_index, args.entries.len());
        let rpc = RaftRpc::AppendEntries(args);
        let length = serde_json::to_vec(&rpc).unwrap().len();
        assert!(entries == 1 || length < 2 * 1024 * 1024, "{length}");
        let RaftRpc::AppendEntries(args) = rpc else {
            unreachable!()
        };
        let reply = away.handle_append_entries(args, now).unwrap();
        leader
            .handle_append_entries_reply(2, reply, prev, entries, now)
            .unwrap();
        messages += 1;
        assert!(messages < 10, "{} of 8", away.log_len());
    }
    assert_eq!(away.persistent.log, leader.persistent.log);
}

/// The form of the messages and of the file, which other versions read.
#[test]
fn messages_and_state_are_written_as_before() {
    let entry = LogEntry {
        term: 2,
        index: 1,
        command: b"a".to_vec(),
    };
    let rpcs = [
        (
            RaftRpc::RequestVote(RequestVoteArgs {
                term: 3,
                candidate_id: 1,
                last_log_index: 4,
                last_log_term: 2,
            }),
            r#"{"type":"RequestVote","term":3,"candidate_id":1,"last_log_index":4,"last_log_term":2}"#,
        ),
        (
            RaftRpc::AppendEntries(AppendEntriesArgs {
                term: 3,
                leader_id: 1,
                prev_log_index: 0,
                prev_log_term: 0,
                entries: vec![entry.clone()],
                leader_commit: 1,
            }),
            concat!(
                r#"{"type":"AppendEntries","term":3,"leader_id":1,"prev_log_index":0,"#,
                r#""prev_log_term":0,"entries":[{"term":2,"index":1,"command":[97]}],"#,
                r#""leader_commit":1}"#
            ),
        ),
    ];
    for (rpc, text) in rpcs {
        assert_eq!(serde_json::to_string(&rpc).unwrap(), text);
        let read: RaftRpc = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), text);
    }
    let replies = [
        (
            RaftRpcReply::RequestVote(RequestVoteReply {
                term: 3,
                vote_granted: true,
            }),
            r#"{"type":"RequestVote","term":3,"vote_granted":true}"#,
        ),
        (
            RaftRpcReply::AppendEntries(AppendEntriesReply {
                term: 3,
                success: false,
                conflict_index: 7,
            }),
            r#"{"type":"AppendEntries","term":3,"success":false,"conflict_index":7}"#,
        ),
    ];
    for (reply, text) in replies {
        assert_eq!(serde_json::to_string(&reply).unwrap(), text);
        let read: RaftRpcReply = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), text);
    }

    let folder = TempDir::new().unwrap();
    let mut core = node(&folder, 1);
    core.persistent = PersistentState {
        current_term: 2,
        voted_for: Some(3),
        log: vec![entry],
    };
    core.save_persistent().unwrap();
    let written = std::fs::read_to_string(&core.state_path).unwrap();
    let text = r#"{"current_term":2,"voted_for":3,"log":[{"term":2,"index":1,"command":[97]}]}"#;
    assert_eq!(written, text);
    assert_eq!(node(&folder, 1).persistent, core.persistent);
}
