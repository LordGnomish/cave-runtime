# Changelog — cave-vault

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Every route checks the token in `X-Vault-Token` and asks its policies about
  the path and the method, before anything else happens. Without a token there
  are `sys/init`, `sys/unseal`, `sys/health`, `sys/seal-status`,
  `sys/seal-backends`, the logins, and `sys/wrapping/unwrap`, which takes the
  token of the wrapped answer. A sealed vault answers with 503, except for the
  first five. An operator whose clients use tokens with the policy `default`
  only has to write policies for what these clients do.
- A GET needs `read`, or `list` where the answer is a list of names; a POST or
  PUT needs `update`, or `create` for a new entry in `secret/`, `kv/data/` or
  `cubbyhole/`; a DELETE needs `delete`. `sys/seal`, `sys/audit`,
  `sys/auth/…`, `sys/leases/lookup`, `auth/token/accessors`,
  `auth/token/create-orphan` and `auth/token/revoke-orphan` need `sudo` too.
- Of all policies of a token the rule with the closest path decides, `deny`
  first. `+` stands for one name anywhere in a path. The parameters that a
  rule names are compared with the body. A rule with `min_wrapping_ttl` lets
  nothing through, because this server does not wrap its answers.
- A policy with an unknown capability, with something that is not a `path`
  block, or with values for a parameter is refused when it is written. The
  policy `default` has `cubbyhole/*` and `sys/wrapping/*`.
- The uses of a token are counted, and `bound_cidrs` is compared with the
  address of the client. Logins with `userpass` and `approle` give their
  bindings to the token. An expired token is not renewed.
- A token makes tokens with its own policies or fewer. More than that, an id,
  a `period` or no parent needs `sudo` on `auth/token/create`, and the policy
  `root` a token that has it.
- `sys/unseal` compares the key that the shares make with the one of this
  vault, does not count a share twice, and answers after a `reset`.
- Answers do not hold a secret that was put in: the password in the
  `connection_url` of a database, the key of a TOTP entry, a secret id that is
  looked up, the id of a token that is looked up by its accessor.
- The logins `jwt`, `oidc` and `kubernetes` check the signature, `exp` and
  `nbf` of the token with public keys from the configuration of the auth
  method: `jwt_validation_pubkeys` and `pem_keys`, both lists of PEM texts.
  `bound_issuer` and `jwt_supported_algs` are compared, and a token with an
  `aud` needs a `jwt` role that is bound to it. What is no public key is
  refused when it is configured.
- Roles for `jwt` and `oidc` take `bound_claims`, roles for `kubernetes` take
  `audience`, and a setting that a role or a configuration does not have is
  refused. A role of the type `jwt` needs `bound_audiences`, `bound_subject`
  or `bound_claims`; a role of the type `oidc` takes no bare token. A token
  without the `user_claim` of the role is refused.
- A login that fails answers 403, and `/v1/auth/kubernetes/config` shows
  whether a reviewer token is set instead of the token.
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
