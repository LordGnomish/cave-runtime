// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A node of Raft, with its file, its clock and its numbers.
//!
//! What a node decides is in `cave-quorum`, which has none of these. This module
//! gives it the messages and says when time is up, writes what a step has to have
//! on the disk before its answer goes, and says what has become of the node.
//!
//! Not there: a round of questions before an election (9.6 in Ongaro's thesis),
//! members that come and go while the cluster runs (4), a log that is cut off at
//! a snapshot (5), and reads that all nodes agree on (6.4).

use crate::raft_command::RaftCommand;
use anyhow::{Context, Result};
use cave_quorum::{Node, Step, Write};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write as _};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::{info, warn};

pub use cave_quorum::{
    AppendEntriesArgs, AppendEntriesReply, LogEntry, LogIndex, NodeId, PersistentState,
    RequestVoteArgs, RequestVoteReply, Role, Term,
};

pub mod form;
#[cfg(test)]
mod shell_tests;

/// How many bytes of changes a leader sends to another node at once. As JSON they
/// have about four times as many. One change is sent whatever its size.
const AT_ONCE: usize = 256 * 1024;

/// A message for another node.
#[derive(Debug, Clone)]
pub struct Outbound {
    pub to: NodeId,
    pub msg: OutboundMessage,
}

#[derive(Debug, Clone)]
pub enum OutboundMessage {
    RequestVote(RequestVoteArgs),
    AppendEntries(AppendEntriesArgs),
}

/// What has to be known of a message when its answer comes.
#[derive(Debug, Clone, Copy)]
pub enum OutboundCtx {
    Vote,
    Append {
        prev_log_index: LogIndex,
        entries_len: usize,
    },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProposeError {
    #[error("local node is not leader (current role: {0:?}, leader: {1:?})")]
    NotLeader(Role, Option<NodeId>),
}

pub struct RaftCore {
    node: Node,
    pub state_path: PathBuf,

    /// When the node stands for election, if it hears of no leader until then.
    election_deadline: Instant,
    /// The time until then is drawn anew each time, between these two.
    timeout_range_ms: (u64, u64),
    /// The next number that is drawn comes from this one.
    rng_state: u64,
    /// A leader says so often that it is there. That has to be much less than what
    /// the others wait.
    heartbeat_interval: Duration,
    next_heartbeat_deadline: Instant,
    /// Before that a new leader does not try again to write its first entry.
    next_first_entry: Instant,

    /// What has become of this node.
    pub numbers: crate::metrics::raft::Raft,
}

/// What the node knows can be read. It changes by the functions of [`RaftCore`]
/// alone.
impl Deref for RaftCore {
    type Target = Node;

    fn deref(&self) -> &Node {
        &self.node
    }
}

#[cfg(test)]
impl std::ops::DerefMut for RaftCore {
    fn deref_mut(&mut self) -> &mut Node {
        &mut self.node
    }
}

/// Puts a file with `bytes` in the place of `file`, and returns when it is there
/// after a power cut, too. `sync` waits until the disk has a file, or the names in a
/// folder.
fn replace(file: &Path, bytes: &[u8], sync: impl Fn(&File) -> io::Result<()>) -> io::Result<()> {
    // Not every file system can sync a folder.
    let sync_folder = |folder: &Path| match sync(&File::open(folder)?) {
        Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => Ok(()),
        synced => synced,
    };
    let folder = file.parent().unwrap_or(Path::new("."));
    if !folder.exists() {
        fs::create_dir_all(folder)?;
        sync_folder(folder.parent().unwrap_or(Path::new(".")))?;
    }
    let draft = file.with_extension("bin.tmp");
    let mut opened = File::create(&draft)?;
    opened.write_all(bytes)?;
    sync(&opened)?;
    fs::rename(&draft, file)?;
    sync_folder(folder)
}

/// Why there is no start with a state that nobody can read, and what the operator
/// can do.
fn unreadable(state: &Path) -> String {
    format!(
        "cannot read the state of Raft {}. It says what this node has promised to the others: \
         without it the node could vote twice, or lose a change that was answered. Leave the file \
         where it is, and give the node the state of the one that leads, as section 4.13 of \
         docs/runbook/04-kubernetes-infrastructure.md says",
        state.display()
    )
}

impl RaftCore {
    /// The node with what is in `<data_dir>/raft/state.bin`, or a new one if there
    /// is no such file. One that cannot be read is an error, and stays as it is.
    ///
    /// `applied` is the last entry whose change the stores have, with its index and
    /// its term. The entries behind it are given out, or all if the log does not
    /// have that one: then it is another log.
    pub fn load(
        local_id: NodeId,
        members: Vec<NodeId>,
        data_dir: &Path,
        applied: (LogIndex, Term),
        now: Instant,
    ) -> Result<Self> {
        let state_path = data_dir.join("raft").join("state.bin");
        let persistent = match fs::read(&state_path) {
            Ok(bytes) => {
                let state = form::read_state(&bytes);
                let state = state.with_context(|| unreadable(&state_path))?;
                info!(
                    path = %state_path.display(),
                    term = state.current_term,
                    log_len = state.log.len(),
                    "raft persistent state restored"
                );
                state
            }
            Err(e) if e.kind() == ErrorKind::NotFound => PersistentState::default(),
            Err(e) => return Err(e).with_context(|| unreadable(&state_path)),
        };
        let mut core = Self {
            node: Node::new(local_id, members, persistent, applied),
            state_path,
            election_deadline: now,
            timeout_range_ms: (150, 300),
            rng_state: derive_rng_seed(local_id),
            heartbeat_interval: Duration::from_millis(50),
            next_heartbeat_deadline: now,
            next_first_entry: now,
            numbers: Default::default(),
        };
        core.reset_election_deadline(now);
        core.numbers.note(&core);
        Ok(core)
    }

