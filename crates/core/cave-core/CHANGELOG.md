# Changelog — cave-core

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `secret_key`: where a key comes from that something is signed with. The
  value of a variable (at least 32 bytes, and the message for a shorter one
  names the variable), or else a file with 64 hexadecimal digits that the
  first start makes from the random source of the operating system, for its
  owner only. A file that others can read, that belongs to another user or
  that is damaged is refused, and never written to.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
