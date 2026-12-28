// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Each rule by itself, in a node that somebody writes to.

use cave_quorum::{
    AppendEntriesArgs, AppendEntriesReply, LogEntry, LogIndex, Node, NodeId, PersistentState,
    RequestVoteArgs, RequestVoteReply, Role, Term,
};

/// Entries with these terms, from the first place on.
fn log(terms: &[Term]) -> Vec<LogEntry> {
    entries(0, terms)
}

/// The same behind the place `prev`. The command says where it is from.
fn entries(prev: LogIndex, terms: &[Term]) -> Vec<LogEntry> {
    let entry = |(index, term): (LogIndex, &Term)| LogEntry {
        term: *term,
        index,
        command: vec![*term as u8, index as u8],
    };
    (prev + 1..).zip(terms).map(entry).collect()
}

/// Node 1 of so many, in `term`, with a log that has these terms.
fn node(members: NodeId, term: Term, terms: &[Term]) -> Node {
    let state = PersistentState {
        current_term: term,
        voted_for: None,
        log: log(terms),
    };
    Node::new(1, (1..=members).collect(), state, (0, 0))
}

/// The same as the leader of the next term.
fn leader(members: NodeId, term: Term, terms: &[Term]) -> Node {
    let mut node = node(members, term, terms);
    let step = node.election_timeout();
    node.take(step);
    for other in 2..=members {
        let step = node.vote_reply(other, &vote(term + 1, true));
        node.take(step);
    }
    assert_eq!(node.role, Role::Leader);
    node
}

fn asks(candidate_id: NodeId, term: Term, last: (LogIndex, Term)) -> RequestVoteArgs {
    RequestVoteArgs {
        term,
        candidate_id,
        last_log_index: last.0,
        last_log_term: last.1,
    }
}

fn vote(term: Term, vote_granted: bool) -> RequestVoteReply {
    RequestVoteReply { term, vote_granted }
}

fn append(term: Term, prev: (LogIndex, Term), new: &[Term], commit: LogIndex) -> AppendEntriesArgs {
    AppendEntriesArgs {
        term,
        leader_id: 2,
        prev_log_index: prev.0,
        prev_log_term: prev.1,
        entries: entries(prev.0, new),
        leader_commit: commit,
    }
}

fn has_it(term: Term) -> AppendEntriesReply {
    AppendEntriesReply {
        term,
        success: true,
        conflict_index: 0,
    }
}

fn tries_again_at(conflict_index: LogIndex, term: Term) -> AppendEntriesReply {
    AppendEntriesReply {
        term,
        success: false,
        conflict_index,
    }
}

fn terms(node: &Node) -> Vec<Term> {
    node.persistent.log.iter().map(|entry| entry.term).collect()
}

// ── Votes ────────────────────────────────────────────────────────────────────

#[test]
fn a_vote_is_written_before_it_is_given_and_there_is_one_in_a_term() {
    let mut node = node(3, 1, &[]);
    let step = node.request_vote(&asks(2, 3, (0, 0)));
    let write = step.write.as_ref().expect("a vote is written");
    assert_eq!((write.current_term, write.voted_for), (3, Some(2)));
    assert!(step.waits_anew);
    assert_eq!(node.take(step), vote(3, true));
    // Nobody else gets one in this term, and the same one again.
    let step = node.request_vote(&asks(3, 3, (9, 3)));
    assert!(step.write.is_none() && !step.waits_anew);
    assert_eq!(node.take(step), vote(3, false));
    let step = node.request_vote(&asks(2, 3, (0, 0)));
    assert!(step.write.is_none());
    assert_eq!(node.take(step), vote(3, true));
    let step = node.request_vote(&asks(3, 4, (0, 0)));
    assert_eq!(node.take(step), vote(4, true));
    assert_eq!(node.persistent.voted_for, Some(3));
}

#[test]
fn a_step_that_nobody_takes_has_changed_nothing() {
    let mut node = node(3, 1, &[1]);
    let before = format!("{node:?}");
    let _ = node.request_vote(&asks(2, 3, (1, 1)));
    let _ = node.append_entries(append(3, (1, 1), &[3], 2));
    let _ = node.election_timeout();
    assert_eq!(format!("{node:?}"), before);
    let step = node.append_entries(append(3, (1, 1), &[3], 2));
    assert_eq!(node.take(step), has_it(3));
    assert_ne!(format!("{node:?}"), before);
}

