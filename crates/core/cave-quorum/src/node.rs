// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The rules. The numbers in brackets are sections of the paper of 2014.

use crate::state::follow_each_other;
use crate::{
    AppendEntriesArgs, AppendEntriesReply, LogEntry, LogIndex, NodeId, PersistentState,
    RequestVoteArgs, RequestVoteReply, Term, Write,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Follower,
    Candidate,
    Leader,
}

/// An index for some of the nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Indexes(Vec<(NodeId, LogIndex)>);

impl Indexes {
    /// The index that `node` has here, if it has one.
    pub fn get(&self, node: &NodeId) -> Option<&LogIndex> {
        for (id, index) in &self.0 {
            if id == node {
                return Some(index);
            }
        }
        None
    }

    /// From now on `node` has `index`, and the others have what they had. Returns
    /// what `node` had before.
    pub fn insert(&mut self, node: NodeId, index: LogIndex) -> Option<LogIndex> {
        for (id, there) in &mut self.0 {
            if *id == node {
                return Some(std::mem::replace(there, index));
            }
        }
        self.0.push((node, index));
        None
    }
}

/// A node of a cluster, with everything that it knows.
#[derive(Debug, Clone)]
pub struct Node {
    pub local_id: NodeId,
    /// All nodes of the cluster, this one included.
    pub members: Vec<NodeId>,
    /// What is on its disk.
    pub persistent: PersistentState,

    // The rest is gone when the node stops.
    pub role: Role,
    /// Who leads in the current term, if the node has heard of one.
    pub leader_id: Option<NodeId>,
    /// Up to this entry everything counts as kept.
    pub commit_index: LogIndex,
    /// Up to this entry everything was given out to be carried out.
    pub last_applied: LogIndex,
    /// Who has voted for this node in the current term.
    pub votes_received: Vec<NodeId>,
    /// For a leader: which entry each of the others gets next.
    pub next_index: Indexes,
    /// For a leader: up to which entry each of the others has the same log.
    pub match_index: Indexes,
}

/// What a node does next. Nothing of it counts before `write` is on the disk, and
/// then [`Node::take`] gives the answer.
#[derive(Debug, Clone)]
#[must_use = "nothing of a step counts before the node takes it"]
pub struct Step<A> {
    /// What goes to the disk first. With `None` it has everything already.
    pub write: Option<Write>,
    /// Whether the time after which the node stands for election begins anew.
    pub waits_anew: bool,
    answer: A,
    next: Next,
}

/// What a node is after a step, apart from what is on its disk.
#[derive(Debug, Clone)]
struct Next {
    role: Role,
    leader_id: Option<NodeId>,
    commit_index: LogIndex,
    votes_received: Vec<NodeId>,
    next_index: Indexes,
    match_index: Indexes,
}

impl<A> Step<A> {
    fn follows(&mut self, leader: Option<NodeId>) {
        self.waits_anew = true;
        self.next.role = Role::Follower;
        self.next.leader_id = leader;
        self.next.votes_received.clear();
    }
}

impl Node {
    /// A node that has just started. It follows, and has not heard of anybody.
    /// `applied` is the last entry that was carried out before, with its index and
    /// its term: if the log has it, everything up to there counts as kept and is
    /// not given out again. If not, it is not about this log, and nothing counts as
    /// kept yet.
    pub fn new(
        local_id: NodeId,
        members: Vec<NodeId>,
        persistent: PersistentState,
        applied: (LogIndex, Term),
    ) -> Self {
        let is_there = persistent.has(applied.0, applied.1);
        let applied = if is_there { applied.0 } else { 0 };
        Self {
            local_id,
            members,
            persistent,
            role: Role::Follower,
            leader_id: None,
            commit_index: applied,
            last_applied: applied,
            votes_received: Vec::new(),
            next_index: Indexes::default(),
            match_index: Indexes::default(),
        }
    }

    /// The node is from now on what it is after `step`, which it has given itself
    /// and nothing has happened since; the answer goes out. Whoever calls this has
    /// written [`Step::write`] to the disk before. If that did not work, the step is
    /// not taken: it is as if the message had never come.
    pub fn take<A>(&mut self, step: Step<A>) -> A {
        if let Some(write) = step.write {
            self.persistent.change(write);
        }
        self.role = step.next.role;
        self.leader_id = step.next.leader_id;
        self.commit_index = step.next.commit_index;
        self.votes_received = step.next.votes_received;
        self.next_index = step.next.next_index;
        self.match_index = step.next.match_index;
        step.answer
    }

