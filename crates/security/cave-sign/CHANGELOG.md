# Changelog — cave-sign

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- P-256 library: `p256` 0.13.2 -> 0.14.0. The keys of `signature::Keypair`,
  what `signature::verify` accepts and refuses and the wording of its errors
  are unchanged; `tests/p256_pins.rs` states them with the key of RFC 6979
  A.2.5. `Keypair::sign` gives the same signature as before, except when the
  digest ECDSA works on is not below the order of P-256, which is so for one
  payload in 2^32: then the nonce is drawn from the digest modulo the order,
  as RFC 6979 section 3.2 has it, and the signature is another valid one.

- Ed25519 library: `ed25519-dalek` 2.2.0 -> 3.0.0. The keys and signatures
  of `signature::Keypair`, what `signature::verify` accepts and refuses and
  the wording of its errors are unchanged; `tests/ed25519_pins.rs` states
  them with the keys of RFC 8032 section 7.1.

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
