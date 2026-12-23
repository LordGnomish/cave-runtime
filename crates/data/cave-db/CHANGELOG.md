# Changelog — cave-db

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- SQLite library: `rusqlite` 0.32.1 -> 0.44.0, which bundles SQLite 3.55.0
  instead of 3.46.0; RUSTSEC-2026-0459 does not apply to it. What
  `DiskStorage` stores, returns and refuses is unchanged, and so are the
  database files: a file of the earlier build opens as it is.
  `tests/disk_storage_pins.rs` states the behaviour. Two things a caller can
  notice:
  - `StorageError::Sqlite` holds the error type of `rusqlite` 0.44, so code
    that looks inside it needs that version;
  - stored text that is not UTF-8, which `DiskStorage` itself never writes,
    is refused as `rusqlite::Error::Utf8Error` ("invalid utf-8 sequence of
    ... at index 0"); before it was `FromSqlConversionFailure` ("Conversion
    error from type Text at index: 0, invalid utf-8 sequence of ...").

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
