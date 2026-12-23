# Changelog — cave-vault

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The logins `jwt`, `oidc` and `kubernetes` check the signature, `exp` and
  `nbf` of the token with public keys from the configuration of the auth
  method: `jwt_validation_pubkeys` and `pem_keys`, both lists of PEM texts.
  `bound_issuer`, `bound_claims` and `jwt_supported_algs` count, and a token
  with an `aud` needs a role that is bound to it.
- The logins `ldap` and `cert` are refused: the server cannot ask a directory,
  and does not see the certificate of a client.
- What an operator sees: until the keys are set, these logins answer 400 with
  the name of the setting; a token that does not pass answers 403.
- The `rsa` dependency is gone from the manifest; no code of the crate
  used it.

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
