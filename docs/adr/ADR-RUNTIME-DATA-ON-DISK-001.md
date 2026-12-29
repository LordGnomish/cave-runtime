# ADR-RUNTIME-DATA-ON-DISK-001: the files, and what an update does with them

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** every crate that writes into the data folder; today cave-runtime,
cave-etcd, cave-apiserver and cave-auth

## Context

Since 23 December 2026 a cluster has after a restart what it was told before:
the keys, users and roles of etcd ([#62][62], [#77][77]) and the objects of the
apiserver ([#58][58]). The key that signs tokens stays, too ([#59][59]).

The form of these files has changed five times since, with #58, #62, #77,
[#70][70] and [#93][93], and [#109][109] changes it again. Each of these pull
requests reads what the program before it has written, and some say why gate 5,
"No backwards-compat shims", lets them. Nothing tells somebody who has a cluster
what they can count on, nor somebody who changes a file what they have to do.

## Decision

1. **What has to stay is in one folder,** which `--data-dir` or `CAVE_DATA_DIR`
   names. A copy of it is a backup, also one that is made while the server runs.
2. **A program reads what every older one has written, and loses nothing of
   it.** The first start writes it anew in the form of today. Gate 5 is not
   about that: it leaves out ways for old kernels and old ciphers, which
   somebody can replace. Nobody can make lost data again.
3. **An older form is read in one place, at the start,** and nothing that runs
   later knows of it. A test does that with files that the older program itself
   has written: `tests/fixtures` of cave-runtime, `tests/old_files` of
   cave-apiserver.
4. **The code for an older form goes** with the second release after the one
   that brought the new form, or later. The changelog then says which release
   has to be started in between.
5. **An older program need not read what a newer one has written.** So a copy of
   the folder comes before an update, and whoever goes back starts the older
   program with the copy. The pull request that changes a form says so in the
   changelog of cave-runtime and in the [runbook][runbook].
6. **What cannot be read is never taken for empty.** The message names the file,
   and the file stays as it is. A store of etcd or of the apiserver ends the
   start; without the list of people nobody signs in ([#83][83]). What a start
   leaves out or cuts off goes into a file beside it, and the log says so
   ([#89][89]).
7. **Only the user of the server can read the folder.** The start of a cluster
   closes what it finds open and says so in the log. A `jwt.key` that others can
   read ends the start.
8. **A new form has a number,** at the beginning of the file as in
   `etcd/snapshot.bin`, or in each record as in `etcd/wal.log`. Then nobody has
   to tell forms apart by what is in them.

| In the folder | What it is | Form |
| --- | --- | --- |
| `jwt.key` | signs the tokens of the server | text |
| `local-admin-<address>-<port>.token` | a token for the administrator at this computer, a new one about every minute | text |
| `people.json` | the people who sign in, and their sessions | JSON |
| `first-admin.password` | the first password of `admin`, until the first sign-in | text |
| `cluster.json`, `pki/`, `kubeconfig/` | from `cluster init` | JSON, PEM |
| `manifests/`, `bootstrap-tokens.json` | from `cluster init` | YAML, JSON |
| `etcd/snapshot.bin` | keys, leases, users and roles | binary, form 1, 2 or 3 |
| `etcd/wal.log` | every change of a key or a lease | records, one after the other, each with the number of its kind |
| `apiserver/snapshot.json` | the objects | JSON |
| `apiserver/wal.log` | every change of an object | records of JSON |
| `raft/state.bin` | with several nodes: the vote and the log of this one | JSON |
| `*.kept-1`, `*.cut-1` … | what a start has set aside, see point 6 | as the file they are from |
| `join.yaml`, `master-ca.crt`, `kubelet/` | from `cluster join` | YAML, PEM |

With `--run-pods` ([#94][94]) come `kubelet/` and `network/` for the pods and
their addresses, and outside of this folder `/var/lib/cave` (`CAVE_ROOT_DIR`) for
containers and their layers.

## Alternatives considered

- **Gate 5 to the letter:** a file of an older form is not read. A cluster would
  have lost its data on 23 December, and more than once.
- **A command that changes the files,** which the operator runs before the
  update. Whoever forgets it has a server that does not start. A start cannot be
  forgotten.
- **The files of etcd** (bbolt, and a log in protobuf). `etcdutl` could read the
  folder itself. The manifest of cave-etcd leaves them out as another form of
  the same thing. `etcdctl snapshot save` makes a file that `etcdutl` restores,
  over port 2379.
- **A database such as SQLite** for all of it. That is a library in C on which
  the whole state would stand; [ADR-RUNTIME-LIBRARIES-001][libraries] asks for a
  record first.

## Consequences

- An update needs no step but the copy. That is what the first release with
  programs can promise.
- Each new form costs a reader for the old one, files of the older program for
  its test, and the copy that the operator makes.
- ADR-001 says that a control plane moves with the folder of etcd. It is the
  whole data folder that moves, because the objects of the apiserver are beside
  etcd.
- `etcd/wal.log` grows, and nothing makes it shorter yet. What can be missing
  after a `kill -9` is in the runbook.
- For the owner: is point 2 what gate 5 means? ADR-GOLDEN-003, which would say
  it, is not in the repository.

## Looked at again

- with the first release that has programs: from then on point 4 counts;
- when the nodes of a control plane share the objects of the apiserver.

[58]: https://github.com/LordGnomish/cave-runtime/pull/58
[59]: https://github.com/LordGnomish/cave-runtime/pull/59
[62]: https://github.com/LordGnomish/cave-runtime/pull/62
[70]: https://github.com/LordGnomish/cave-runtime/pull/70
[77]: https://github.com/LordGnomish/cave-runtime/pull/77
[83]: https://github.com/LordGnomish/cave-runtime/pull/83
[89]: https://github.com/LordGnomish/cave-runtime/pull/89
[93]: https://github.com/LordGnomish/cave-runtime/pull/93
[94]: https://github.com/LordGnomish/cave-runtime/pull/94
[109]: https://github.com/LordGnomish/cave-runtime/pull/109
[libraries]: ADR-RUNTIME-LIBRARIES-001.md
[runbook]: ../runbook/04-kubernetes-infrastructure.md#after-a-restart
