# Changelog — cave-trace

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The 404 for a trace names the tenant that was asked, and `X-Scope-OrgID`.
- A trace is known by its tenant and its ID, and every look-up is made for a
  tenant: the trace by its ID, and the names and values of tags as well.
  Whoever reads for the whole platform names the tenant in `X-Scope-OrgID`.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
