// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the nodes say to each other: the two requests of Figure 2 and their
//! answers.

use crate::{LogEntry, LogIndex, NodeId, Term};

/// Somebody stands for election and asks for a vote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestVoteArgs {
    pub term: Term,
    pub candidate_id: NodeId,
    /// The last entry in the log of the candidate.
    pub last_log_index: LogIndex,
    pub last_log_term: Term,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestVoteReply {
    /// The term of the node that answers.
    pub term: Term,
    pub vote_granted: bool,
}

/// The leader says that it is there, and what comes into the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendEntriesArgs {
    pub term: Term,
    pub leader_id: NodeId,
    /// The entry in front of the new ones.
    pub prev_log_index: LogIndex,
    pub prev_log_term: Term,
    /// Nothing is in it when the leader only says that it is there.
    pub entries: Vec<LogEntry>,
    /// Up to here the entries of the leader count as kept.
    pub leader_commit: LogIndex,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendEntriesReply {
    /// The term of the node that answers.
    pub term: Term,
    pub success: bool,
    /// Without success, the entry from which on the leader tries again. With 0
    /// it goes back by one.
    pub conflict_index: LogIndex,
}