    // ── The file ─────────────────────────────────────────────────────────────

    /// Writes what `write` changes, and returns when it is on the disk.
    fn save(&self, write: &Write) -> Result<()> {
        let stays = &self.persistent.log[..write.keep as usize];
        let saved = form::Saved {
            current_term: write.current_term,
            voted_for: write.voted_for,
            log: [stays, &write.entries],
        };
        let bytes = serde_json::to_vec(&saved).context("encode raft PersistentState")?;
        replace(&self.state_path, &bytes, File::sync_all)
            .with_context(|| format!("write {}", self.state_path.display()))
    }

    /// Does what a step says, and gives its answer when everything that it stands
    /// on is on the disk. If the disk does not take it nothing has changed, and it is
    /// as if the message had never come.
    fn take<A>(&mut self, step: Step<A>, now: Instant) -> Result<A> {
        if let Some(write) = &step.write {
            self.save(write)?;
        }
        let (role, waits_anew) = (self.role, step.waits_anew);
        let answer = self.node.take(step);
        if waits_anew {
            self.reset_election_deadline(now);
        }
        if self.role == Role::Leader && role != Role::Leader {
            // The others hear of it at once.
            self.next_heartbeat_deadline = now;
            self.numbers.note(self);
            info!(node = self.local_id, term = self.current_term(), "→ Leader");
        }
        Ok(answer)
    }

    // ── What the node knows ──────────────────────────────────────────────────

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn current_term(&self) -> Term {
        self.persistent.current_term
    }

    pub fn leader(&self) -> Option<NodeId> {
        self.leader_id
    }

    pub fn commit_index(&self) -> LogIndex {
        self.commit_index
    }

    pub fn last_applied(&self) -> LogIndex {
        self.last_applied
    }

    pub fn log_len(&self) -> usize {
        self.persistent.log.len()
    }

    // ── Messages ─────────────────────────────────────────────────────────────

    /// The answer to somebody who asks for a vote.
    pub fn handle_request_vote(
        &mut self,
        args: RequestVoteArgs,
        now: Instant,
    ) -> Result<RequestVoteReply> {
        let step = self.request_vote(&args);
        self.take(step, now)
    }

    /// The answer to a leader.
    pub fn handle_append_entries(
        &mut self,
        args: AppendEntriesArgs,
        now: Instant,
    ) -> Result<AppendEntriesReply> {
        let step = self.append_entries(args);
        let reply = self.take(step, now);
        self.numbers.note(self);
        reply
    }

    /// `from` has answered [`OutboundMessage::RequestVote`].
    pub fn handle_request_vote_reply(
        &mut self,
        from: NodeId,
        reply: RequestVoteReply,
        now: Instant,
    ) -> Result<()> {
        let step = self.vote_reply(from, &reply);
        self.take(step, now)
    }

    /// `from` has answered [`OutboundMessage::AppendEntries`], in which there were
    /// so many entries behind the one with the index `sent_prev_index`.
    pub fn handle_append_entries_reply(
        &mut self,
        from: NodeId,
        reply: AppendEntriesReply,
        sent_prev_index: LogIndex,
        sent_entries_len: usize,
        now: Instant,
    ) -> Result<()> {
        let step = self.append_reply(from, &reply, sent_prev_index, sent_entries_len);
        self.take(step, now)
    }

    // ── Changes ──────────────────────────────────────────────────────────────

    /// The leader takes `command` into its log. Returns the index of the entry,
    /// which counts as kept only later.
    pub fn propose(&mut self, command: Vec<u8>) -> Result<LogIndex, ProposeError> {
        let refused = ProposeError::NotLeader(self.role, self.leader_id);
        let Some(step) = self.node.propose(command) else {
            return Err(refused);
        };
        // What the disk does not have is not in the log either.
        if let Some(Err(e)) = step.write.as_ref().map(|write| self.save(write)) {
            warn!(error = %e, "propose: persistent save failed, rolling back");
            return Err(refused);
        }
        Ok(self.node.take(step))
    }