#[test]
fn a_node_votes_for_a_log_that_is_at_least_as_new() {
    // The last entry of this node has the index 3 and the term 2.
    for (last, granted) in [
        ((3, 2), true),
        ((4, 2), true),
        ((1, 3), true),
        ((2, 2), false),
        ((9, 1), false),
        ((0, 0), false),
    ] {
        let mut node = node(3, 2, &[1, 1, 2]);
        let step = node.request_vote(&asks(2, 5, last));
        assert_eq!(node.take(step), vote(5, granted), "{last:?}");
        // The term is taken up in any case, and the vote is free if it was not given.
        assert_eq!(node.persistent.current_term, 5);
        assert_eq!(node.persistent.voted_for, granted.then_some(2));
    }
}

#[test]
fn more_than_half_of_the_members_make_a_leader() {
    for (members, votes) in [(2, 1), (3, 1), (4, 2), (5, 2), (7, 3)] {
        let mut node = node(members, 4, &[]);
        let step = node.election_timeout();
        let write = step.write.as_ref().expect("the own vote is written");
        assert_eq!((write.current_term, write.voted_for), (5, Some(1)));
        assert_eq!(node.take(step).len() as u64, members - 1);
        // These do not count: a refusal, an earlier term, a stranger, itself.
        for (from, reply) in [
            (2, vote(5, false)),
            (2, vote(4, true)),
            (9, vote(5, true)),
            (1, vote(5, true)),
        ] {
            let step = node.vote_reply(from, &reply);
            node.take(step);
        }
        for from in 2..2 + votes {
            assert_eq!(node.role, Role::Candidate, "{members}: {from}");
            // All but the last one say it twice.
            for _ in 0..=u64::from(from < 1 + votes) {
                let step = node.vote_reply(from, &vote(5, true));
                node.take(step);
            }
        }
        assert_eq!((node.role, node.leader_id), (Role::Leader, Some(1)));
    }
}

/// One node is more than half of one.
#[test]
fn a_node_that_is_alone_leads_at_once() {
    let mut node = node(1, 0, &[]);
    let step = node.election_timeout();
    assert!(step.write.is_some());
    assert!(node.take(step).is_empty());
    assert_eq!(node.role, Role::Leader);
    let step = node.propose(b"x".to_vec()).expect("a leader takes it");
    assert_eq!(node.take(step), 1);
    assert_eq!(node.take_committed_entries().len(), 1);
}

#[test]
fn behind_the_last_term_nobody_stands_for_election() {
    let node = node(3, Term::MAX, &[]);
    let mut same = node.clone();
    let step = node.election_timeout();
    assert!(step.write.is_none());
    assert!(same.take(step).is_empty());
    assert_eq!(same.role, Role::Follower);
}

// ── Appends ──────────────────────────────────────────────────────────────────

#[test]
fn an_append_makes_the_log_the_same_up_to_its_last_entry() {
    for (what, prev, new, after, written) in [
        (
            "behind the end",
            (3, 2),
            &[4, 4][..],
            &[1, 1, 2, 4, 4][..],
            2,
        ),
        ("nothing new", (3, 2), &[], &[1, 1, 2], 0),
        ("what is there already", (0, 0), &[1, 1], &[1, 1, 2], 0),
        ("some of it is there", (1, 1), &[1, 2, 3], &[1, 1, 2, 3], 1),
        ("another one at the end", (2, 1), &[3], &[1, 1, 3], 1),
        ("others from the second on", (1, 1), &[4], &[1, 4], 1),
        ("all of it is another one", (0, 0), &[2, 2], &[2, 2], 2),
    ] {
        let mut node = node(3, 2, &[1, 1, 2]);
        let step = node.append_entries(append(4, prev, new, 0));
        let write = step.write.as_ref().expect("the term is new");
        assert_eq!(write.entries.len(), written, "{what}");
        assert!(step.waits_anew);
        assert_eq!(node.take(step), has_it(4), "{what}");
        assert_eq!(terms(&node), after, "{what}");
        assert_eq!((node.role, node.leader_id), (Role::Follower, Some(2)));
    }
}

