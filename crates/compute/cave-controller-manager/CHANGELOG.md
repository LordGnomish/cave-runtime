# Changelog — cave-controller-manager

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The controllers run: `run::run(client, config, stop)` holds a Lease and runs
  the garbage collector and the controllers for ReplicaSets, Deployments, Jobs,
  CronJobs, DaemonSets, StatefulSets, endpoint slices, namespaces, silent
  nodes, disruption budgets and quotas against an apiserver. `run::run_as`
  gives each controller a client of its own; `run::ROLES` are the ClusterRoles
  that one identity for all of them needs.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