    /// A new leader takes an entry that changes nothing, because what is left from
    /// earlier terms counts as kept only together with one of its own. The host asks
    /// for this before every [`RaftCore::tick`]. If the disk does not take the entry,
    /// the next try is a second later.
    pub fn begin_term(&mut self, now: Instant) {
        if !self.needs_an_entry() || now < self.next_first_entry {
            return;
        }
        let nothing = RaftCommand::NoOp.encode().unwrap_or_default();
        if self.propose(nothing).is_err() {
            self.next_first_entry = now + Duration::from_secs(1);
        }
    }

    /// Every entry that counts as kept, once. The host carries them out.
    pub fn take_committed_entries(&mut self) -> Vec<LogEntry> {
        self.node.take_committed_entries()
    }

    // ── Time ─────────────────────────────────────────────────────────────────

    /// The time until the node stands for election begins anew.
    fn reset_election_deadline(&mut self, now: Instant) {
        let (lo, hi) = self.timeout_range_ms;
        let span = hi.saturating_sub(lo).max(1);
        // xorshift step.
        self.rng_state ^= self.rng_state << 13;
        self.rng_state ^= self.rng_state >> 7;
        self.rng_state ^= self.rng_state << 17;
        let pick = lo + (self.rng_state % span);
        self.election_deadline = now + Duration::from_millis(pick);
    }

    /// The host asks for this every 50 ms or so, and sends what it gets.
    pub fn tick(&mut self, now: Instant) -> Result<Vec<(Outbound, OutboundCtx)>> {
        let out = match self.role {
            Role::Leader if now >= self.next_heartbeat_deadline => {
                self.next_heartbeat_deadline = now + self.heartbeat_interval;
                Ok(self.to_the_others())
            }
            Role::Follower | Role::Candidate if now >= self.election_deadline => {
                self.become_candidate(now)
            }
            _ => Ok(Vec::new()),
        };
        self.numbers.note(self);
        out
    }

    fn to_the_others(&self) -> Vec<(Outbound, OutboundCtx)> {
        let appends = self.appends(AT_ONCE).into_iter();
        let with_ctx = |(to, args): (NodeId, AppendEntriesArgs)| {
            let ctx = OutboundCtx::Append {
                prev_log_index: args.prev_log_index,
                entries_len: args.entries.len(),
            };
            let msg = OutboundMessage::AppendEntries(args);
            (Outbound { to, msg }, ctx)
        };
        appends.map(with_ctx).collect()
    }

    fn become_candidate(&mut self, now: Instant) -> Result<Vec<(Outbound, OutboundCtx)>> {
        // Also if the disk does not take the own vote: the next try comes later.
        self.reset_election_deadline(now);
        let step = self.election_timeout();
        let asks = self.take(step, now)?.into_iter();
        info!(
            node = self.local_id,
            term = self.current_term(),
            "→ Candidate"
        );
        let with_ctx = |(to, args)| {
            let msg = OutboundMessage::RequestVote(args);
            (Outbound { to, msg }, OutboundCtx::Vote)
        };
        Ok(asks.map(with_ctx).collect())
    }
}

#[cfg(test)]
impl RaftCore {
    /// With stores that are empty.
    pub fn load_or_init(
        local_id: NodeId,
        members: Vec<NodeId>,
        data_dir: &Path,
        now: Instant,
    ) -> Result<Self> {
        Self::load(local_id, members, data_dir, (0, 0), now)
    }

    pub fn new_for_test(
        local_id: NodeId,
        members: Vec<NodeId>,
        data_dir: &Path,
        now: Instant,
    ) -> Self {
        Self::load_or_init(local_id, members, data_dir, now).expect("a folder for the test")
    }

    pub fn become_candidate_for_test(&mut self, now: Instant) {
        self.become_candidate(now).expect("test-only");
    }

    /// The others vote for this node.
    pub fn become_leader_for_test(&mut self, now: Instant) {
        if self.role != Role::Candidate {
            self.become_candidate_for_test(now);
        }
        for other in self.members.clone() {
            let reply = RequestVoteReply {
                term: self.current_term(),
                vote_granted: true,
            };
            self.handle_request_vote_reply(other, reply, now)
                .expect("test-only");
        }
    }

    fn become_leader(&mut self, now: Instant) {
        self.become_leader_for_test(now);
    }

    /// What a test has put into the state by hand.
    pub fn save_persistent(&self) -> Result<()> {
        self.save(&Write {
            current_term: self.persistent.current_term,
            voted_for: self.persistent.voted_for,
            keep: self.log_len() as LogIndex,
            entries: Vec::new(),
        })
    }

    pub fn set_timeout_range_ms(&mut self, lo: u64, hi: u64) {
        self.timeout_range_ms = (lo.max(1), hi.max(lo + 1));
    }

    pub fn set_heartbeat_interval(&mut self, d: Duration) {
        self.heartbeat_interval = d;
    }

    pub fn election_deadline(&self) -> Instant {
        self.election_deadline
    }

    pub fn voted_for(&self) -> Option<NodeId> {
        self.persistent.voted_for
    }

    pub fn last_log_index(&self) -> LogIndex {
        self.persistent.last_log_index()
    }

