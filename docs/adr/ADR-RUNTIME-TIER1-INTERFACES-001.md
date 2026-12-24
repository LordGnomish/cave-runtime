# ADR-RUNTIME-TIER1-INTERFACES-001: the interface of a tier-1 module

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** cave-apiserver, cave-etcd, cave-kubelet, cave-scheduler, cave-cri,
cave-net and cave-kernel. cave-auth has [a record of its
own](ADR-RUNTIME-AUTH-INTERFACE-001.md), which goes first.

## Context

[CONTRIBUTING.md](../../CONTRIBUTING.md#architectural-changes) asks for a record
before the public interface of one of these modules changes. It does not say
what belongs to that interface.

From 10 November to 24 December 2026, 18 pull requests changed public names of
the seven crates without a record (`main` at `da517923` and at `d64c1c8a`,
functions, types and constants in `src/`). There are 934 new ones, 23 are gone,
and 10 functions take or return something else.

Most of these names matter to nobody outside of their crate. The first six
crates have 190 public modules; other crates use 19 of them, and the crates' own
tests, which are in `tests/` and so outside, reach 78. None of the crates is on
crates.io.

## Decision

1. **The interface of a tier-1 module is two things.** One is what somebody
   outside of the program meets: ports, paths, fields, codes, options, variables
   and files. The other is the modules in the table, which other crates use. The
   rest is internal, also where it is public, and changes without a record.
2. **For what goes over the network, the upstream release in the manifest says
   what is right.** A change that brings an answer closer to it needs a test and
   a line in the changelog. Where an answer is another one on purpose, the page
   of the module says so: `CLIENTS.md` and `AUTH.md` of cave-etcd, and
   `containers.md`, `pods.md`, `pod-network.md` and `services-and-names.md` in
   `docs/`. For cave-apiserver it stands beside the recorded answer (`differs`).
3. **What is new** needs a line in the changelog, and a row or a word in the
   table when another crate begins to use it.
4. **A record comes first** when something in the table goes or changes its
   meaning, and when what somebody outside could do is refused from then on,
   unless the upstream refuses it as well. The pull request repairs every use in
   the workspace, leaves nothing in the place of the old name (gate 5), and says
   in the changelog what to do now.
5. **A record comes first, too,** for a new port and for a new way to say who
   somebody is ([ADR-RUNTIME-CLUSTER-PORTS-001][ports]). A new form of a file
   follows [ADR-RUNTIME-DATA-ON-DISK-001][data].
6. **What has changed since November is accepted.** Gone are
   `ResourceStore::upsert` ([#58][58]; `create`, `update` and
   `create_or_replace` are in its place), 16 functions of `cave_cri::runtime`
   ([#67][67]; it is `ContainerEngine` now), `assign_pod`, `start_pod`,
   `stop_pod` and `remove_pod` of cave-kubelet, whose paths answer 501 because
   pods come from the apiserver ([#73][73]), and two helpers for tests in
   cave-etcd ([#74][74]). Another crate, cave-runtime, used only the first,
   and #58 repaired that.

| `cave-…` | What other crates use | Who, `cave-…` | Open pull requests add |
| --- | --- | --- | --- |
| apiserver | `access`, `error`, `resources`, `store` | runtime | `default_roles` ([#94][94]), `api` ([#98][98]) |
| etcd | `models`, `raft_bridge`, `snap_db`, `store` | runtime, apiserver | |
| kubelet | | | `agent`, `node` ([#94][94]) |
| scheduler | `client`, and `run` | controller-manager | |
| cri | `auth`, `content`, `error`, `log_v2`, `models`, `monitor`, `oci_runtime`, `pod_sandbox`, `registry`, `runtime` | kubelet, runtime | `routes` ([#94][94]) |
| net | | | `dataplane`, `pod_network` ([#94][94]) |
| kernel | all but `http` and `retrypolicy` | 21 crates | |

Beside that cave-runtime calls `new_state` and `router` of the first six, which
serve their paths on port 8080.

## Alternatives considered

- **Every public name is the interface.** It would have been 18 records in six
  weeks, most of them about names that nobody else uses.
- **Whatever is not in the table is private,** so that the compiler keeps
  point 1. The tests in `tests/` would have to move into `src/`. It stays
  possible, one module at a time.
- **No record for these modules at all.** What a client of the ports sends would
  change without a word.

## Consequences

- Whoever changes a tier-1 module sees in one table whether a record is needed.
- The table is kept by hand; nothing in CI compares it with the code yet.
- Point 2 stands or falls with the upstream release that is followed. Where that
  is behind, an answer can be right by this record and old by gate 6.
- For the owner: is that what CONTRIBUTING.md means by "the public API surface"?
  If so, it gets a sentence that leads here.

## Looked at again

- when a crate of this repository goes to crates.io, or somebody outside uses
  one;
- before v1.0 in any case.

[58]: https://github.com/LordGnomish/cave-runtime/pull/58
[67]: https://github.com/LordGnomish/cave-runtime/pull/67
[73]: https://github.com/LordGnomish/cave-runtime/pull/73
[74]: https://github.com/LordGnomish/cave-runtime/pull/74
[94]: https://github.com/LordGnomish/cave-runtime/pull/94
[98]: https://github.com/LordGnomish/cave-runtime/pull/98
[data]: ADR-RUNTIME-DATA-ON-DISK-001.md
[ports]: ADR-RUNTIME-CLUSTER-PORTS-001.md
