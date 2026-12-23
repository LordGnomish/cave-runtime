# Changelog — cave-auth

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- SQLite library: `rusqlite` 0.32.1 -> 0.44.0, which bundles SQLite 3.55.0
  instead of 3.46.0; RUSTSEC-2026-0459 does not apply to it. What
  `persistence::RdbmsBackend` stores, returns and refuses is unchanged, and
  so are the four migrations and the database files: a file of the earlier
  build opens as it is, and no migration runs again.
  `tests/rdbms_backend_pins.rs` states the behaviour. One message reads
  differently: stored text that is not UTF-8, which `RdbmsBackend` itself
  never writes, is refused with "rusqlite: invalid utf-8 sequence of ... at
  index 1"; before it was "rusqlite: Conversion error from type Text at
  index: 1, invalid utf-8 sequence of ...".

- Ed25519 library: `ed25519-dalek` 2.2.0 -> 3.0.0. What
  `webauthn::cose::verify` (EdDSA keys) and `oid4vc::vc::proof` accept and
  refuse is unchanged, and so is the wording of their errors;
  `tests/ed25519_pins.rs` and `tests/credential_proof_pins.rs` state both
  with the test vectors of RFC 8032 section 7.1. An error of the library
  now prints its reason only as its source; the two modules add it to
  their messages, so the messages read as before. The dependency no longer
  asks for the feature `rand_core`: the unit tests that generated keys
  with it build them from 32 random octets.

- Credential proofs (`oid4vc::vc::proof`): the text of a proof value after
  the Multibase header `u` is written and read in the base-64-url-no-pad
  alphabet (`-` and `_`), which is what the header stands for ("Controlled
  Identifiers v1.0", W3C, section 2.4). Before, it was the alphabet with
  `+` and `/`: a proof value written elsewhere was refused whenever its
  text had a `-` or a `_`, and a proof value written here was not
  base-64-url whenever its text had a `+` or a `/`. The 64 octets of the
  signature are the same as before. A proof value written by an earlier
  build is accepted only if its text has neither `+` nor `/`.

- RSA library: `rsa` 0.9.10 -> 0.10.0, which RUSTSEC-2023-0071 does not
  apply to; the ignore entries for it in `deny.toml` and
  `.cargo/audit.toml` are gone. `jwe::key_agreement::wrap_rsa_oaep` and
  `unwrap_rsa_oaep` keep their names and take the key types of 0.10
  (`rsa::PublicKey`, `rsa::PrivateKey`); `unwrap_rsa_oaep` now blinds the
  private-key operation with the system RNG. What they accept, refuse and
  return is unchanged. Behaviour that changed with the library, all of it
  in `webauthn::cose::verify` with an RS256 key:
  - a modulus of fewer than 1024 bits is refused ("modulus too small");
    before, a key of any length was used, and a missing or zero modulus
    was refused as "invalid modulus";
  - a signature of more than 1024 octets is refused when it is read
    ("RS256 sig: signature error"); before it was refused when it was
    compared with the modulus ("RS256 verify: ...");
  - an even public exponent of more than 64 bits is refused as "invalid
    exponent" and an exponent equal to the modulus as "invalid modulus";
    before both were refused as "public exponent too large".
  The longest modulus is 4096 bits as before; the limit is stated in
  `cose.rs` because the library's own default is 8192 bits now.

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
