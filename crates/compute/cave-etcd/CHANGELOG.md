# Changelog — cave-etcd

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Follows etcd 3.7.5. `CLIENTS.md` says what of 3.7 is missing. What a client
  sees:
  - `KV.RangeStream` answers with a list in parts, all of one revision. The
    `kube-apiserver` of Kubernetes 1.38 lists with it.
  - A range with `keys_only` has no leases, except in the order of the values.
  - Every user may ask for the status, over HTTP too, and everybody whether
    authentication is enabled.
  - The version is `3.7.5-cave`, and 3.7.0 in the status and in a snapshot, which
    `etcdutl` 3.7 restores. Files of older versions of this crate are read as
    before.
- Answers that were not those of etcd: a limit without an order counts before
  the values are sorted; what is alike in what it is sorted by keeps the order of
  the keys; a transaction may delete all keys from one on and put some of them;
  of a missing lease and a missing key the lease is named; `HashKV` after a
  compaction; the revision with which the watch of a compacted revision ends;
  the size of a server without keys is not 0, by which `etcdctl` divides.
- What a client meets over HTTP, as over gRPC:
  - 400 for a key without a name, for a transaction that changes a key twice, for
    one with more than 128 operations and for one that reads too much
    (`CLIENTS.md`).
  - Where writes go through Raft: 501 for transactions, for leases, for `prev_kv`
    and for keys and values that are no text. A delete says how many keys there
    were, and its end may be any bytes.
  - Keys and permissions are any bytes. The end of a permission that was granted
    over HTTP before may be another one than was asked for: look at the
    permissions once with `role/get`.
  - The stream of a watch has a comment every 15 seconds.
- Before going back to an older version of this server, take back the permissions
  whose key or end is no text in UTF-8, or the older one cannot read the snapshot.
- etcd's own clients work: `router_with_bridge` has the gRPC services of etcd
  beside the HTTP routes. `CLIENTS.md` has the commands of `etcdctl` one
  by one, and what is refused where writes go through Raft.
  - Keys and values are any bytes.
  - Ranges have a limit, an order and bounds for the revisions. Transactions
    answer with what each operation did. Watches start at a revision, go on
    until they are canceled and tell their progress. Leases are renewed over a
    stream.
  - `Maintenance` has the status, the alarms, the hash of the keys as etcd
    computes it, and a snapshot in the format of etcd.
  - The build takes `protoc`, as that of `cave-dns` does.
- The keys and their history are kept as in etcd, for the HTTP routes too. What
  a client sees: a transaction, a lease that ends and a delete are one revision,
  and a delete of nothing is none; a compaction keeps what every key had in its
  revision; a range at a revision that is still to come is refused with 400; a
  store that was put back from a snapshot has nothing from before it.
- The server chooses the number of a lease at random.
- Leases are in a snapshot (`snap_db`, version 3, only if there are any). After a
  start the whole time of a lease is ahead of it.
- With several nodes a snapshot says which entry of the log of Raft it goes up to
  (`snap_db`, version 4), so that a start carries out what is behind it and
  nothing else (`Writer::has_carried_out`, `KvStore::carried_out`). An older
  version does not read such a snapshot.
- A watch hears of a change when it is kept (`KvStore::has_a_log`,
  `is_kept_up_to`). Without a log that is at once.
- Envelopes (`kms`, `kms_v2`, `kms_chain`) have a new random key and nonce for
  each value, and both the value and its key are sealed with AES-256-GCM. The
  wire format of `kms_v2` is version 2, and envelopes from before are not
  opened. `reset_dek_counter_for_test` and `reset_nonce_for_test` are gone.
- A store from `snap_db::restore_into_store` is as it was saved: every key has
  its revisions and its version, and the next change comes after the revision of
  the snapshot. What is older than the snapshot counts as compacted. Before, the
  revisions began anew.
- `snap_db::save_from_store` saves what there is at one moment, while others
  write, and every key; those from U+FFFF on were missing.
- `KvStore` has functions for whoever repeats a log: `restore_key`,
  `restore_put`, `restore_deletion` and `continue_after`.
- Signing in and permissions are those of etcd; `AUTH.md` has the rule
  of every route, the errors and what differs from etcd.
  - Authentication is enabled once there is a user `root` with the role `root`,
    and only the root role administers users, roles, members and maintenance.
    `authenticate` is an error while authentication is off.
  - Permissions are checked for the whole of a request: ranges, both branches
    of a transaction, the keys of a lease, a watch. A watch is checked again
    when users or roles change.
  - Tokens end five minutes after they were last used, with the password or the
    account of their user, and when authentication is disabled.
  - Errors have the code, the text and the HTTP status of etcd's gateway.
  - The key and the `range_end` in `role/grant` and `role/revoke` are base-64
    text, and plain text is refused with 400. What an operator sees: a script
    that sends them in plain text has to encode them, and the permissions it
    made before are to be looked at once with `role/get`.
  - A user can be added with `options.no_password`; nobody signs in as that user.
    `hashedPassword` is refused with 400.
  - `auth/enable` is refused with 400 where writes go through Raft: users and
    roles are kept by one node.
  - Of the requests with a password 128 may wait, and 10 of one name; the next
    one is answered with 429.
  - Keys in a transaction are base-64 text, as in the other requests, and a
    transaction can have transactions in it.
  - A snapshot keeps users and roles, in version 2 of `snap_db`. Without users
    it is still written in version 1.
- A lease ID that is taken is refused, and so is a put to a lease that is not
  there, also where writes go through Raft. A lease has 2 seconds at least.
- The stream of a watch starts where the watch was made, has each event once,
  leaves `prev_kv` out unless it was asked for, and is 404 for an unknown watch.
  Keys that one request deletes have an event each, in the order of the keys.
- A watch that starts before the compacted revision ends with an event `canceled`,
  the error of etcd and `compact_revision`. A compaction at a revision that is
  still to come is refused with 400.
- A comparison in a transaction can have a `range_end`, and has to be so for
  every key in the range. Values are compared with `Greater` and `Less` too, and
  a comparison of the value of a key that is not there fails.
- Bytes in one request that are partly base-64 and partly plain text are refused
  with 400. A range may start at bytes that are no text.
- The HTTP API takes a request without the fields that etcd lets a request
  leave out (`rpc.proto` and `auth.proto` of etcd); most of them were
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
