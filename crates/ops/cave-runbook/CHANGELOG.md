# Changelog — cave-runbook

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Who approves or rejects a step is who is signed in, and only somebody on the
  list of approvers of the step; `decided_by` in the request does not count. An
  entry of the list is the name of a person, or `role:platform-admin` for
  everybody with that role. The built-in runbooks ask the administrators of the
  platform; they named teams, which nobody can sign in as. The server lets only
  administrators of the platform decide, so a person on the list has to be one.
- A run is started by who is signed in, too, and not by who `triggered_by` names.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
