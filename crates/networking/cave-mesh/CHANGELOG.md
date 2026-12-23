# Changelog — cave-mesh

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The key for HS256 tokens is the value of `CAVE_MESH_JWT_SECRET`, which has
  at least 32 bytes: with a shorter one the server does not start, and the
  message names the variable. Without it the mesh accepts no token, and the
  refusal says so.
- What an operator sees: a workload with a `RequestAuthentication` refuses
  every token until the variable is set to the key its issuer signs with.
- `AuthEngine::default()` has no key, `AuthEngine::from_environment()` is
  new, and the field `hmac_secret` is gone.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