    pub fn last_log_term(&self) -> Term {
        self.persistent.last_log_term()
    }
}

#[cfg(test)]
use cave_quorum::candidate_log_at_least_as_up_to_date;

fn derive_rng_seed(node_id: NodeId) -> u64 {
    // Mix the node id into a non-zero starting value. The xorshift step
    // doesn't progress from zero, so we OR a constant in.
    (node_id.wrapping_mul(0x9E3779B97F4A7C15)) | 0x1
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn t0() -> Instant {
        Instant::now()
    }

    fn make_core(node: NodeId, members: Vec<NodeId>, dir: &Path) -> RaftCore {
        let mut core = RaftCore::load_or_init(node, members, dir, t0()).unwrap();
        // Tighter timing for tests.
        core.set_timeout_range_ms(20, 40);
        core.set_heartbeat_interval(Duration::from_millis(5));
        core
    }

    #[test]
    fn fresh_core_starts_as_follower_at_term_zero() {
        let tmp = TempDir::new().unwrap();
        let core = make_core(1, vec![1, 2, 3], tmp.path());
        assert_eq!(core.role(), Role::Follower);
        assert_eq!(core.current_term(), 0);
        assert_eq!(core.last_log_index(), 0);
        assert_eq!(core.last_log_term(), 0);
        assert!(core.leader().is_none());
        assert!(core.voted_for().is_none());
    }

    #[test]
    fn save_persistent_roundtrips_through_disk() {
        let tmp = TempDir::new().unwrap();
        {
            let mut core = make_core(7, vec![7, 8, 9], tmp.path());
            core.persistent.current_term = 42;
            core.persistent.voted_for = Some(8);
            core.persistent.log.push(LogEntry {
                term: 42,
                index: 1,
                command: b"hello".to_vec(),
            });
            core.save_persistent().unwrap();
        }
        let core2 = RaftCore::load_or_init(7, vec![7, 8, 9], tmp.path(), t0()).unwrap();
        assert_eq!(core2.current_term(), 42);
        assert_eq!(core2.voted_for(), Some(8));
        assert_eq!(core2.last_log_index(), 1);
        assert_eq!(core2.persistent.log[0].command, b"hello".to_vec());
    }

    // ── RequestVote ─────────────────────────────────────────────────────────

    #[test]
    fn request_vote_grants_on_first_request_with_up_to_date_log() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        let reply = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 1,
                    candidate_id: 2,
                    last_log_index: 0,
                    last_log_term: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(reply.vote_granted);
        assert_eq!(reply.term, 1);
        assert_eq!(core.voted_for(), Some(2));
        assert_eq!(core.current_term(), 1);
    }

