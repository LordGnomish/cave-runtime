# Changelog — cave-apiserver

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- A namespaced resource can be listed for all namespaces, under the path
  without `namespaces/<name>` that Kubernetes has for it: `GET /api/v1/pods`,
  `GET /apis/apps/v1/deployments` and so on for the 20 of them. These paths
  were answered with 404.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
