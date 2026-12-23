# etcd's own clients and cave-etcd

Port 2379 of a cluster speaks gRPC as etcd v3.6 does: `KV`, `Watch`, `Lease`,
`Maintenance`, `Cluster` and `Auth`, from `proto/`. The HTTP routes under
`/api/etcd` are on the same port. The services are in `src/grpc/`, and what a
request does to the keys is in `src/kv.rs` and `src/mvcc.rs`.

The port asks for a client certificate, so a client is started like this, with
the folder of the cluster in `$DATA`:

```text
etcdctl --endpoints=https://127.0.0.1:2379 --cacert=$DATA/pki/ca.crt \
  --cert=$DATA/pki/admin.crt --key=$DATA/pki/admin.key endpoint status -w table
```

## `etcdctl` 3.6.10

Each command was run against `cave-runtime` and against etcd 3.6.10, and the
answers were compared.

| Commands | Now |
|---|---|
| `get` with `--prefix`, `--from-key`, `--limit`, `--rev`, `--order`, `--sort-by`, `--keys-only`, `--count-only` | as in etcd |
| `put` with `--prev-kv`, `--ignore-value`, `--ignore-lease`, `--lease`; `del` | as in etcd, for any bytes |
| `txn` | as in etcd |
| `watch` with `--prefix`, `--rev`, `--prev-kv`, `--progress-notify`, and `progress` | as in etcd |
| `lease grant`, `revoke`, `timetolive`, `list`, `keep-alive` | as in etcd, until a restart: see below |
| `lock`, `elect` | as in etcd: the client makes them out of leases and transactions |
| `compact` | as in etcd |
| `defrag` | answered; there are no pages to free, the keys are in memory |
| `endpoint health` | as in etcd |
| `endpoint status` | as in etcd, but the raft term is always 1, the raft index is the revision, and there is no quota |
| `endpoint hashkv` | the same hash as etcd for the same history |
| `alarm list`, `alarm disarm` | as in etcd; the server raises none itself |
| `snapshot save` | a file that `etcdutl snapshot status` and `restore` take, users and roles included |
| `member list` | the nodes in `cluster.json` |
| `member add`, `remove`, `update`, `promote` | refused: the nodes are those the cluster was made with |
| `move-leader` | refused, except to the node that leads already |
| `downgrade` | refused |
| `auth`, `user`, `role` | as in etcd; the key and the end of a permission are text in UTF-8, others are refused |

What is refused has the code `Unimplemented`.

## Kubernetes

`kube-apiserver` 1.34.2 runs on it with `--etcd-servers`, `--etcd-cafile`,
`--etcd-certfile` and `--etcd-keyfile`: it gets ready, lists in parts, watches and
compacts. It goes on after a restart of `cave-runtime`, after a `kill -9` as
well, with the same objects and versions.

## After a restart

Every key is there with its bytes, its revisions and its version. The leases are
not: a key that had one has none any more and stays until somebody deletes it.
That is so for the lock of `etcdctl lock` and for the events of Kubernetes.

## Several nodes

Where writes go through Raft, `put` and `del` of text do. The bridge cannot
carry more than that yet, so these are refused with `Unimplemented`: `txn`,
leases, `auth enable`, `--prev-kv` and its like, and keys or values that are no
text. A node that does not lead answers a write with `etcdserver: not leader`,
and reads what it has itself.

## The revisions

- One request is one revision, whatever it changes, and none if it changes
  nothing. This is so for the HTTP routes too.
- A compaction keeps the value every key had in its revision.
