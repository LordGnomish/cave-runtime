# Changelog — cave-scheduler

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- What a pod without a node is told are the words of kube-scheduler 1.38: no
  more of claims, and which node others are asked to leave.
- The scheduler runs: `run::run(client, config, stop)` watches pods and nodes
  of an apiserver, decides as the default profile of kube-scheduler 1.36 does,
  binds, writes the condition and the event with the counted reasons, and
  preempts. `client` is the layer below it (informers, work queue, leader
  election with a gate in front of every write, events), which
  `cave-controller-manager` uses as well.
- A pod that waits for its volumes holds up no other. A connection that goes
  silent is given up after the time the watch was asked for. A key whose work
  panics is tried again. What the server refuses to list is a warning.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
