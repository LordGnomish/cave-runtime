# Changelog — cave-gateway

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The `jwt` plugin decides on a token itself, as the plugin of Kong does: the
  claim `key_claim_name` finds the credential, the `alg` of the token has to
  be the algorithm of the credential, then the signature, `exp` and `nbf` are
  checked, and then the consumer is looked up. The service gets
  `X-Consumer-ID`, `X-Consumer-Username`, `X-Consumer-Custom-ID` and
  `X-Credential-Identifier` from the gateway alone, and the `acl` plugin the
  groups that the store has for the consumer.
- New settings: `claims_to_verify`, `maximum_expiration`, `run_on_preflight`,
  `secret_is_base64`, `anonymous` (the id or name of a consumer) and `realm`.
  New algorithms: `PS256`, `PS384`, `PS512` and `EdDSA`.
- The admin API refuses settings of the `jwt` plugin that it does not know or
  that have another shape (400), a credential whose key another one has (409),
  and one that can check nothing (400). Deleting a consumer deletes their `jwt`
  credentials.
- Plugins run in the order of Kong's priorities. `acl` comes after `jwt`.
- What an operator sees: on a route with the plugin every request needs a
  token of a credential under `/admin/v1/consumers/<name>/jwt`, and a route
  whose consumers have none answers 401. The answer to every refusal is
  `{"message": "Unauthorized"}`; the reason is in the log at the level `debug`.
- `PluginChain::new` and `JwtPlugin::new` take the store.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
