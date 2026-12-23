# Changelog — cave-kubelet

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- A pod that is given to a node runs there. `node::run` is the kubelet, and
  `docs/pods.md` says what it needs, what works and what does not yet. The
  program `cave-kubelet` is there to try it out. `cave-runtime` does not start it
  yet.
- `/api/kubelet` has no made-up pods any more. The calls that made, started,
  stopped and removed them answer 501, and the status is measured.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
