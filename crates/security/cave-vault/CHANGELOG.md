# Changelog — cave-vault

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The vault has everything in memory: after every start, that of an update as
  well, it is empty and has to be initialised.

  What an operator has to change:
  - Whoever writes logins (users, roles, groups, passwords, and the keys of
    `jwt`, `oidc` and `kubernetes`) needs the policies that these give, or
    `sudo` on `auth/token/create`. Otherwise the answer is 403, and with
    `RUST_LOG=cave_vault=debug` the log says which policy was missing.
  - No login gives `root`. A user or a role with it gets 400: give it a policy
    with the paths that it needs.
  - A program that only renews its token signs in again after `token_max_ttl`,
    or after 32 days without one. An approle with a `period` has no such end.
  - Revoking a token, the root token as well, ends the tokens that it has made.
    Those from `auth/token/create-orphan` go on, and those of logins too.
  - Settings that this server does not have are refused: with 400 in a policy
    (`min_wrapping_ttl`, `max_wrapping_ttl`, `pagination_limit`, `expiration`,
    `mfa_methods`, `control_group`, templates, `+*`), and with 422 in a user of
    `userpass` or a role of `approle` (`token_num_uses`, `password_hash` and
    others). Take them out of what you write.
- Whoever writes a user, a role or a group of a login gives it policies that
  their own token has. Others need `sudo` on `auth/token/create`, as a new token
  does. That goes for the password of a user as well, for the `role_id` of an
  approle, and for the keys of `jwt`, `oidc` and `kubernetes`, by the policies of
  the roles there are. No login gives `root`: it is refused with 400.
- Passwords of `userpass` are kept as Argon2id records (`cave_auth::passwords`).
  An empty password and one of more than 1024 octets are refused, and 503 asks to
  come again when too many are being checked.
- A token ends `explicit_max_ttl` or `token_max_ttl` after it was made, however
  often it is renewed, and after 32 days without one or at the latest, as in
  OpenBao. One with a period is renewed by it. The logins give their tokens
  `token_max_ttl` and the `period` of an approle.
- A token ends with its parent, also when that ends by its time, and
  `revoke-self` takes the children along. After `revoke-orphan` they go on
  without a parent.
- A renewal asks for the user or the role that a token is from: it has to be
  there, a user with the same policies, and the times are the ones of now.
- A secret id is destroyed through its own role only, is no wider than the role
  allows in `ttl`, `num_uses` and `cidr_list`, and is not found any more when it
  has ended.
- A policy that this server cannot keep is refused when it is written:
  `min_wrapping_ttl`, templates, `+*`, and settings it does not know.
- A refusal is one line in the log at the level `debug`, with the path, the
  policies and what was missing.
- Users of `userpass` and roles of `approle` refuse settings that they do not
  have, and take `policies` and `token_policies` alike. A rule of a policy about
  one of the names is about the other as well.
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
  rule names are compared with the body.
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
