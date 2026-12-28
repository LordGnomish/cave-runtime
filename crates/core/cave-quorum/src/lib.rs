// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a node of a cluster with several control-plane nodes decides: for whom
//! it votes, whether it leads, what is in its log, and up to which entry a
//! change counts as kept.
//!
//! The rules are those of Raft: Ongaro and Ousterhout, "In Search of an
//! Understandable Consensus Algorithm" (2014), whose Figure 2 has all of them on
//! one page, and Ongaro's thesis, "Consensus: Bridging Theory and Practice".
//!
//! There is no clock here, no file, no socket, no lock and no random number.
//! Whoever has these gives a message to [`Node`], or says that its time is up,
//! and gets a [`Step`]:
//!
//! 1. What the step has in [`Step::write`] goes to the disk.
//! 2. [`Node::take`] makes the node the one that it is after the step, and gives
//!    out the answer or the messages.
//! 3. They are sent.
//!
//! What a node says to the others is on its disk before it says so. Members come
//! and go only with a new start of all nodes, and the log has everything from
//! its first entry on: chapters 4 and 5 of the thesis are not in here.

#![forbid(unsafe_code)]

mod messages;
mod node;
mod state;

pub use messages::{AppendEntriesArgs, AppendEntriesReply, RequestVoteArgs, RequestVoteReply};
pub use node::{Indexes, Node, Role, Step, candidate_log_at_least_as_up_to_date};
pub use state::{LogEntry, PersistentState, Write};

/// The number of a node. Each node of a cluster has another one.
pub type NodeId = u64;
/// A term of Raft. At most one node leads in each of them.
pub type Term = u64;
/// The place of an entry in the log. The first entry has 1; 0 is the place in
/// front of it.
pub type LogIndex = u64;
