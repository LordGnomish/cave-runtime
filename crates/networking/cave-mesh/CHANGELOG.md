# Changelog — cave-mesh

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `jsonwebtoken` 12. A header parameter that is not known is passed over,
  whatever its type is (RFC 7515 section 4); one that was no text was a reason
  to refuse the token before. An empty secret is no key for HMAC.
- The seven counters `cave_mesh_*_total` have their names: they were exported
  with `_total` twice.
- A token needs an `exp`, and one whose `nbf` has not come is refused.
- The key for HS256 tokens is the value of `CAVE_MESH_JWT_SECRET`, which has
  at least 32 bytes: with a shorter one the server does not start, and the
  message names the variable. Without it the mesh accepts no token, and the
  refusal says so.
- What an operator sees: `AuthEngine::authenticate_request` refuses every token
  for a workload with a `RequestAuthentication` until the variable is set to
  the key the issuer signs with. No route of `cave-runtime` calls it.
- `AuthEngine::default()` has no key, `AuthEngine::from_environment()` is
  new, and the field `hmac_secret` is gone.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
