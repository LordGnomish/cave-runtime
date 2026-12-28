// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `raft_core` adds to the rules: the file, the time, and how much is sent
//! at once.

use super::*;
use crate::raft_driver::{RaftHandle, RaftRpc, RaftRpcReply, run_driver};
use crate::raft_transport::PeerRegistry;
use std::sync::Arc;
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
    let written = fs::read_to_string(&core.state_path).unwrap();
    let text = r#"{"current_term":2,"voted_for":3,"log":[{"term":2,"index":1,"command":[97]}]}"#;
    assert_eq!(written, text);
    assert_eq!(node(&folder, 1).persistent, core.persistent);
}

// ── A disk that refuses a write ──────────────────────────────────────────────

/// Something is in the way of the draft, for as long as this is there.
struct Refuses(PathBuf);

impl Refuses {
    fn of(core: &RaftCore) -> Self {
        let draft = core.state_path.with_extension("bin.tmp");
        fs::create_dir_all(&draft).unwrap();
        Self(draft)
    }
}

impl Drop for Refuses {
    fn drop(&mut self) {
        fs::remove_dir(&self.0).unwrap();
    }
}

fn entries(from: LogIndex, to: LogIndex) -> Vec<LogEntry> {
    let entry = |index| LogEntry {
        term: 1,
        index,
        command: vec![index as u8],
    };
    (from..=to).map(entry).collect()
}

fn append(entries: Vec<LogEntry>) -> AppendEntriesArgs {
    AppendEntriesArgs {
        term: 1,
        leader_id: 2,
        prev_log_index: entries.first().map_or(0, |entry| entry.index - 1),
        prev_log_term: u64::from(entries.first().is_some_and(|entry| entry.index > 1)),
        entries,
        leader_commit: 0,
    }
}

fn asks(candidate_id: NodeId, term: Term) -> RequestVoteArgs {
    RequestVoteArgs {
        term,
        candidate_id,
        last_log_index: 9,
        last_log_term: 1,
    }
}

/// It is as if the message had never come: the same one is not answered as if its
/// entries were there, however often it comes.
#[test]
fn what_the_disk_refuses_has_not_happened() {
    let folder = TempDir::new().unwrap();
    let now = Instant::now();
    let mut core = node(&folder, 1);
    core.handle_append_entries(append(entries(1, 2)), now)
        .unwrap();
    let before = core.persistent.clone();
    {
        let _refuses = Refuses::of(&core);
        for _ in 0..3 {
            let more = append(entries(3, 4));
            assert!(core.handle_append_entries(more, now).is_err());
            assert!(core.handle_request_vote(asks(3, 7), now).is_err());
            assert_eq!(core.persistent, before);
            assert_eq!(node(&folder, 1).persistent, before);
        }
        // What is there already needs no disk.
        let same = append(entries(1, 2));
        assert!(core.handle_append_entries(same, now).unwrap().success);
    }
    let reply = core.handle_append_entries(append(entries(3, 4)), now);
    assert!(reply.unwrap().success);
    assert_eq!(node(&folder, 1).persistent.log, entries(1, 4));
    // Nobody has got the vote of the term yet.
    let reply = core.handle_request_vote(asks(2, 7), now);
    assert!(reply.unwrap().vote_granted);
    assert_eq!(node(&folder, 1).persistent.voted_for, Some(2));
}

/// It asks nobody for a vote, and tries again after the usual time.
#[test]
fn a_node_whose_disk_refuses_its_own_vote_does_not_stand() {
    let folder = TempDir::new().unwrap();
    let mut core = node(&folder, 1);
    let mut late = core.election_deadline();
    {
        let _refuses = Refuses::of(&core);
        for _ in 0..3 {
            assert!(core.tick(late).is_err());
            assert_eq!((core.role(), core.current_term()), (Role::Follower, 0));
            assert!(core.tick(late).unwrap().is_empty());
            assert!(late < core.election_deadline());
            late = core.election_deadline();
        }
    }
    assert_eq!(core.tick(late).unwrap().len(), 2);
    assert_eq!((core.role(), core.current_term()), (Role::Candidate, 1));
}

