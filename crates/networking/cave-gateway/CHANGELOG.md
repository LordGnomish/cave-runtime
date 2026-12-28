# Changelog — cave-gateway

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `jsonwebtoken` 12. A header parameter that is not known is passed over,
  whatever its type is (RFC 7515 section 4); one that was no text was a reason
  to refuse the token before. An empty secret is no key for HMAC.
- TLS agrees on keys with `X25519MLKEM768` if the client can. The provider of
  cryptography is the one of `cave_core::tls`.
- `kong_http_requests_total` has its name: it was exported with `_total` twice.
- A key of `key-auth` with `ttl: 0` has no end, as in Kong.
- `key-auth`, `basic-auth`, `hmac-auth` and `oauth2` compare what a request
  shows with the credentials in the store, and say whose it is to the plugins
  after them and to the service, as `jwt` does. `anonymous` names a consumer
  that has to be there. A route with one of them answers with 401 to every
  request whose key, password, signature or token is not in the store.
- `hmac-auth` needs a signed `Date` or `X-Date` within `clock_skew`, and with
  `validate_request_body` a signed `Digest`. `@request-target` has the query.
- `oauth2` takes tokens from the store with `global_credentials` only. The
  gateway has no endpoint that gives out tokens.
- `acl` needs a consumer: a request without one gets 401. It writes the
  groups to `X-Consumer-Groups`, unless `hide_groups_header` is set.
- `ip-restriction` looks at the address of the connection, and not at
  `X-Forwarded-For`. Behind another proxy that is the address of the proxy.
- The admin API answers with 400 to a plugin that does not exist, to settings
  that a plugin which decides who may pass does not have, and to a service,
  route or consumer that is not there. If a stored plugin does not exist or
  its settings cannot be read, requests get 500 and do not reach the service.
- Keys and user names of credentials belong to one consumer (409 for a second
  one) and go away with it. A `ttl` of a key is respected. Passwords are
  stored as a salted hash and are in no answer.
- The rest of a path after `strip_path` starts with a slash.
- Gravitee API: the `client_secret` of an application and the `api_key` of a
  subscription are in the answer that makes them, and `null` in all later ones.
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
