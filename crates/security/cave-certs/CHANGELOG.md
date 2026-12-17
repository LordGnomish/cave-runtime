# Changelog — cave-certs

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Ed25519 library: `ed25519-dalek` 2.2.0 -> 3.0.0. `pqc::HybridKeyPair`
  and `pqc::verify_dual` have the `SigningKey` and `VerifyingKey` of 3.0.0
  in their public fields and parameters. What they sign, accept and refuse
  is unchanged; `tests/ed25519_pins.rs` states it with the test vectors of
  RFC 8032 section 7.1.

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
