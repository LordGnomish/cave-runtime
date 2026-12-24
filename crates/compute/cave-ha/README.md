# cave-ha

CAVE HA/DR — production-grade Raft consensus, automatic failover, cross-region DR

## Status

Tracked by `parity.manifest.toml`. Current fill ratio: **0.0000** (honest: 0.0000). Tier **C**.

## Upstream

- [etcd-io/etcd](https://github.com/etcd-io/etcd) (License: Apache-2.0), tracked at the version in `parity.manifest.toml`, with
  the version of [etcd-io/raft](https://github.com/etcd-io/raft) that it uses.

It is a Raft of its own and no port line by line, and no other crate uses it yet.
As in raft 3.7, a read (`RaftHandle::read_index`) is answered once a majority has
confirmed the leader after the request, and only when the leader has committed an
entry of its own term.

What raft 3.7 has and this does not:

- term, vote and log on the disk: `raft/node.rs` keeps them in memory, although
  `storage/wal.rs` can write entries;
- asynchronous writes of the log (`MsgStorageAppend`, `MsgStorageApply`);
- `MsgForgetLeader`, and a leader that steps down when it is removed only after
  the change is committed;
- limits in bytes for what is on its way and for what is not committed yet
  (`MaxInflightBytes`, `MaxUncommittedEntriesSize`);
- the three states of a follower (`StateProbe`, `StateReplicate`,
  `StateSnapshot`);
- a vote that is refused while the voter has a leader (`CheckQuorum` with a
  lease), which here is so for the vote before the vote alone;
- changes of the members with more than one node at once
  (`ConfChangeV2`).


## Public surface

See `src/lib.rs` for the public surface. The crate manifest
(`Cargo.toml`) and the parity manifest (`parity.manifest.toml`) are
the authoritative descriptions of what is in scope.

## License

AGPL-3.0-or-later (matches workspace policy).

## See also

- `parity.manifest.toml` — file-by-file upstream mapping
- `docs/PARITY_INDEX.md` — workspace-wide fill / honest ratios
- `docs/architecture/workspace-topology.md` — where this crate sits