    // ── Messages ─────────────────────────────────────────────────────────────

    /// Somebody asks for a vote. It is granted if and only if the term of the
    /// candidate is not over, nobody else has the vote of this node in it, and the
    /// log of the candidate is at least as new as the one of this node (5.2,
    /// 5.4.1). So a node votes for one candidate in a term at most.
    pub fn request_vote(&self, args: &RequestVoteArgs) -> Step<RequestVoteReply> {
        let mut step = self.stays(RequestVoteReply {
            term: self.persistent.current_term,
            vote_granted: false,
        });
        if args.term < self.persistent.current_term {
            return step;
        }
        if args.term > self.persistent.current_term {
            step.follows(None);
        }
        let mut voted_for = self.vote_in(args.term);
        let is_free = voted_for.is_none() || voted_for == Some(args.candidate_id);
        let is_new = candidate_log_at_least_as_up_to_date(
            args.last_log_term,
            args.last_log_index,
            self.persistent.last_log_term(),
            self.persistent.last_log_index(),
        );
        if is_free && is_new {
            voted_for = Some(args.candidate_id);
            step.waits_anew = true;
            step.answer.vote_granted = true;
        }
        step.answer.term = args.term;
        step.write = self.writes(args.term, voted_for);
        step
    }

    /// A leader says that it is there, and what comes into the log. That is a
    /// success if and only if the term of the leader is not over and the log has the
    /// entry in front of the new ones (5.3). Then the log is the same as that of the
    /// leader up to the last new entry, and up to there at most counts as kept what
    /// does so for the leader. Nothing that counts as kept goes or changes. A message
    /// that does not fit together, or that asks for that, changes nothing.
    pub fn append_entries(&self, args: AppendEntriesArgs) -> Step<AppendEntriesReply> {
        let current_term = self.persistent.current_term;
        let refused = |term| AppendEntriesReply {
            term,
            success: false,
            conflict_index: 0,
        };
        let mut step = self.stays(refused(current_term));
        let is_led_by_this_one = self.role == Role::Leader && args.term == current_term;
        if args.term < current_term || is_led_by_this_one || !fits_together(&args) {
            return step;
        }
        let voted_for = self.vote_in(args.term);
        step.follows(Some(args.leader_id));
        step.write = self.writes(args.term, voted_for);
        step.answer = refused(args.term);
        if !self.persistent.has(args.prev_log_index, args.prev_log_term) {
            // Where the leader tries again: at the end of this log, or one entry
            // further in front. With nothing in the log that is its first entry.
            let last = self.persistent.last_log_index();
            step.answer.conflict_index = last.min(args.prev_log_index - 1).max(1);
            return step;
        }

        let mut entries = args.entries;
        let last_new = args.prev_log_index + entries.len() as LogIndex;
        let mut there = 0;
        while there < entries.len()
            && self
                .persistent
                .has(entries[there].index, entries[there].term)
        {
            there += 1;
        }
        if there < entries.len() {
            let keep = args.prev_log_index + there as LogIndex;
            if keep < self.commit_index {
                return self.stays(refused(current_term));
            }
            step.write = Some(Write {
                current_term: args.term,
                voted_for,
                keep,
                entries: entries.split_off(there),
            });
        }
        let is_kept = args.leader_commit.min(last_new);
        step.next.commit_index = self.commit_index.max(is_kept);
        step.answer.success = true;
        step
    }

    /// `from` answers whether it votes for this node. The node leads from here on if
    /// and only if it stands for election in the term of the answer, and has the
    /// votes of more than half of the members with this one (5.2). An answer from a
    /// later term makes it follow in that term, and one from an earlier term changes
    /// nothing.
    pub fn vote_reply(&self, from: NodeId, reply: &RequestVoteReply) -> Step<()> {
        let mut step = self.stays(());
        if reply.term > self.persistent.current_term {
            step.follows(None);
            step.write = self.writes(reply.term, None);
            return step;
        }
        let is_asked = self.role == Role::Candidate && reply.term == self.persistent.current_term;
        let is_new = self.members.contains(&from) && !self.votes_received.contains(&from);
        if is_asked && reply.vote_granted && is_new {
            step.next.votes_received.push(from);
            self.leads_with_more_than_half(&mut step.next);
        }
        step
    }

