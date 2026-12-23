# Changelog — cave-core

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `config::ServerConfig::default()` has the host `127.0.0.1`; it was `0.0.0.0`.
- `data_dir::find` names the data folder of a server, for `cave-runtime` and
  `cavectl`: the one that is given, `$CAVE_DATA_DIR` or `$HOME/.cave`.
  `data_dir::local_token` names the file there with the token for the server at
  one address and one port.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
