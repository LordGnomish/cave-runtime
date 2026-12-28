// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Each rule by itself, in a node that somebody writes to.

#[path = "simulation/draw.rs"]
mod draw;

use cave_quorum::{
    AppendEntriesArgs, AppendEntriesReply, LogEntry, LogIndex, Node, NodeId, PersistentState,
    RequestVoteArgs, RequestVoteReply, Role, Term,
};
use draw::Draw;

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

/// Whoever has a vote can win. Somebody else who stood at the same time would be in
/// the way.
#[test]
fn a_node_that_gives_its_vote_waits_anew() {
    let node = node(3, 3, &[2]);
    let given = node.request_vote(&asks(2, 3, (1, 2)));
    assert!(given.waits_anew && given.write.is_some());
    let refused = node.request_vote(&asks(2, 3, (0, 0)));
    assert!(!refused.waits_anew && refused.write.is_none());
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

/// A leader does not stand for election again.
#[test]
fn a_leader_goes_on_when_its_time_is_up() {
    let mut leader = leader(3, 1, &[1]);
    let before = format!("{leader:?}");
    let step = leader.election_timeout();
    assert!(step.write.is_none() && !step.waits_anew);
    assert!(leader.take(step).is_empty());
    assert_eq!(format!("{leader:?}"), before);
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
        assert!(node.persistent.is_sound());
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

/// The leader goes back as far as it has to, at once if this log is much shorter.
#[test]
fn a_leader_hears_where_to_try_again() {
    for (terms, prev, from) in [
        (&[][..], (9, 3), 1),
        (&[1, 1], (9, 3), 2),
        (&[1, 1, 2, 2], (4, 3), 3),
        (&[1], (1, 3), 1),
    ] {
        let mut follower = node(3, 2, terms);
        let step = follower.append_entries(append(4, prev, &[], 0));
        let reply = follower.take(step);
        assert_eq!(reply, tries_again_at(from, 4), "{terms:?}");
        assert_eq!(follower.leader_id, Some(2));
    }
    // It goes there, never behind the one before, and never in front of what the
    // other one is known to have.
    let mut leader = leader(3, 1, &[1; 9]);
    let next = |leader: &Node| leader.next_index.get(&2).copied();
    assert_eq!(next(&leader), Some(10));
    for (hint, goes_to) in [(20, 9), (0, 8), (3, 3), (0, 2), (0, 1), (0, 1)] {
        let step = leader.append_reply(2, &tries_again_at(hint, 2), 0, 0);
        leader.take(step);
        assert_eq!(next(&leader), Some(goes_to), "{hint}");
    }
    let step = leader.append_reply(2, &has_it(2), 0, 5);
    leader.take(step);
    for _ in 0..3 {
        assert_eq!(next(&leader), Some(6));
        let step = leader.append_reply(2, &tries_again_at(2, 2), 0, 0);
        leader.take(step);
    }
}

/// What stands behind the last new entry can be from a leader that is gone.
#[test]
fn kept_is_what_the_leader_has_shown_to_be_the_same() {
    let mut node = node(3, 1, &[1, 1, 1, 1]);
    for (prev, new, commit, kept) in [
        ((1, 1), &[][..], 9, 1),
        ((1, 1), &[1], 9, 2),
        // It only goes up.
        ((1, 1), &[], 1, 2),
        ((2, 1), &[2], 3, 3),
    ] {
        let step = node.append_entries(append(3, prev, new, commit));
        assert_eq!(node.take(step), has_it(3));
        assert_eq!(node.commit_index, kept, "{prev:?} {new:?} {commit}");
    }
    assert_eq!(terms(&node), [1, 1, 2]);
}

#[test]
fn nothing_that_is_kept_goes() {
    let mut node = node(3, 2, &[1, 1, 2]);
    let step = node.append_entries(append(2, (3, 2), &[], 2));
    node.take(step);
    assert_eq!(node.commit_index, 2);
    let before = format!("{node:?}");
    for new in [&[3][..], &[1, 3], &[3, 3, 3, 3]] {
        let step = node.append_entries(append(3, (0, 0), new, 4));
        assert!(step.write.is_none());
        assert_eq!(node.take(step), tries_again_at(0, 2));
        assert_eq!(format!("{node:?}"), before);
    }
    // What is behind it can go.
    let step = node.append_entries(append(3, (2, 1), &[3], 2));
    assert_eq!(node.take(step), has_it(3));
    assert_eq!(terms(&node), [1, 1, 3]);
}

#[test]
fn a_message_that_does_not_fit_together_changes_nothing() {
    let with = |change: &dyn Fn(&mut AppendEntriesArgs)| {
        let mut args = append(3, (2, 1), &[2, 3], 3);
        change(&mut args);
        args
    };
    for (what, args) in [
        ("a gap", with(&|args| drop(args.entries.remove(0)))),
        (
            "a gap further back",
            with(&|args| args.entries[1].index = 5),
        ),
        ("the index 0", with(&|args| args.entries[0].index = 0)),
        ("one twice", with(&|args| args.entries[1].index = 3)),
        (
            "an earlier term behind",
            with(&|args| args.entries[1].term = 1),
        ),
        (
            "an earlier term in front",
            with(&|args| args.entries[0].term = 0),
        ),
        (
            "a term that is not yet",
            with(&|args| args.entries[1].term = 4),
        ),
        (
            "a later term in front of it",
            with(&|args| {
                args.entries.clear();
                args.prev_log_term = 4;
            }),
        ),
        (
            "a term in front of the first entry",
            with(&|args| {
                (args.prev_log_index, args.entries) = (0, entries(0, &[2]));
            }),
        ),
        (
            "an index behind the last number",
            with(&|args| {
                args.prev_log_index = LogIndex::MAX;
                args.entries[0].index = 0;
            }),
        ),
    ] {
        let mut node = node(3, 2, &[1, 1]);
        let before = format!("{node:?}");
        let step = node.append_entries(args);
        assert!(step.write.is_none(), "{what}");
        assert!(!step.waits_anew, "{what}");
        assert_eq!(node.take(step), tries_again_at(0, 2), "{what}");
        assert_eq!(format!("{node:?}"), before, "{what}");
    }
    let mut node = node(3, 2, &[1, 1]);
    let step = node.append_entries(with(&|_| {}));
    assert_eq!(node.take(step), has_it(3));
}

#[test]
fn a_leader_has_no_other_one_in_its_term() {
    let mut leader = leader(3, 1, &[1]);
    let step = leader.append_entries(append(2, (0, 0), &[], 0));
    assert_eq!(leader.take(step), tries_again_at(0, 2));
    assert_eq!((leader.role, leader.leader_id), (Role::Leader, Some(1)));
    // But one in the next.
    let step = leader.append_entries(append(3, (0, 0), &[], 0));
    assert_eq!(leader.take(step), has_it(3));
    assert_eq!((leader.role, leader.leader_id), (Role::Follower, Some(2)));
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
/// What is from earlier terms counts together with something new, and not alone.
#[test]
fn a_leader_needs_an_entry_for_what_is_left_from_others() {
    let mut node = node(3, 3, &[1, 3]);
    assert!(!node.needs_an_entry(), "it follows");
    let step = node.append_entries(append(3, (2, 3), &[], 1));
    node.take(step);
    let step = node.election_timeout();
    node.take(step);
    assert!(!node.needs_an_entry(), "it stands for election");
    let step = node.vote_reply(2, &vote(4, true));
    node.take(step);
    assert!(node.needs_an_entry());
    // Everybody has the entry 2, and it still does not count.
    for other in [2, 3] {
        let step = node.append_reply(other, &has_it(4), 2, 0);
        node.take(step);
    }
    assert_eq!(node.commit_index, 1);
    assert!(node.needs_an_entry());

    let step = node.propose(Vec::new()).expect("it leads");
    node.take(step);
    assert!(!node.needs_an_entry(), "one is enough");
    let step = node.append_reply(2, &has_it(4), 2, 1);
    node.take(step);
    assert_eq!(node.commit_index, 3);
    assert!(
        leader(3, 0, &[]).needs_an_entry(),
        "every term begins with one"
    );
}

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

/// Answers can come in another order than they were given.
#[test]
fn an_older_answer_takes_nothing_back() {
    let mut leader = leader(3, 1, &[]);
    for _ in 0..3 {
        let step = leader.propose(b"x".to_vec()).expect("a leader takes it");
        leader.take(step);
    }
    for entries in [3, 1, 0] {
        let step = leader.append_reply(2, &has_it(2), 0, entries);
        leader.take(step);
        assert_eq!(leader.match_index.get(&2), Some(&3));
        assert_eq!(leader.next_index.get(&2), Some(&4));
        assert_eq!(leader.commit_index, 3);
    }
}

/// Only a leader takes a change, sends something and counts who has it.
#[test]
fn nobody_else_does_what_a_leader_does() {
    let mut node = node(3, 1, &[1]);
    for role in [Role::Follower, Role::Candidate] {
        assert_eq!(node.role, role);
        let before = format!("{node:?}");
        assert!(node.propose(b"x".to_vec()).is_none());
        assert!(node.appends(usize::MAX).is_empty());
        let step = node.append_reply(2, &has_it(node.persistent.current_term), 0, 1);
        node.take(step);
        assert_eq!(format!("{node:?}"), before);
        let step = node.election_timeout();
        node.take(step);
    }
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
    // So does somebody who only wants to lead.
    let step = leader.election_timeout();
    leader.take(step);
    assert_eq!(leader.role, Role::Candidate);
    let step = leader.vote_reply(2, &vote(9, false));
    let write = step.write.as_ref().expect("the term is written");
    assert_eq!((write.current_term, write.voted_for), (9, None));
    leader.take(step);
    assert_eq!((leader.role, leader.leader_id), (Role::Follower, None));
}

// ── What a leader sends ──────────────────────────────────────────────────────

#[test]
fn a_message_has_so_many_bytes_or_one_entry() {
    // Each command has two bytes.
    let mut leader = leader(3, 1, &[1; 5]);
    let step = leader.append_reply(2, &tries_again_at(1, 2), 5, 0);
    leader.take(step);
    for (most, sent) in [
        (0, 1),
        (1, 1),
        (2, 1),
        (3, 1),
        (4, 2),
        (9, 4),
        (usize::MAX, 5),
    ] {
        let appends = leader.appends(most);
        let [(2, first), (3, second)] = &appends[..] else {
            panic!("one for each of the others: {appends:?}");
        };
        assert_eq!((first.prev_log_index, first.prev_log_term), (0, 0));
        assert_eq!(first.entries, log(&vec![1; sent]), "{most}");
        // The other one is not known to lack anything.
        assert_eq!((second.prev_log_index, second.prev_log_term), (5, 1));
        assert!(second.entries.is_empty());
    }
    assert!(node(3, 1, &[1]).appends(9).is_empty());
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

#[test]
fn a_state_that_cannot_be_is_known() {
    let sound = |current_term, log| {
        let voted_for = None;
        let state = PersistentState {
            current_term,
            voted_for,
            log,
        };
        state.is_sound()
    };
    assert!(sound(0, vec![]));
    assert!(sound(3, log(&[1, 1, 3])));
    assert!(!sound(2, log(&[1, 1, 3])), "a term that is not yet");
    assert!(!sound(3, log(&[1, 2, 1])), "an earlier term behind");
    assert!(!sound(3, entries(1, &[1])), "the first one is missing");
    let mut gap = log(&[1, 1, 1]);
    gap.remove(1);
    assert!(!sound(3, gap), "a gap");
}

// ── Whatever comes ───────────────────────────────────────────────────────────

/// Messages that make sense and messages that do not, in any order. Whatever they
/// are, the node stays one that can be, and keeps its word.
#[test]
fn a_node_keeps_its_word_whatever_comes() {
    for number in 0..5_000 {
        let mut draw = Draw::new(number);
        let mut node = node(3, 0, &[]);
        for step in 0..60 {
            let before = node.clone();
            let what = whatever(&mut draw, &mut node);
            let told = format!("messages {number}, {step}: {what}\n{before:?}\n{node:?}");
            assert!(node.persistent.is_sound(), "no state of a node: {told}");
            let (was, is) = (&before.persistent, &node.persistent);
            assert!(was.current_term <= is.current_term, "{told}");
            let same_term = was.current_term == is.current_term;
            let kept_its_vote = was.voted_for.is_none() || was.voted_for == is.voted_for;
            assert!(!same_term || kept_its_vote, "a second vote: {told}");
            assert!(before.commit_index <= node.commit_index, "{told}");
            let kept = before.commit_index as usize;
            assert_eq!(is.log[..kept], was.log[..kept], "{told}");
            assert!(node.commit_index <= is.last_log_index(), "{told}");
        }
    }
}

fn whatever(draw: &mut Draw, node: &mut Node) -> String {
    let small = |draw: &mut Draw| draw.below(6) as u64;
    match draw.below(8) {
        0 => {
            let args = asks(
                draw.one_of(&[2, 3]),
                small(draw),
                (small(draw), small(draw)),
            );
            let step = node.request_vote(&args);
            format!("{args:?}: {:?}", node.take(step))
        }
        1 | 2 => {
            let term = small(draw);
            let prev = (small(draw), small(draw));
            let new: Vec<Term> = (0..draw.below(3)).map(|_| small(draw)).collect();
            let mut args = append(term, prev, &new, small(draw));
            if draw.is(100) {
                args.entries.reverse();
            }
            let told = format!("{args:?}");
            let last = args.entries.last().map(|entry| (entry.index, entry.term));
            let step = node.append_entries(args);
            let log = node.persistent.log.clone();
            let reply = node.take(step);
            match reply.success {
                true => {
                    let (index, term) = last.unwrap_or(prev);
                    assert!(node.persistent.has(index, term), "{told}: {reply:?}");
                }
                false => assert_eq!(node.persistent.log, log, "{told}: {reply:?}"),
            }
            format!("{told}: {reply:?}")
        }
        3 => {
            // The log fits more often this way.
            let term = node.persistent.current_term.max(1);
            let prev = draw.below(node.persistent.log.len() + 1) as LogIndex;
            let prev_term = node.persistent.log_at(prev).map_or(0, |entry| entry.term);
            let args = append(term, (prev, prev_term), &[term], small(draw));
            let told = format!("{args:?}");
            let step = node.append_entries(args);
            format!("{told}: {:?}", node.take(step))
        }
        4 => {
            let reply = vote(small(draw), draw.is(700));
            let step = node.vote_reply(draw.one_of(&[2, 3]), &reply);
            node.take(step);
            format!("{reply:?}")
        }
        5 => {
            let (term, hint) = (small(draw), small(draw));
            let reply = draw.one_of(&[true, false]);
            let reply = match reply {
                true => has_it(term),
                false => tries_again_at(hint, term),
            };
            let (from, prev, entries) = (draw.one_of(&[2, 3]), small(draw), draw.below(4));
            let step = node.append_reply(from, &reply, prev, entries);
            node.take(step);
            format!("{reply:?} to {prev} and {entries} entries, from {from}")
        }
        6 => {
            // Not so often that all terms are over.
            if node.persistent.current_term >= 6 || draw.is(700) {
                return "nothing".into();
            }
            let step = node.election_timeout();
            format!("time is up: {:?}", node.take(step))
        }
        _ => match node.propose(vec![0, 0]) {
            Some(step) => format!("a change at {}", node.take(step)),
            None => "nothing".into(),
        },
    }
}