    /// `from` answers to an append with `entries` entries behind the one with the
    /// index `prev`. That counts only in the term that the answer is from, and for
    /// the leader of it: in another one the log of `from` can have changed. With
    /// success `from` has the log of the leader up to there. From here on an entry
    /// counts as kept, and all in front of it, if and only if it did so before, or
    /// is from the current term and more than half of the members have it (5.3,
    /// 5.4.2).
    pub fn append_reply(
        &self,
        from: NodeId,
        reply: &AppendEntriesReply,
        prev: LogIndex,
        entries: usize,
    ) -> Step<()> {
        let mut step = self.stays(());
        if reply.term > self.persistent.current_term {
            step.follows(None);
            step.write = self.writes(reply.term, None);
            return step;
        }
        let is_other = from != self.local_id && self.members.contains(&from);
        if self.role != Role::Leader || reply.term < self.persistent.current_term || !is_other {
            return step;
        }
        let known = self.match_index.get(&from).copied().unwrap_or(0);
        if reply.success {
            let has = prev.saturating_add(entries as LogIndex);
            if has > known && has <= self.persistent.last_log_index() {
                step.next.match_index.insert(from, has);
                step.next.next_index.insert(from, has + 1);
                step.next.commit_index = self.kept_by_more_than_half(&step.next.match_index);
            }
        } else {
            let before = self.next_index.get(&from).copied().unwrap_or(1);
            let mut back = before.saturating_sub(1);
            if reply.conflict_index > 0 {
                back = back.min(reply.conflict_index);
            }
            step.next.next_index.insert(from, back.max(known + 1));
        }
        step
    }

    // ── Time ─────────────────────────────────────────────────────────────────

    /// The node has heard no leader for as long as it waits. It stands for election
    /// in the next term, has its own vote there and nobody else's, and asks the
    /// others for theirs (5.2). A leader goes on.
    pub fn election_timeout(&self) -> Step<Vec<(NodeId, RequestVoteArgs)>> {
        let mut step = self.stays(Vec::new());
        if self.role == Role::Leader {
            return step;
        }
        // Behind the last number there is no term.
        let Some(term) = self.persistent.current_term.checked_add(1) else {
            return step;
        };
        step.waits_anew = true;
        step.next.role = Role::Candidate;
        step.next.leader_id = None;
        step.next.votes_received = vec![self.local_id];
        step.write = self.writes(term, Some(self.local_id));
        for other in &self.members {
            if *other != self.local_id {
                let args = RequestVoteArgs {
                    term,
                    candidate_id: self.local_id,
                    last_log_index: self.persistent.last_log_index(),
                    last_log_term: self.persistent.last_log_term(),
                };
                step.answer.push((*other, args));
            }
        }
        self.leads_with_more_than_half(&mut step.next);
        step
    }

    /// What a leader sends to each of the others, whenever it wants to: the entries
    /// behind what the other one is known to have, as many as have `most` bytes
    /// together but always one if there is one, and up to where everything counts
    /// as kept (5.3). Nobody else sends anything.
    pub fn appends(&self, most: usize) -> Vec<(NodeId, AppendEntriesArgs)> {
        let mut appends = Vec::new();
        if self.role != Role::Leader {
            return appends;
        }
        let log = &self.persistent.log;
        for other in &self.members {
            if *other == self.local_id {
                continue;
            }
            let next = self.next_index.get(other).copied().unwrap_or(1);
            let prev = next.saturating_sub(1).min(log.len() as LogIndex);
            let begin = prev as usize;
            let (mut end, mut bytes) = (begin, 0_usize);
            while end < log.len() {
                bytes = bytes.saturating_add(log[end].command.len());
                if bytes > most && end > begin {
                    break;
                }
                end += 1;
            }
            let args = AppendEntriesArgs {
                term: self.persistent.current_term,
                leader_id: self.local_id,
                prev_log_index: prev,
                prev_log_term: self.persistent.log_at(prev).map_or(0, |entry| entry.term),
                entries: log[begin..end].to_vec(),
                leader_commit: self.commit_index,
            };
            appends.push((*other, args));
        }
        appends
    }

    // ── Changes ──────────────────────────────────────────────────────────────

    /// Somebody wants a change. A leader takes `command` as the last entry of its
    /// log, in its term, and the step gives the index of the entry. Nobody else
    /// takes one.
    pub fn propose(&self, command: Vec<u8>) -> Option<Step<LogIndex>> {
        if self.role != Role::Leader {
            return None;
        }
        let last = self.persistent.last_log_index();
        let entry = LogEntry {
            term: self.persistent.current_term,
            index: last + 1,
            command,
        };
        let mut step = self.stays(entry.index);
        if self.is_more_than_half(1) {
            step.next.commit_index = entry.index;
        }
        step.write = Some(Write {
            current_term: self.persistent.current_term,
            voted_for: self.persistent.voted_for,
            keep: last,
            entries: vec![entry],
        });
        Some(step)
    }

