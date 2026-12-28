# Changelog — cave-ha

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `raft_proposals_total` has its name: it was exported with `_total` twice.
- Follows etcd 3.7.5 and its raft 3.7.0. `README.md` says what of it is missing.
- `RaftHandle::read_index` answers in a cluster of any size, once a majority has
  confirmed the leader after the request; one that was asked before the leader
  has committed an entry of its term waits for that. A read that another node
  asks for (`ReadIndexRequest`) goes the same way.
- A leader answers a follower only when there is something new for it; an idle
  cluster sends heartbeats and nothing else. After a pre-vote without a
  majority a node waits a newly chosen time before it asks again.
- A heartbeat goes out whatever is still without an answer, so a node that was
  cut off catches up when it is back. While the window is full it has no entries.
- Entries that come again take nothing out of the log. A follower commits and
  confirms only what the leader has seen of its log.
- A lease for reads counts from the question that a majority has answered.
- `TcpTransport` sends the id of the node, which the other side reads.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
