# Changelog — cave-controller-manager

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `kube` 5.3 and `k8s-openapi` 0.29, with the types of Kubernetes 1.37. The names
  of ReplicaSets and revisions stay as they are.
- Two functions that nobody called and that ended the program are gone:
  `endpointslice::place_topology_hints` and `service::sync_lb_attributes`.
- Where the server deletes what belongs to a deleted object itself, as
  cave-apiserver does and says in `/version`, the garbage collector and the
  namespace controller do not run.
- The controllers run: `run::run(client, config, stop)` holds a Lease and runs
  the garbage collector and the controllers for ReplicaSets, Deployments, Jobs,
  CronJobs, DaemonSets, StatefulSets, endpoint slices, namespaces, silent
  nodes, disruption budgets and quotas against an apiserver. `run::run_as`
  gives each controller a client of its own; `run::ROLES` are the ClusterRoles
  that one identity for all of them needs.
- An owner that is gone is remembered by its whole reference. After a long gap
  a CronJob starts one Job. A pod of a StatefulSet does not start on a claim
  that goes with its predecessor. A pod that a Job takes in is counted. Very
  long times are valid. A controller that ends by itself ends `run`.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
