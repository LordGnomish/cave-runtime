# Changelog — cave-identity

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- X.509-SVIDs are certificates: the root signs the intermediate, and the
  intermediate signs a leaf with the SPIFFE ID as its only URI. `verify` checks
  every signature up to an authority of the bundle, the times, the SPIFFE ID
  and its trust domain, and that the leaf is not an authority. The entries for
  certificates in a bundle document have their key as `kty`, `crv`, `x`, `y`.
- `jwt_svid::verify` refuses a token whose `sub` is not a SPIFFE ID of the
  trust domain of the bundle, whose `nbf` has not come, whose `exp` is now,
  with another `typ` than `JWT` or `JOSE`, with a `crit`, or signed with a key
  that has ended. `aud` can be one text, and `typ` and `iat` can be missing:
  `JwtSvidClaims::iat` is an `Option`.
- An SVID ends with the key it is signed with at the latest, and none is
  issued with one that has ended.
- The keys of a server are P-256 key pairs from the random source of the
  operating system, and JWT-SVIDs are signed with ES256 as RFC 7518 has it:
  any library checks them with the published key set. The bundle and the key
  set have the coordinates of the key in `x` and `y`. The private key of an
  X.509-SVID is a new P-256 key.
- A key is named by its RFC 7638 thumbprint. `x` and `y` in the bundle are
  base64url without padding, keys of other types in a received bundle are left
  out, and the discovery document offers `ES256` alone.
- `CaKey` and `X509Svid` show no private key with `Debug` and cannot be
  serialized.
- What an operator sees: tokens from before the update, and from before a
  restart, are not accepted any more; workloads get new ones and relying
  parties the new bundle.
- The `p256` dependency is gone from the manifest; no code of the crate
  used it.

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