    #[test]
    fn request_vote_rejects_stale_term() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.persistent.current_term = 5;
        core.save_persistent().unwrap();
        let reply = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 3,
                    candidate_id: 2,
                    last_log_index: 0,
                    last_log_term: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(!reply.vote_granted);
        assert_eq!(reply.term, 5);
    }

    #[test]
    fn request_vote_rejects_second_candidate_in_same_term() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Vote for 2 in term 1.
        let _ = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 1,
                    candidate_id: 2,
                    last_log_index: 0,
                    last_log_term: 0,
                },
                t0(),
            )
            .unwrap();
        // Same term, different candidate → reject.
        let reply = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 1,
                    candidate_id: 3,
                    last_log_index: 0,
                    last_log_term: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(!reply.vote_granted);
        assert_eq!(core.voted_for(), Some(2));
    }

    #[test]
    fn request_vote_rejects_stale_log() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Local has an entry at index=5, term=3.
        core.persistent.log = vec![
            LogEntry {
                term: 1,
                index: 1,
                command: vec![],
            },
            LogEntry {
                term: 2,
                index: 2,
                command: vec![],
            },
            LogEntry {
                term: 2,
                index: 3,
                command: vec![],
            },
            LogEntry {
                term: 3,
                index: 4,
                command: vec![],
            },
            LogEntry {
                term: 3,
                index: 5,
                command: vec![],
            },
        ];
        core.persistent.current_term = 3;
        core.save_persistent().unwrap();
        // Candidate's last entry is term=2 → behind ours.
        let reply = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 4,
                    candidate_id: 2,
                    last_log_index: 10,
                    last_log_term: 2,
                },
                t0(),
            )
            .unwrap();
        assert!(!reply.vote_granted, "must refuse candidate with stale log");
        // But the term should have been adopted.
        assert_eq!(core.current_term(), 4);
    }

    #[test]
    fn request_vote_grants_after_seeing_higher_term_even_if_previously_voted() {
        // Paper safety case: a follower that voted for X in term T must
        // still vote for Y in term T+1 if Y's log is at least as up-to-date.
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        let _ = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 5,
                    candidate_id: 2,
                    last_log_index: 0,
                    last_log_term: 0,
                },
                t0(),
            )
            .unwrap();
        assert_eq!(core.voted_for(), Some(2));
        // New election in term 6.
        let reply = core
            .handle_request_vote(
                RequestVoteArgs {
                    term: 6,
                    candidate_id: 3,
                    last_log_index: 0,
                    last_log_term: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(reply.vote_granted);
        assert_eq!(core.voted_for(), Some(3));
        assert_eq!(core.current_term(), 6);
    }

    // ── AppendEntries ───────────────────────────────────────────────────────

    #[test]
    fn append_entries_rejects_stale_term() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.persistent.current_term = 5;
        core.save_persistent().unwrap();
        let reply = core
            .handle_append_entries(
                AppendEntriesArgs {
                    term: 3,
                    leader_id: 2,
                    prev_log_index: 0,
                    prev_log_term: 0,
                    entries: vec![],
                    leader_commit: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(!reply.success);
        assert_eq!(reply.term, 5);
    }

    #[test]
    fn append_entries_appends_to_empty_log() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        let reply = core
            .handle_append_entries(
                AppendEntriesArgs {
                    term: 1,
                    leader_id: 2,
                    prev_log_index: 0,
                    prev_log_term: 0,
                    entries: vec![
                        LogEntry {
                            term: 1,
                            index: 1,
                            command: b"a".to_vec(),
                        },
                        LogEntry {
                            term: 1,
                            index: 2,
                            command: b"b".to_vec(),
                        },
                    ],
                    leader_commit: 1,
                },
                t0(),
            )
            .unwrap();
        assert!(reply.success);
        assert_eq!(core.last_log_index(), 2);
        assert_eq!(core.commit_index(), 1);
        assert_eq!(core.leader(), Some(2));
    }

    #[test]
    fn append_entries_rejects_on_prev_log_mismatch() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Local has [term=1, index=1].
        core.persistent.log.push(LogEntry {
            term: 1,
            index: 1,
            command: vec![],
        });
        core.persistent.current_term = 2;
        core.save_persistent().unwrap();
        // Leader asks for prev_log_index=1, prev_log_term=2 — mismatch.
        let reply = core
            .handle_append_entries(
                AppendEntriesArgs {
                    term: 2,
                    leader_id: 2,
                    prev_log_index: 1,
                    prev_log_term: 2,
                    entries: vec![LogEntry {
                        term: 2,
                        index: 2,
                        command: vec![],
                    }],
                    leader_commit: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(!reply.success);
        assert!(reply.conflict_index <= 1);
    }

    #[test]
    fn append_entries_truncates_conflicting_suffix() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Local has 3 entries, the last is in a different term than leader has.
        core.persistent.log = vec![
            LogEntry {
                term: 1,
                index: 1,
                command: vec![],
            },
            LogEntry {
                term: 1,
                index: 2,
                command: vec![],
            },
            LogEntry {
                term: 3,
                index: 3,
                command: b"old".to_vec(),
            },
        ];
        core.persistent.current_term = 5;
        core.save_persistent().unwrap();
        // Leader sends entry index=3 with term=5, prev=2/1.
        let reply = core
            .handle_append_entries(
                AppendEntriesArgs {
                    term: 5,
                    leader_id: 2,
                    prev_log_index: 2,
                    prev_log_term: 1,
                    entries: vec![LogEntry {
                        term: 5,
                        index: 3,
                        command: b"new".to_vec(),
                    }],
                    leader_commit: 0,
                },
                t0(),
            )
            .unwrap();
        assert!(reply.success);
        assert_eq!(core.persistent.log.len(), 3);
        assert_eq!(core.persistent.log[2].term, 5);
        assert_eq!(core.persistent.log[2].command, b"new".to_vec());
    }

    #[test]
    fn append_entries_steps_down_candidate_on_equal_or_higher_term() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.become_candidate(t0()).unwrap();
        assert_eq!(core.role(), Role::Candidate);
        let term = core.current_term();
        let _ = core
            .handle_append_entries(
                AppendEntriesArgs {
                    term,
                    leader_id: 2,
                    prev_log_index: 0,
                    prev_log_term: 0,
                    entries: vec![],
                    leader_commit: 0,
                },
                t0(),
            )
            .unwrap();
        assert_eq!(core.role(), Role::Follower);
        assert_eq!(core.leader(), Some(2));
    }

    // ── Election ────────────────────────────────────────────────────────────

    #[test]
    fn election_tick_promotes_to_candidate_after_timeout() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        let start = t0();
        // Force the election deadline into the past.
        let future = start + Duration::from_millis(500);
        let out = core.tick(future).unwrap();
        assert_eq!(core.role(), Role::Candidate);
        assert_eq!(core.current_term(), 1);
        assert_eq!(core.voted_for(), Some(1)); // voted for self
        // Outbound RequestVote to 2 peers.
        assert_eq!(out.len(), 2);
        for (ob, _ctx) in &out {
            match &ob.msg {
                OutboundMessage::RequestVote(args) => {
                    assert_eq!(args.candidate_id, 1);
                    assert_eq!(args.term, 1);
                }
                _ => panic!("expected RequestVote"),
            }
        }
    }

    #[test]
    fn candidate_with_majority_votes_becomes_leader() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Become candidate.
        core.become_candidate(t0()).unwrap();
        assert_eq!(core.role(), Role::Candidate);
        // One peer grants — combined with self-vote that's 2/3 = majority.
        core.handle_request_vote_reply(
            2,
            RequestVoteReply {
                term: 1,
                vote_granted: true,
            },
            t0(),
        )
        .unwrap();
        assert_eq!(core.role(), Role::Leader);
        assert_eq!(core.leader(), Some(1));
    }

    #[test]
    fn candidate_without_majority_stays_candidate() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3, 4, 5], tmp.path());
        core.become_candidate(t0()).unwrap();
        // One peer grants — self + one = 2/5, not majority (3).
        core.handle_request_vote_reply(
            2,
            RequestVoteReply {
                term: 1,
                vote_granted: true,
            },
            t0(),
        )
        .unwrap();
        assert_eq!(core.role(), Role::Candidate);
    }

    #[test]
    fn higher_term_reply_steps_candidate_down() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.become_candidate(t0()).unwrap();
        core.handle_request_vote_reply(
            2,
            RequestVoteReply {
                term: 99,
                vote_granted: false,
            },
            t0(),
        )
        .unwrap();
        assert_eq!(core.role(), Role::Follower);
        assert_eq!(core.current_term(), 99);
    }

    // ── Leader log + commit ─────────────────────────────────────────────────

    #[test]
    fn propose_on_follower_returns_not_leader() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        let err = core.propose(b"x".to_vec()).unwrap_err();
        assert!(matches!(err, ProposeError::NotLeader(Role::Follower, _)));
    }

    #[test]
    fn propose_on_leader_appends_to_log() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.become_candidate(t0()).unwrap();
        core.become_leader(t0());
        let idx = core.propose(b"hello".to_vec()).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(core.last_log_index(), 1);
        assert_eq!(core.persistent.log[0].command, b"hello".to_vec());
    }

    #[test]
    fn leader_advances_commit_on_majority_match() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.become_candidate(t0()).unwrap();
        core.become_leader(t0());
        core.propose(b"a".to_vec()).unwrap();
        core.propose(b"b".to_vec()).unwrap();
        // Peer 2 caught up to index 2. With self counting, that's 2/3 = majority.
        core.handle_append_entries_reply(
            2,
            AppendEntriesReply {
                term: core.current_term(),
                success: true,
                conflict_index: 0,
            },
            /* sent_prev_index */ 0,
            /* sent_entries_len */ 2,
            t0(),
        )
        .unwrap();
        assert_eq!(core.commit_index(), 2);
    }

    #[test]
    fn leader_only_commits_entries_in_current_term() {
        // Paper §5.4.2 figure 8: an entry from a previous term must not
        // be committed by counting replicas alone; it commits indirectly
        // when the leader replicates a later entry from its own term.
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Synthesise a previous-term entry directly.
        core.persistent.log.push(LogEntry {
            term: 2,
            index: 1,
            command: b"old".to_vec(),
        });
        core.persistent.current_term = 5;
        core.save_persistent().unwrap();
        core.become_candidate(t0()).unwrap(); // term -> 6
        core.become_leader(t0());

        // Peer 2 matches up to index 1 (the old entry). Majority match
        // exists but the entry is NOT from the current term — must not commit.
        core.handle_append_entries_reply(
            2,
            AppendEntriesReply {
                term: core.current_term(),
                success: true,
                conflict_index: 0,
            },
            0,
            1,
            t0(),
        )
        .unwrap();
        assert_eq!(core.commit_index(), 0, "must not commit old-term entry");

        // Now propose a current-term entry and ack it.
        core.propose(b"new".to_vec()).unwrap();
        core.handle_append_entries_reply(
            2,
            AppendEntriesReply {
                term: core.current_term(),
                success: true,
                conflict_index: 0,
            },
            0,
            2,
            t0(),
        )
        .unwrap();
        // Both entries now committed.
        assert_eq!(core.commit_index(), 2);
    }

    #[test]
    fn append_reply_failure_backtracks_next_index() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        // Set up: leader at term 1, log has 5 entries, peer 2's next_index = 6.
        core.become_candidate(t0()).unwrap();
        core.become_leader(t0());
        // Push 5 entries and manually push next_index to mirror what the
        // leader would do after a successful round.
        for _ in 0..5 {
            core.propose(b"x".to_vec()).unwrap();
        }
        core.next_index.insert(2, 6);

        // Now a failure response should backtrack.
        core.handle_append_entries_reply(
            2,
            AppendEntriesReply {
                term: core.current_term(),
                success: false,
                conflict_index: 0,
            },
            /* sent_prev_index */ 5,
            /* sent_entries_len */ 0,
            t0(),
        )
        .unwrap();
        assert_eq!(core.next_index.get(&2).copied(), Some(5));

        // Another failure with conflict_index = 2 should jump back to 2.
        core.handle_append_entries_reply(
            2,
            AppendEntriesReply {
                term: core.current_term(),
                success: false,
                conflict_index: 2,
            },
            4,
            0,
            t0(),
        )
        .unwrap();
        assert_eq!(core.next_index.get(&2).copied(), Some(2));
    }

    #[test]
    fn take_committed_entries_drains_in_order() {
        let tmp = TempDir::new().unwrap();
        let mut core = make_core(1, vec![1, 2, 3], tmp.path());
        core.become_candidate(t0()).unwrap();
        core.become_leader(t0());
        core.propose(b"a".to_vec()).unwrap();
        core.propose(b"b".to_vec()).unwrap();
        core.propose(b"c".to_vec()).unwrap();
        // Ack from peer 2 → 3 entries replicated → commit_index = 3.
        core.handle_append_entries_reply(
            2,
            AppendEntriesReply {
                term: core.current_term(),
                success: true,
                conflict_index: 0,
            },
            0,
            3,
            t0(),
        )
        .unwrap();
        let drained = core.take_committed_entries();
        assert_eq!(drained.len(), 3);
        assert_eq!(drained[0].command, b"a".to_vec());
        assert_eq!(drained[2].command, b"c".to_vec());
        // Second drain returns empty.
        assert!(core.take_committed_entries().is_empty());
    }

    // ── Helpers ─────────────────────────────────────────────────────────────

    #[test]
    fn candidate_log_check_paper_table_examples() {
        // (cand_term, cand_idx, my_term, my_idx, expected)
        let cases = [
            (1, 1, 1, 1, true),  // equal
            (2, 1, 1, 5, true),  // higher term beats higher index
            (1, 5, 1, 1, true),  // same term, candidate further ahead
            (1, 1, 1, 5, false), // same term, candidate behind
            (1, 1, 2, 1, false), // candidate term behind
        ];
        for (ct, ci, mt, mi, expected) in cases {
            assert_eq!(
                candidate_log_at_least_as_up_to_date(ct, ci, mt, mi),
                expected,
                "case ({}, {}, {}, {})",
                ct,
                ci,
                mt,
                mi
            );
        }
    }

    // ── Integration: 3 cores piped through manual delivery ──────────────────

    /// Locate `cores` by node_id and return its position; returns None
    /// when the node was "killed" (removed from the vec) in a failover
    /// test. The harness silently drops messages addressed to dead nodes.
    fn pos_of(cores: &[RaftCore], node_id: NodeId) -> Option<usize> {
        cores.iter().position(|c| c.local_id == node_id)
    }

    /// One driver step: tick every core, collect outbounds, deliver them
    /// to receivers (collecting replies), then ship replies back to senders.
    /// Messages addressed to absent nodes are silently dropped (simulates
    /// a partition / dead peer).
    fn drive_step(cores: &mut Vec<RaftCore>, now: Instant) {
        // Phase 1: tick each core, capture (from, ob, ctx).
        let mut outbounds: Vec<(NodeId, Outbound, OutboundCtx)> = Vec::new();
        for core in cores.iter_mut() {
            let from = core.local_id;
            for (ob, ctx) in core.tick(now).unwrap() {
                outbounds.push((from, ob, ctx));
            }
        }
        // Phase 2: deliver to receivers we still have; capture replies.
        let mut replies: Vec<(NodeId, NodeId, ReplyKind)> = Vec::new();
        for (from, ob, ctx) in outbounds {
            let to = ob.to;
            let recv_idx = match pos_of(cores, to) {
                Some(i) => i,
                None => continue, // dead node, drop the message
            };
            match (ob.msg, ctx) {
                (OutboundMessage::RequestVote(args), OutboundCtx::Vote) => {
                    let reply = cores[recv_idx].handle_request_vote(args, now).unwrap();
                    replies.push((from, to, ReplyKind::Vote(reply)));
                }
                (
                    OutboundMessage::AppendEntries(args),
                    OutboundCtx::Append {
                        prev_log_index,
                        entries_len,
                    },
                ) => {
                    let reply = cores[recv_idx].handle_append_entries(args, now).unwrap();
                    replies.push((
                        from,
                        to,
                        ReplyKind::Append {
                            reply,
                            prev_log_index,
                            entries_len,
                        },
                    ));
                }
                _ => {}
            }
        }
        // Phase 3: ship replies back. Sender may also be dead (in a
        // partition test), so check.
        for (sender_id, target_id, kind) in replies {
            let sender_idx = match pos_of(cores, sender_id) {
                Some(i) => i,
                None => continue,
            };
            match kind {
                ReplyKind::Vote(r) => {
                    cores[sender_idx]
                        .handle_request_vote_reply(target_id, r, now)
                        .unwrap();
                }
                ReplyKind::Append {
                    reply,
                    prev_log_index,
                    entries_len,
                } => {
                    cores[sender_idx]
                        .handle_append_entries_reply(
                            target_id,
                            reply,
                            prev_log_index,
                            entries_len,
                            now,
                        )
                        .unwrap();
                }
            }
        }
    }

    enum ReplyKind {
        Vote(RequestVoteReply),
        Append {
            reply: AppendEntriesReply,
            prev_log_index: LogIndex,
            entries_len: usize,
        },
    }

    fn three_cores(tmp: &TempDir) -> Vec<RaftCore> {
        let mut out = Vec::new();
        for n in 1..=3u64 {
            let d = tmp.path().join(format!("n{n}"));
            std::fs::create_dir_all(&d).unwrap();
            out.push(make_core(n, vec![1, 2, 3], &d));
        }
        out
    }

    #[test]
    fn three_cores_elect_a_leader_with_in_process_transport() {
        let tmp = TempDir::new().unwrap();
        let mut cores = three_cores(&tmp);

        let mut now = t0();
        let mut leader: Option<NodeId> = None;
        for _ in 0..200 {
            drive_step(&mut cores, now);
            if let Some(c) = cores.iter().find(|c| c.role() == Role::Leader) {
                leader = Some(c.local_id);
                break;
            }
            now += Duration::from_millis(10);
        }
        assert!(leader.is_some(), "no leader elected after 200 ticks");
        let leader_term = cores
            .iter()
            .find(|c| c.role() == Role::Leader)
            .map(|c| c.current_term())
            .unwrap();
        for c in &cores {
            assert!(
                c.current_term() >= leader_term.saturating_sub(1),
                "node {} term {} too far from leader's {}",
                c.local_id,
                c.current_term(),
                leader_term
            );
        }
    }

    #[test]
    fn three_cores_replicate_a_proposed_entry() {
        let tmp = TempDir::new().unwrap();
        let mut cores = three_cores(&tmp);

        let mut now = t0();
        let mut proposed = false;
        for _ in 0..400 {
            drive_step(&mut cores, now);

            // Once a leader exists, propose a command.
            if !proposed {
                if let Some(leader_id) = cores
                    .iter()
                    .find(|c| c.role() == Role::Leader)
                    .map(|c| c.local_id)
                {
                    let idx = pos_of(&cores, leader_id).unwrap();
                    cores[idx].propose(b"hello-cluster".to_vec()).unwrap();
                    proposed = true;
                }
            }

            // Done when every node has the entry AND the leader has committed.
            if proposed {
                let leader = cores.iter().find(|c| c.role() == Role::Leader);
                if let Some(l) = leader {
                    let leader_id = l.local_id;
                    let leader_commit = l.commit_index();
                    let all_have_entry = cores.iter().all(|c| c.last_log_index() >= 1);
                    if leader_commit >= 1 && all_have_entry {
                        let leader_idx = pos_of(&cores, leader_id).unwrap();
                        let drained = cores[leader_idx].take_committed_entries();
                        assert_eq!(drained.len(), 1);
                        assert_eq!(drained[0].command, b"hello-cluster".to_vec());
                        return;
                    }
                }
            }
            now += Duration::from_millis(10);
        }
        panic!(
            "no replicated commit after 400 ticks (proposed={}, log_indices={:?})",
            proposed,
            cores.iter().map(|c| c.last_log_index()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn killed_leader_failover_elects_new_leader_and_replicates() {
        // 1. Three cores form a cluster, leader emerges.
        // 2. "Kill" the leader by removing it from `cores`.
        // 3. Drive ticks; remaining two should elect a new leader.
        // 4. Propose on the new leader; verify it replicates to the surviving peer.
        let tmp = TempDir::new().unwrap();
        let mut cores = three_cores(&tmp);

        let mut now = t0();
        let original_leader = loop {
            drive_step(&mut cores, now);
            if let Some(c) = cores.iter().find(|c| c.role() == Role::Leader) {
                break c.local_id;
            }
            now += Duration::from_millis(10);
            if now.duration_since(t0()) > Duration::from_secs(5) {
                panic!("no initial leader after 5s of simulated time");
            }
        };

        // Drop the leader.
        cores.retain(|c| c.local_id != original_leader);
        assert_eq!(cores.len(), 2);

        // Drive failover. Election with 2/3 alive: majority = 2, so the
        // surviving pair can still elect.
        let mut new_leader: Option<NodeId> = None;
        for _ in 0..500 {
            drive_step(&mut cores, now);
            if let Some(c) = cores.iter().find(|c| c.role() == Role::Leader) {
                new_leader = Some(c.local_id);
                break;
            }
            now += Duration::from_millis(10);
        }
        let new_leader = new_leader.expect("surviving pair must elect");
        assert_ne!(new_leader, original_leader);

        // Propose on the new leader and verify replication to the other surviving peer.
        let idx = pos_of(&cores, new_leader).unwrap();
        cores[idx].propose(b"post-failover".to_vec()).unwrap();
        let mut replicated = false;
        for _ in 0..200 {
            drive_step(&mut cores, now);
            let leader_commit = cores
                .iter()
                .find(|c| c.local_id == new_leader)
                .map(|c| c.commit_index())
                .unwrap_or(0);
            if leader_commit >= 1 && cores.iter().all(|c| c.last_log_index() >= 1) {
                replicated = true;
                break;
            }
            now += Duration::from_millis(10);
        }
        assert!(replicated, "new leader must replicate to surviving peer");
    }
}
