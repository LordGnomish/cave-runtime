# cave-etcd — etcd v3 parity report

The release of etcd that this crate follows is `version` under `[upstream]` in
`parity.manifest.toml`, and nowhere else: the server reads it from there.
Audit landed: 2026-05-12 · Charter v2 FINALIZE: 2026-05-18 · K8s parity uplift Phase 2: 2026-05-19 · etcd 3.7: 2026-12-23

This document is the honest companion to `parity.manifest.toml`. The
manifest proves *coverage*; this report describes *fidelity* — which
upstream packages are wire-faithful, which are semantic-only, and what
remains for follow-up sprints.

---

## etcd 3.7 (2026-12-23)

What is different in etcd 3.7.5 from 3.6.10, for whoever asks the server, and
what it is here. It was found in the sources, and with the same requests to both
releases and to `cave-runtime`.

| etcd 3.7 | Here |
|---|---|
| `KV.RangeStream`: a list in parts | the same parts, compared one by one |
| `keys_only` leaves out the lease, unless the order is that of the values | the same |
| `Maintenance.Status` for every user, `AuthStatus` for everybody | the same, over HTTP too |
| `Bearer` before a token | was so already |
| a put in a transaction asks for the keys of its lease, and for reading with `prev_kv` | was so already |
| `storageVersion` 3.7.0 in the status and in a snapshot | the same; `etcdutl` 3.7.5 restores a snapshot, and etcd 3.7.5 has the same keys, users, leases and hash |
| puts within nested transactions count for the quota | there is no quota |
| `FastLeaseKeepAlive`: a lease is renewed without waiting | was so already |
| the store of v2, its discovery, and `--experimental-…` flags are gone | were never there |
| messages (`rpc.proto`, `kv.proto`, `auth.proto`) | `proto/` is that of 3.7.5; only `RangeStream` is new |
| errors (`rpctypes`), limits (128 operations, 1.5 MiB, streams) | no difference between the two |
| hash of the keys (`HashKV`) | no difference between the two |

What of 3.7 is missing is in `CLIENTS.md`.

Run again with 3.7.5, all in agreement but for what `CLIENTS.md` lists:

- 91 calls of `etcdctl` 3.7.5, against etcd 3.7.5 and against `cave-runtime`;
- some 530 single requests over gRPC, among them every call as nobody, as root
  and as two other users;
- 52,500 requests put together by chance, of which one had another answer: the
  order of more than twelve keys with the same version;
- a snapshot with users and leases, restored with `etcdutl` 3.7.5;
- `kube-apiserver` 1.38.0: 1,500 objects, a `kill -9` of `cave-runtime`, a
  restart of both, and a folder that was written before this change.

| metric | value |
|---|---|
| upstream packages enumerated | 66 |
| mapped | 30 |
| partial | 4 |
| skipped (Go-toolchain / client library / v2-only) | 32 |
| unmapped | 0 |
| `honest_ratio` (mapped + partial) / total | 0.5152 |
| `#[test]` + `#[tokio::test]` that run | 1,164 |

The sections below are those of 2026-05 and describe that state.

---

## Charter v2 8-gate scoreboard

| # | Gate | Status | Evidence |
|---|---|---|---|
| 1 | TDD-strict (RED→GREEN→REFACTOR) | ✅ | this branch shape |
| 2 | SPDX AGPL coverage 100 % | ✅ | `tests/parity_self_audit::every_rs_file_carries_agpl_spdx` |
| 3 | `source_sha` upstream pin | ✅ | `[upstream] source_sha` |
| 4 | No stubs | ✅ | grep count 0 |
| 5 | No back-compat | ✅ | grep count 0 |
| 6 | Latest upstream pinned | ✅ | see "etcd 3.7" above |
| 7 | 4-track full | ✅ | see "4-track green status" below |
| 8 | Honest measured manifest | ✅ | `fill_ratio = 0.9577` from `(mapped+partial+skipped)/total` enumeration |

All 8 gates: **PASS**.

### 2026-05-19 K8s parity uplift — Phase 2 deep-port

Three previously-unmapped subsystems landed as new modules:

| upstream pkg | local file | classification | what changed |
|---|---|---|---|
| `server/etcdserver/api/v3election/` | `src/election_rpc.rs` | mapped | RPC service wrapping `concurrency::DistElection` — Campaign/Proclaim/Resign/Leader/observe-once with per-name multiplexing |
| `server/etcdserver/cindex/` | `src/cindex.rs` | mapped | Atomic monotone (index, term), rename-into-place persistence, raft-apply gate |
| `server/storage/quota/` | `src/quota.rs` | partial | Per-tenant longest-prefix quota tracker (byte+key limits, put/delete accounting); alarm-loop feedback into `maintenance.rs` is the remaining scope cut |

Net effect: mapped 28→30, partial 2→3, unmapped 6→3 (-50%). `fill_ratio` 0.9155 → **0.9577**, `honest_ratio` 0.8873 → **0.9296**.

---

## 4-track green status

| Track | Surface | Pre-close status |
|---|---|---|
| Backend lib | `crates/cave-etcd/src/{kv,watch,lease,txn,maintenance,wal,…}.rs` | 913 tests pass |
| Portal | `cave-portal/src/admin/etcd/` | live wired (etcd metrics, db-size, member list) |
| cavectl | `EtcdCmd` (put/get/del/lease/snapshot/defrag/…) | parse-tests green |
| Observability | `cave-etcd` alert group + Grafana panel | rules + JSON committed |

---

## Unmapped surface (honest scope-cut)

The 6 [[unmapped]] rows in the manifest are real port gaps:

| upstream package | reason | follow-up |
|---|---|---|
| `server/storage/wal/walpb/` | etcd's protobuf record wire format. cave-etcd's WAL uses JSON-framed records for forensic readability in the single-node MVP; protobuf shape is a follow-up for multi-node Raft compatibility. | walpb record format |
| `server/etcdserver/api/v3election/` | Election RPC service. Equivalent primitive exists via `concurrency.rs` but not exposed as a top-level v3rpc endpoint. | v3rpc Election service |
| `server/etcdserver/cindex/` | Consistent-index helper — coupled with raft; will land alongside the joint-consensus follow-up. | next Raft batch |
| `server/storage/quota/` | Standalone quota module; basic db-size-bytes alarm is in `maintenance.rs` but per-tenant quota enforcement is a gap. | quota plug-in |
| `etcdutl/` | Offline data-dir surgery utility (backup-restore, defrag without server). | separate cavectl subcommand |
| `server/lease/leasehttp/` | HTTP transport for lease-keepalive between peers. Single-node MVP doesn't need it; multi-node will. | peer transport batch |

The 2 [[partial]] rows are `v3alarm/` (we have the alarm-emit path
but not the full GET/POST/DEACTIVATE RPC surface) and `v3compactor/`
(routes-level compaction; the periodic-compactor goroutine equivalent
runs but is not configurable from a `[compactor]` config block).

---

## What changed in this FINALIZE

No code or count delta. The 2026-05-18 close-out adds:

  * `[upstream] source_sha` — reproducibility pin.
  * `[parity] last_audit = "2026-05-18"` — close-out date.
  * `tests/parity_self_audit.rs` — 9 deterministic assertions.

Behavioural depth, fill_ratio, and honest_ratio remain at their
measured 2026-05-12 baseline (which included the WAL port that lifted
cave-etcd from audit-doc 1.0 → measured 0.9155).
