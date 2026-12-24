# Changelog — cave-ha

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- A leader answers a follower only when there is something new for it; an idle
  cluster sends heartbeats and nothing else. After a pre-vote without a
  majority a node waits a newly chosen time before it asks again.
- A heartbeat goes out whatever is still without an answer, so a node that was
  cut off catches up when it is back.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
