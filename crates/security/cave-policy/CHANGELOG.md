# Changelog — cave-policy

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `verifyImages` calls an image `verified` only if a signature or an attestation
  of it has been checked, which this server cannot do yet. A rule with
  `attestors` or `attestations`, or one that is `required`, is therefore not
  met, also with `required: false` beside attestors. A rule for digests alone
  (`required: false`, no attestors) works as before, as does `audit`.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