/// The node goes on when the disk takes something again.
#[tokio::test]
async fn the_driver_outlives_a_write_that_fails() {
    let folder = TempDir::new().unwrap();
    let core = node(&folder, 1);
    let refuses = Refuses::of(&core);
    let handle = RaftHandle {
        core: Arc::new(tokio::sync::Mutex::new(core)),
        registry: Arc::new(PeerRegistry::new(1, "https://127.0.0.1:1".into())),
    };
    let driver = tokio::spawn(run_driver(handle.clone(), reqwest::Client::new()));
    // Longer than a node waits for a leader.
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(refuses);
    for _ in 0..200 {
        assert!(!driver.is_finished(), "nobody drives the node any more");
        if handle.core.lock().await.current_term() > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the node does not stand for election");
}

// ── A new leader ─────────────────────────────────────────────────────────────

/// Somebody can have had an answer for the last entries of the leader before. All
/// nodes see them without another change.
#[test]
fn a_new_leader_begins_with_an_entry_that_changes_nothing() {
    let folder = TempDir::new().unwrap();
    let mut core = node(&folder, 1);
    let now = Instant::now();
    core.handle_append_entries(append(entries(1, 2)), now)
        .unwrap();
    core.begin_term(now);
    assert_eq!(core.log_len(), 2, "it follows");
    core.become_leader_for_test(now);
    let second = Duration::from_secs(1);
    {
        let _refuses = Refuses::of(&core);
        core.begin_term(now);
        assert_eq!(core.log_len(), 2);
    }
    // Each try that fails is a line in the log, so there is not one at every turn.
    core.begin_term(now + second / 2);
    assert_eq!(core.log_len(), 2);
    for later in [second, second * 3] {
        core.begin_term(now + later);
        assert_eq!(core.log_len(), 3, "one is enough");
    }
    let entry = core.persistent.log_at(3).unwrap();
    let command = RaftCommand::decode(&entry.command).unwrap();
    assert_eq!((entry.term, command), (2, RaftCommand::NoOp));
}

#[tokio::test]
async fn the_driver_lets_a_new_leader_begin() {
    let folder = TempDir::new().unwrap();
    let mut core = node(&folder, 1);
    core.become_leader_for_test(Instant::now());
    let handle = RaftHandle {
        core: Arc::new(tokio::sync::Mutex::new(core)),
        registry: Arc::new(PeerRegistry::new(1, "https://127.0.0.1:1".into())),
    };
    let driver = tokio::spawn(run_driver(handle.clone(), reqwest::Client::new()));
    let begun = Instant::now();
    while handle.core.lock().await.log_len() == 0 {
        assert!(begun.elapsed() < Duration::from_secs(20), "it does not");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    driver.abort();
}

// ── What is on the disk ──────────────────────────────────────────────────────

/// After a power cut a file has its new content only if that was synced, and its
/// new name only if the folder was. So the answer waits for both, in this order.
#[test]
fn a_file_and_its_name_are_on_the_disk() {
    let folder = TempDir::new().unwrap();
    let below = folder.path().join("raft");
    let file = below.join("state.bin");
    let synced = std::cell::RefCell::new(Vec::new());
    let sync = |opened: &File| {
        let what = match opened.metadata()?.is_dir() {
            true => "folder",
            false => "draft",
        };
        let there = fs::read_to_string(&file).unwrap_or_default();
        synced.borrow_mut().push(format!("{what}: {there}"));
        Ok(())
    };
    // The folder is new, too, and has its name in the one above.
    replace(&file, b"one", sync).unwrap();
    assert_eq!(synced.take(), ["folder: ", "draft: ", "folder: one"]);
    replace(&file, b"two", sync).unwrap();
    assert_eq!(synced.take(), ["draft: one", "folder: two"]);

    // Some file systems sync no folder. Any other error is one.
    for (kind, works) in [
        (ErrorKind::InvalidInput, true),
        (ErrorKind::Unsupported, true),
        (ErrorKind::StorageFull, false),
        (ErrorKind::Other, false),
    ] {
        let of_folders = |opened: &File| match opened.metadata()?.is_dir() {
            true => Err(kind.into()),
            false => Ok(()),
        };
        assert_eq!(replace(&file, b"three", of_folders).is_ok(), works);
        let of_files = |opened: &File| match opened.metadata()?.is_dir() {
            true => Ok(()),
            false => Err(kind.into()),
        };
        assert!(replace(&file, b"four", of_files).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"three");
    }
}

// ── A file that cannot be read ───────────────────────────────────────────────

/// Neither is it taken for the file of a new node, nor written over.
#[test]
fn a_state_that_cannot_be_read_ends_the_start() {
    for (what, text) in [
        ("an empty file", ""),
        ("a part of it", r#"{"current_term":7,"voted_for":2,"lo"#),
        ("zeros", "\0\0\0\0\0\0"),
        ("another file", r#"{"version":1}"#),
        (
            "a gap in the log",
            r#"{"current_term":7,"voted_for":2,"log":[{"term":1,"index":2,"command":[]}]}"#,
        ),
        (
            "an entry of a term that is not yet",
            r#"{"current_term":7,"voted_for":2,"log":[{"term":8,"index":1,"command":[]}]}"#,
        ),
    ] {
        let folder = TempDir::new().unwrap();
        let state_path = node(&folder, 1).state_path.clone();
        fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        fs::write(&state_path, text).unwrap();
        let folder = folder.path().join("1");
        let started = RaftCore::load_or_init(1, vec![1, 2, 3], &folder, Instant::now());
        let error = match started {
            Ok(core) => panic!("{what}: a node in term {}", core.current_term()),
            Err(error) => format!("{error:#}"),
        };
        for word in [state_path.to_str().unwrap(), "docs/runbook/04"] {
            assert!(error.contains(word), "{what}: {error}");
        }
        assert_eq!(fs::read_to_string(&state_path).unwrap(), text, "{what}");
    }
}

/// What the runbook says to do then: the node gets the file of the one that leads.
#[test]
fn a_node_goes_on_with_the_state_of_the_leader() {
    let folder = TempDir::new().unwrap();
    let now = Instant::now();
    let (mut leader, mut broken) = (node(&folder, 1), node(&folder, 2));
    leader.become_leader_for_test(now);
    leader.propose(b"a".to_vec()).unwrap();
    let args = to(&mut leader, 2);
    broken.handle_append_entries(args, now).unwrap();
    fs::write(&broken.state_path, "").unwrap();

    fs::copy(&leader.state_path, &broken.state_path).unwrap();
    let mut again = node(&folder, 2);
    assert_eq!(again.persistent, leader.persistent);
    // It has no vote for somebody else in the term of that leader.
    let reply = again.handle_request_vote(asks(3, leader.current_term()), now);
    assert!(!reply.unwrap().vote_granted);
    leader.propose(b"b".to_vec()).unwrap();
    let args = to(&mut leader, 2);
    assert!(again.handle_append_entries(args, now).unwrap().success);
    assert_eq!(again.persistent.log, leader.persistent.log);
}
