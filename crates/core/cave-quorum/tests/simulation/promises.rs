// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What Raft promises (Figure 3 of the paper), looked at after every step.
//!
//! The words are about all of a run and not only about one moment: what somebody
//! was told stays true when the node that has said it is gone.

use cave_quorum::{LogEntry, LogIndex, Node, NodeId, Role, Term};
use std::collections::BTreeMap;

/// A change, by its number.
pub type Change = u64;

pub fn change_in(entry: &LogEntry) -> Change {
    Change::from_le_bytes(entry.command[..].try_into().expect("a number"))
}

/// An entry without its index.
type Seen = (Term, Change);

/// What a log has at a place, counted from 0.
pub fn seen(log: &[LogEntry], place: usize) -> Option<Seen> {
    log.get(place).map(|entry| (entry.term, change_in(entry)))
}

/// A node, and how often it got a state by hand. Nobody knows then for whom it has
/// voted before, so it counts as another one. That no harm comes of it is what the
/// other promises say.
pub type Voter = (NodeId, u32);

#[derive(Default)]
pub struct Promises {
    /// Who leads in a term, in which of its runs, and the log that it began with.
    leaders: BTreeMap<Term, ((NodeId, u32), Vec<Seen>)>,
    /// Who got the vote of a node in a term.
    votes: BTreeMap<(Term, Voter), NodeId>,
    /// Each entry that was in a log, with the term of the one in front of it.
    entries: BTreeMap<(LogIndex, Term), (Term, Change)>,
    /// What a node has taken as kept, and the term of the first that did.
    kept: Vec<(Seen, Term)>,
}

/// A node, and what was seen of it the last time.
pub struct Looked<'a> {
    pub node: &'a Node,
    /// How often it was started.
    pub run: u32,
    /// The entries behind this one are new.
    pub known: LogIndex,
    /// Up to here it has taken everything as kept already.
    pub kept: LogIndex,
}

impl Promises {
    pub fn leaders(&self) -> usize {
        self.leaders.len()
    }

    pub fn kept(&self) -> &[(Seen, Term)] {
        &self.kept
    }

    /// At most one vote of a node in a term, also after a restart.
    pub fn votes(&mut self, voter: Voter, term: Term, whom: NodeId) -> Result<(), String> {
        let first = *self.votes.entry((term, voter)).or_insert(whom);
        if first != whom {
            return Err(format!(
                "node {} has voted for {first} and for {whom} in term {term}",
                voter.0
            ));
        }
        Ok(())
    }

    /// Looks at a node after a step of it.
    pub fn look(&mut self, looked: &Looked) -> Result<(), String> {
        let Looked { node, run, .. } = *looked;
        let (id, term, log) = (
            node.local_id,
            node.persistent.current_term,
            &node.persistent.log,
        );
        self.same_up_to_there(id, log, looked.known)?;

        if node.commit_index < looked.kept {
            return Err(format!(
                "node {id} took {} entries as kept, and {} now",
                looked.kept, node.commit_index
            ));
        }
        for place in looked.kept as usize..node.commit_index as usize {
            let Some(entry) = seen(log, place) else {
                return Err(format!("node {id} takes more as kept than it has"));
            };
            self.is_kept(id, term, place, entry)?;
        }
        if node.role == Role::Leader {
            self.leads(id, run, term, log)?;
        }
        Ok(())
    }

    /// Two logs that have an entry with the same index and term are the same up to
    /// there: such an entry is always the same one, behind the same one.
    fn same_up_to_there(
        &mut self,
        id: NodeId,
        log: &[LogEntry],
        known: LogIndex,
    ) -> Result<(), String> {
        for place in known as usize..log.len() {
            let entry = &log[place];
            let index = place as LogIndex + 1;
            if entry.index != index {
                return Err(format!(
                    "node {id} has the entry {} at the place {index}",
                    entry.index
                ));
            }
            let before = if place == 0 { 0 } else { log[place - 1].term };
            let is = (before, change_in(entry));
            let first = *self.entries.entry((index, entry.term)).or_insert(is);
            if first != is {
                return Err(format!(
                    "there are two entries {index} from term {}: {first:?} and {is:?} at node {id}",
                    entry.term
                ));
            }
        }
        Ok(())
    }

    /// What one node takes as kept is never another entry on any node, and is in
    /// the log of every later leader.
    fn is_kept(&mut self, id: NodeId, term: Term, place: usize, entry: Seen) -> Result<(), String> {
        match self.kept.get(place) {
            Some((first, _)) if *first == entry => return Ok(()),
            Some((first, _)) => {
                return Err(format!(
                    "node {id} takes {entry:?} as kept at {}, where {first:?} was",
                    place + 1
                ));
            }
            None => self.kept.push((entry, term)),
        }
        for (later, ((leader, _), log)) in self.leaders.range(term + 1..) {
            if log.get(place) != Some(&entry) {
                return Err(format!(
                    "node {id} takes {entry:?} as kept at {} in term {term}, and node {leader} \
                     led in term {later} without it",
                    place + 1
                ));
            }
        }
        Ok(())
    }

    /// At most one leader in a term, with everything that was kept before.
    fn leads(&mut self, id: NodeId, run: u32, term: Term, log: &[LogEntry]) -> Result<(), String> {
        if let Some((first, _)) = self.leaders.get(&term) {
            if *first != (id, run) {
                return Err(format!("nodes {} and {id} lead in term {term}", first.0));
            }
            return Ok(());
        }
        for (place, (entry, in_term)) in self.kept.iter().enumerate() {
            if *in_term < term && seen(log, place) != Some(*entry) {
                return Err(format!(
                    "node {id} leads in term {term} without {entry:?}, which was kept at {} in \
                     term {in_term}",
                    place + 1
                ));
            }
        }
        let log = (0..log.len()).filter_map(|place| seen(log, place));
        self.leaders.insert(term, ((id, run), log.collect()));
        Ok(())
    }
}