    /// Yes if and only if this node leads and has no entry of its own term yet. What
    /// is left from earlier terms counts as kept only together with one (5.4.2), and
    /// somebody can have had an answer for it already. So a leader does not wait for
    /// the next change: it proposes an entry that changes nothing (8).
    pub fn needs_an_entry(&self) -> bool {
        self.role == Role::Leader && self.persistent.last_log_term() < self.persistent.current_term
    }

    /// Gives out every entry that counts as kept, once, in the order of the log, and
    /// none that does not.
    pub fn take_committed_entries(&mut self) -> Vec<LogEntry> {
        let (from, to) = (self.last_applied as usize, self.commit_index as usize);
        let entries = self.persistent.log.get(from..to).unwrap_or_default();
        self.last_applied = self.commit_index;
        entries.to_vec()
    }

    // ── What the rules have in common ────────────────────────────────────────

    /// A step that changes nothing.
    fn stays<A>(&self, answer: A) -> Step<A> {
        Step {
            write: None,
            waits_anew: false,
            answer,
            next: Next {
                role: self.role,
                leader_id: self.leader_id,
                commit_index: self.commit_index,
                votes_received: self.votes_received.clone(),
                next_index: self.next_index.clone(),
                match_index: self.match_index.clone(),
            },
        }
    }

    /// Who has the vote of this node in `term`, which is the current one or a later
    /// one.
    fn vote_in(&self, term: Term) -> Option<NodeId> {
        if term > self.persistent.current_term {
            return None;
        }
        self.persistent.voted_for
    }

    /// The term and the vote, if the disk does not have them already.
    fn writes(&self, current_term: Term, voted_for: Option<NodeId>) -> Option<Write> {
        let disk = &self.persistent;
        if current_term == disk.current_term && voted_for == disk.voted_for {
            return None;
        }
        Some(Write {
            current_term,
            voted_for,
            keep: disk.last_log_index(),
            entries: Vec::new(),
        })
    }

    fn is_more_than_half(&self, nodes: usize) -> bool {
        nodes > self.members.len() / 2
    }

    /// A new leader knows nothing of the logs of the others. It begins behind its
    /// own last entry.
    fn leads_with_more_than_half(&self, next: &mut Next) {
        if !self.is_more_than_half(next.votes_received.len()) {
            return;
        }
        next.role = Role::Leader;
        next.leader_id = Some(self.local_id);
        next.next_index = Indexes::default();
        next.match_index = Indexes::default();
        for other in &self.members {
            if *other != self.local_id {
                let behind = self.persistent.last_log_index() + 1;
                next.next_index.insert(*other, behind);
            }
        }
    }

    /// Up to which entry everything counts as kept if the others have the log of
    /// this leader up to where `match_index` says.
    fn kept_by_more_than_half(&self, match_index: &Indexes) -> LogIndex {
        let mut index = self.persistent.last_log_index();
        while index > self.commit_index {
            // From here on to the front the entries are from earlier terms.
            if !self.persistent.has(index, self.persistent.current_term) {
                break;
            }
            let mut have = 1;
            for (_, matches) in &match_index.0 {
                if *matches >= index {
                    have += 1;
                }
            }
            if self.is_more_than_half(have) {
                return index;
            }
            index -= 1;
        }
        self.commit_index
    }
}

/// Whether a leader can have sent this: the entries stand behind the one that the
/// message names and behind each other, and none is from a later term than the
/// leader. In front of the first entry there is the index 0 with the term 0.
fn fits_together(args: &AppendEntriesArgs) -> bool {
    let last_term = match args.entries.last() {
        Some(entry) => entry.term,
        None => args.prev_log_term,
    };
    let is_behind_something = args.prev_log_index > 0 || args.prev_log_term == 0;
    is_behind_something
        && last_term <= args.term
        && follow_each_other(&args.entries, args.prev_log_index, args.prev_log_term)
}

/// Yes if and only if the log of a candidate is at least as new as another one: its
/// last entry is from a later term, or from the same term and not in front of the
/// last one of the other log (5.4.1).
pub fn candidate_log_at_least_as_up_to_date(
    candidate_last_term: Term,
    candidate_last_index: LogIndex,
    last_term: Term,
    last_index: LogIndex,
) -> bool {
    candidate_last_term > last_term
        || (candidate_last_term == last_term && candidate_last_index >= last_index)
}
