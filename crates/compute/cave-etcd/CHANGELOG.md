# Changelog — cave-etcd

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The HTTP API takes a request without the fields that etcd lets a request
  leave out (`rpc.proto` and `auth.proto` of etcd v3.6.10); most of them were
  required, and a request without them was answered with 422.
  - Optional now: `keys_only`, `count_only`, `value`, `prev_kv`, `physical`,
    `progress_notify`, `TTL`, `keys` (of a lease), `compare`, `success`,
    `failure`, `target`, `result`, `is_learner`, the addresses in a member
    update, `action`, `member_id`, `alarm` and `perm_type`.
  - A field with its default value is one that is left out: a `limit` of 0 is
    no limit (it was a list of nothing), a `lease` of 0 no lease, an `ID` of 0
    leaves the choice of the lease ID to the server, and so on for `revision`,
    `start_revision` and an empty `range_end`.
  - Names are read in both spellings of proto3's JSON (`range_end`,
    `rangeEnd`), and `peerURLs`, `isLearner`, `memberID` and `permType` next
    to the names this crate had for them.
  - Still required is what etcd refuses a request without, such as a key, and
    the revision of a compaction, the key of a watch and a password.
- A put with `ignore_value` or `ignore_lease` is refused with 400. The server
  cannot keep the value or the lease of a key yet, and the flags were ignored.
- A `range_end` of `\0` means that the range has no end, for a range, a delete
  and a watch. Such a range was empty.
- The key and the `range_end` of a watch are read as base-64 text, like those
  of the other requests. Before, the watch was for the encoded text as it
  stood, and saw nothing.
- A `range_end` that is not UTF-8 ends the range where its bytes say. The end
  of a prefix often is not: for `п` it is `d0 c0`. The bytes were replaced by
  U+FFFD, and a delete with that prefix took keys behind it as well.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
