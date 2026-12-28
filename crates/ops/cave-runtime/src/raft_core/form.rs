// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How the state of Raft and its messages are written: as JSON, the same in
//! `raft/state.bin` and between the nodes. `cave-quorum` knows nothing of it.

use super::{
    AppendEntriesArgs, AppendEntriesReply, LogEntry, LogIndex, NodeId, PersistentState,
    RequestVoteArgs, RequestVoteReply, Term,
};
use anyhow::{Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The state as it is after a write: the entries that stay, and the new ones.
#[derive(Serialize)]
pub struct Saved<'a> {
    pub current_term: Term,
    pub voted_for: Option<NodeId>,
    #[serde(serialize_with = "one_after_the_other")]
    pub log: [&'a [LogEntry]; 2],
}

/// The state in a file, if it can be one.
pub fn read_state(bytes: &[u8]) -> Result<PersistentState> {
    #[derive(Deserialize)]
    struct Saved {
        current_term: Term,
        voted_for: Option<NodeId>,
        #[serde(with = "entries")]
        log: Vec<LogEntry>,
    }
    let Saved {
        current_term,
        voted_for,
        log,
    } = serde_json::from_slice(bytes)?;
    let state = PersistentState {
        current_term,
        voted_for,
        log,
    };
    if !state.is_sound() {
        bail!("its entries or terms are not one after the other");
    }
    Ok(state)
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "RequestVoteArgs")]
pub struct RequestVote {
    term: Term,
    candidate_id: NodeId,
    last_log_index: LogIndex,
    last_log_term: Term,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "RequestVoteReply")]
pub struct Vote {
    term: Term,
    vote_granted: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AppendEntriesArgs")]
pub struct AppendEntries {
    term: Term,
    leader_id: NodeId,
    prev_log_index: LogIndex,
    prev_log_term: Term,
    #[serde(with = "entries")]
    entries: Vec<LogEntry>,
    leader_commit: LogIndex,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AppendEntriesReply")]
pub struct Appended {
    term: Term,
    success: bool,
    conflict_index: LogIndex,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "LogEntry")]
struct Entry {
    term: Term,
    index: LogIndex,
    command: Vec<u8>,
}

struct Borrowed<'a>(&'a LogEntry);

impl Serialize for Borrowed<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Entry::serialize(self.0, serializer)
    }
}

fn one_after_the_other<S: Serializer>(
    parts: &[&[LogEntry]; 2],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(parts.iter().copied().flatten().map(Borrowed))
}

mod entries {
    use super::*;

    #[derive(Deserialize)]
    struct Owned(#[serde(with = "Entry")] LogEntry);

    pub fn serialize<S: Serializer>(entries: &[LogEntry], to: S) -> Result<S::Ok, S::Error> {
        to.collect_seq(entries.iter().map(Borrowed))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<LogEntry>, D::Error> {
        let entries = Vec::<Owned>::deserialize(from)?;
        Ok(entries.into_iter().map(|Owned(entry)| entry).collect())
    }
}