/// An answer that comes at once, because the disk has everything already.
#[test]
fn what_is_on_the_disk_is_not_written_again() {
    let mut node = node(3, 2, &[1, 2]);
    for (prev, new) in [((2, 2), &[][..]), ((0, 0), &[1]), ((1, 1), &[2])] {
        let step = node.append_entries(append(2, prev, new, 0));
        assert!(step.write.is_none());
        assert_eq!(node.take(step), has_it(2));
        assert_eq!(terms(&node), [1, 2]);
    }
}

// ── Answers to a leader ──────────────────────────────────────────────────────

#[test]
fn an_entry_is_kept_when_more_than_half_have_it() {
    for (members, others) in [(2, 1), (3, 1), (4, 2), (5, 2), (7, 3)] {
        let mut leader = leader(members, 1, &[]);
        for _ in 0..2 {
            let step = leader.propose(b"x".to_vec()).expect("a leader takes it");
            leader.take(step);
        }
        for from in 2..2 + others {
            assert_eq!(leader.commit_index, 0, "{members}: {from}");
            // Nobody counts twice.
            for _ in 0..members {
                let step = leader.append_reply(from, &has_it(2), 0, 1);
                leader.take(step);
            }
        }
        assert_eq!(leader.commit_index, 1, "{members}");
    }
}

/// The log of the others can be another one by now.
#[test]
fn an_answer_counts_in_the_term_that_it_is_from() {
    let mut leader = leader(3, 4, &[]);
    let step = leader.propose(b"x".to_vec()).expect("a leader takes it");
    leader.take(step);
    for reply in [has_it(4), tries_again_at(1, 4), has_it(1)] {
        let before = format!("{leader:?}");
        let step = leader.append_reply(2, &reply, 0, 1);
        assert!(step.write.is_none());
        leader.take(step);
        assert_eq!(format!("{leader:?}"), before, "{reply:?}");
    }
    let step = leader.append_reply(2, &has_it(5), 0, 1);
    leader.take(step);
    assert_eq!(leader.commit_index, 1);
}

#[test]
fn only_members_count_and_only_for_what_the_leader_has() {
    let mut leader = leader(3, 1, &[]);
    let step = leader.propose(b"x".to_vec()).expect("a leader takes it");
    leader.take(step);
    let before = format!("{leader:?}");
    for (from, entries) in [(9, 1), (1, 1), (2, 2), (2, usize::MAX)] {
        let step = leader.append_reply(from, &has_it(2), LogIndex::from(entries == 2), entries);
        leader.take(step);
        assert_eq!(format!("{leader:?}"), before, "{from} {entries}");
    }
}

#[test]
fn whoever_hears_of_a_later_term_follows_in_it() {
    let mut leader = leader(3, 1, &[]);
    let step = leader.append_reply(2, &has_it(7), 0, 0);
    let write = step.write.as_ref().expect("the term is written");
    assert_eq!((write.current_term, write.voted_for), (7, None));
    assert!(step.waits_anew);
    leader.take(step);
    assert_eq!((leader.role, leader.leader_id), (Role::Follower, None));
    // A follower does nothing with an answer.
    let step = leader.append_reply(2, &has_it(7), 0, 1);
    leader.take(step);
    assert_eq!(leader.commit_index, 0);
}

// ── A start ──────────────────────────────────────────────────────────────────

#[test]
fn what_was_carried_out_is_not_given_out_again() {
    let state = PersistentState {
        current_term: 3,
        voted_for: None,
        log: log(&[1, 1, 3]),
    };
    // Without that entry in it this is another log, and all of it is new.
    for (applied, begins_behind) in [
        ((0, 0), 0),
        ((2, 1), 2),
        ((3, 3), 3),
        ((3, 2), 0),
        ((4, 3), 0),
        ((0, 1), 0),
    ] {
        let mut node = Node::new(1, vec![1, 2, 3], state.clone(), applied);
        assert_eq!(node.commit_index, begins_behind, "{applied:?}");
        assert!(node.take_committed_entries().is_empty());
        let step = node.append_entries(append(3, (3, 3), &[], 3));
        node.take(step);
        let given: Vec<_> = node.take_committed_entries();
        assert_eq!(given, state.log[begins_behind as usize..], "{applied:?}");
        assert!(node.take_committed_entries().is_empty());
    }
}
