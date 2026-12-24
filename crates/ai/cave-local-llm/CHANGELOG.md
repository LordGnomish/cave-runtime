# Changelog — cave-local-llm

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The programs install the provider of `cave_core::tls` before their first
  connection, so that they agree on keys with `X25519MLKEM768` where they can.
- `read_crate_manifest`, and with it `cave-local-llm run`, finds a crate in
  `crates/<area>/<crate>`. It looked in `crates/<crate>` only, where no crate is
  since the workspace was grouped.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
