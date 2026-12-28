// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a node has on its disk, and how that changes.

use crate::{LogIndex, NodeId, Term};

/// A change that the nodes agree on, at its place in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// The term of the leader that has put it there.
    pub term: Term,
    pub index: LogIndex,
    /// What is changed. Nobody looks at it here.
    pub command: Vec<u8>,
}

/// What a node has on its disk ("persistent state" in Figure 2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersistentState {
    /// The last term that the node has heard of.
    pub current_term: Term,
    /// Who has its vote in this term.
    pub voted_for: Option<NodeId>,
    /// All entries from the first one on: `log[i]` has the index `i + 1`.
    pub log: Vec<LogEntry>,
}

/// What has to be on the disk before anything of a step counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub current_term: Term,
    pub voted_for: Option<NodeId>,
    /// Up to this entry the log stays as it is. What is behind it goes.
    pub keep: LogIndex,
    /// They come behind that.
    pub entries: Vec<LogEntry>,
}

impl PersistentState {
    /// The index of the last entry, or 0 if there is none.
    pub fn last_log_index(&self) -> LogIndex {
        self.log.last().map_or(0, |entry| entry.index)
    }

    /// The term of the last entry, or 0 if there is none.
    pub fn last_log_term(&self) -> Term {
        self.log.last().map_or(0, |entry| entry.term)
    }

    /// The entry with this index, if the log has it. It has none with 0.
    pub fn log_at(&self, index: LogIndex) -> Option<&LogEntry> {
        let place = usize::try_from(index.checked_sub(1)?).ok()?;
        self.log.get(place)
    }

    /// Yes if and only if the log has an entry with this index and term. Two logs
    /// of a cluster that say yes to the same are the same up to there. The place in
    /// front of the first entry, 0 from term 0, is in every log.
    pub fn has(&self, index: LogIndex, term: Term) -> bool {
        if index == 0 {
            return term == 0;
        }
        match self.log_at(index) {
            Some(entry) => entry.term == term,
            None => false,
        }
    }

    /// Yes if and only if this can be the state of a node: the entries have the
    /// indexes 1, 2, 3 and so on, no term is lower than the one in front of it, and
    /// none is later than the current one.
    pub fn is_sound(&self) -> bool {
        follow_each_other(&self.log, 0, 0) && self.last_log_term() <= self.current_term
    }

    /// The state is afterwards what the disk has when `write` is on it: the term
    /// and the vote are those of `write`, and the log is its first `keep` entries
    /// with the new ones behind them.
    pub fn change(&mut self, write: Write) {
        self.current_term = write.current_term;
        self.voted_for = write.voted_for;
        self.log.truncate(write.keep as usize);
        self.log.extend(write.entries);
    }
}

/// Yes if and only if the entries can stand behind one with the index `index` and
/// the term `term`: each index is the next one, and no term is lower than the one
/// in front of it.
pub(crate) fn follow_each_other(entries: &[LogEntry], index: LogIndex, term: Term) -> bool {
    let (mut index, mut term) = (index, term);
    for entry in entries {
        if index.checked_add(1) != Some(entry.index) || entry.term < term {
            return false;
        }
        (index, term) = (entry.index, entry.term);
    }
    true
}
