# Changelog — cave-hermes

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The test server that answers 503 reads the request first, so the answer
  arrives every time.
- SQLite library: `rusqlite` 0.32.1 -> 0.44.0, which bundles SQLite 3.55.0
  instead of 3.46.0; RUSTSEC-2026-0459 does not apply to it. What
  `SqliteStore` stores, returns and refuses is unchanged, and so are the
  database files: a file of the earlier build opens as it is.
  `tests/sqlite_store_pins.rs` states the behaviour. One message reads
  differently: stored text that is not UTF-8, which `SqliteStore` itself
  never writes, is refused with "sqlite: invalid utf-8 sequence of ... at
  index 2"; before it was "sqlite: Conversion error from type Text at index:
  2, invalid utf-8 sequence of ...".

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
