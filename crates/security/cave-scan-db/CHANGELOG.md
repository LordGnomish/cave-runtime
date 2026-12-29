# Changelog — cave-scan-db

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The store is a SQLite file, `scan.sqlite` in its folder, in place of sled,
  whose last release is of 2021. `SledStore` is `SqliteStore`, and
  `DbError::Sled` is `DbError::Sqlite`. An advisory and its place in the index
  are written together or not at all. A folder that sled has written is not
  read; the feeds fill a new one.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
