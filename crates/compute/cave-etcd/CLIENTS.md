# etcd's own clients and cave-etcd

Port 2379 of a cluster speaks gRPC as etcd 3.7 does: `KV`, `Watch`, `Lease`,
`Maintenance`, `Cluster` and `Auth`, from `proto/`. The HTTP routes under
`/api/etcd` are on the same port. The services are in `src/grpc/`, and what a
request does to the keys is in `src/kv.rs` and `src/mvcc.rs`.

The port asks for a client certificate, so a client is started like this, with
the folder of the cluster in `$DATA`:

```text
etcdctl --endpoints=https://127.0.0.1:2379 --cacert=$DATA/pki/ca.crt \
  --cert=$DATA/pki/admin.crt --key=$DATA/pki/admin.key endpoint status -w table
```

## `etcdctl`

Each command was run against `cave-runtime` and against the release of etcd that
`parity.manifest.toml` names, with the `etcdctl` of that release, and the answers
were compared. So were about 50,000 requests over gRPC that were put together by
chance, the same ones for both: puts, deletes, transactions, ranges, lists in
parts, leases, compactions and hashes.

| Commands | Now |
|---|---|
| `get` with `--prefix`, `--from-key`, `--limit`, `--rev`, `--order`, `--sort-by`, `--keys-only`, `--count-only`, `--stream` | as in etcd. Where more than twelve keys are alike in what they are sorted by, etcd has them in no order of its own; here it is the order of the keys |
| `put` with `--prev-kv`, `--ignore-value`, `--ignore-lease`, `--lease`; `del` | as in etcd, for any bytes |
| `txn` | as in etcd. What it may read and answer with is 64 MiB, or everything there is once if that is more; etcd has no such limit |
| `watch` with `--prefix`, `--rev`, `--prev-kv`, `--progress-notify`, and `progress` | as in etcd |
| `lease grant`, `revoke`, `timetolive`, `list`, `keep-alive` | as in etcd |
| `lock`, `elect` | as in etcd: the client makes them out of leases and transactions |
| `compact` | as in etcd. `compact 0` is taken every time and changes nothing; etcd takes it once |
| `defrag` | answered; there are no pages to free, the keys are in memory |
| `endpoint health` | as in etcd |
| `endpoint status` | as in etcd, but the raft term is always 1, the raft index is the revision, and there is no quota |
| `endpoint hashkv` | the same hash as etcd for the same history. For the revision of a compaction etcd remembers the hash from before it, and here it is the one of what is left |
| `alarm list`, `alarm disarm` | as in etcd; the server raises none itself |
| `snapshot save` | a file that `etcdutl snapshot status` and `restore` take, users and roles included |
| `member list` | the nodes in `cluster.json` |
| `member add`, `remove`, `update`, `promote` | refused: the nodes are those the cluster was made with |
| `move-leader` | refused, except to the node that leads already |
| `downgrade` | refused |
| `auth`, `user`, `role` | as in etcd |

What is refused has the code `Unimplemented`.

## Kubernetes

`kube-apiserver` 1.38.0 runs on it with `--etcd-servers`, `--etcd-cafile`,
`--etcd-certfile` and `--etcd-keyfile`: it gets ready, lists with `RangeStream`, watches and
compacts. It goes on after a restart of `cave-runtime`, after a `kill -9` as
well, with the same objects and versions.

It writes all the time, and `etcd/wal.log` in the data folder has every change and
only grows: a change takes its key, its value and 26 bytes, and 8 more if it has a
lease. One `kube-apiserver` that nobody asks for anything has written some 90 bytes
a second, which is 8 MB a day; the leases of nodes, of a scheduler and of a
controller manager come on top. A start reads the whole log into memory. Nothing
makes it shorter yet.

## What etcd 3.7 has and this does not

- The services `v3lockpb.Lock` and `v3electionpb.Election`, which make the locks
  and the elections of `etcdctl` on the server. `etcdctl` makes them itself.
- A quota (`--quota-backend-bytes`), so no write is refused for want of space,
  and the alarm for it is not raised.
- The hash of all buckets in `Maintenance.Hash`: it is the one of the keys here.
- `Downgrade`, and changes of the members.
- Reads that all nodes agree on (`server/etcdserver/read`): see *Several nodes*.
- Tokens that are signed (`--auth-token=jwt`).
- The metrics and traces with the names of etcd, `/livez` and `/readyz` on this
  port, feature gates and the flags of etcd. What the gates of 3.7 turn on is so
  here from the start: a lease is renewed without waiting for other writes
  (`FastLeaseKeepAlive`).

## After a restart

Every key is there with its bytes, its revisions, its version and its lease. The
whole time of a lease begins anew, as in etcd after a change of the leader. A
watch hears of a change when it is on the disk.

A snapshot has the last revision of every key. What was before it is compacted
after a start, so an older `--rev` is answered as after a compaction, and `HashKV`
is another one than before.

A transaction or a delete of several keys that was being written when the server
was killed, and so has no answer, is there as a whole or not at all.

A transaction or a delete of several keys that was being written when the server
was killed, and so has no answer, is there as a whole or not at all.

## Several nodes

Where writes go through Raft, `put` and `del` of text do. The bridge cannot
carry more than that yet, so these are refused, with `Unimplemented` over gRPC
and with 501 over HTTP: `txn`, leases, `--prev-kv` and its like, and keys or
values that are no text. `auth enable` is refused too, with 400 over HTTP. The
end of a `del` may be any bytes, as `--prefix` makes them. A `del` answers with
how many keys there were when it was asked for. A node that does not lead answers a write with `etcdserver: not leader`,
and reads what it has itself.

## A client that is gone

Port 2379 asks a client over HTTP/2 once a minute whether it is there, and lets it
go when there is no answer for 20 seconds. The stream of a watch over HTTP has a
comment every 15 seconds.

## The revisions

- One request is one revision, whatever it changes, and none if it changes
  nothing. This is so for the HTTP routes too.
- A compaction keeps the value every key had in its revision.
