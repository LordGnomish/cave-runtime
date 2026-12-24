# ADR-RUNTIME-AUTH-INTERFACE-001: what the rest of the program uses of cave-auth

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** cave-auth, the crates that use it, and the logins of cave-vault

## Context

[CONTRIBUTING.md](../../CONTRIBUTING.md#architectural-changes) asks for a record
before the public interface of a tier-1 module changes, and auth is one of them.
[#71][71], [#85][85], [#92][92] and [#95][95] changed it on 23 December 2026
without one: six public functions were removed, and the SCIM routes give other
answers. For these the record comes after the fact. For [#96][96], [#99][99] and
[#83][83], which are open, it comes first.

The interface was not written down in full anywhere. The README of cave-auth
named six items, and two of them are in the code. `lib.rs` has 39 public
modules; other crates use 13 of them (`main` at `40630148`), and none used one
of the six functions. cave-auth is not on crates.io.

The open pull requests raise two more questions: what the server does when a
provider such as Okta says over SCIM who has come and who has left, and who may
give which rights in the logins of cave-vault, whose passwords go through
cave-auth from #96 on.

How people sign in to the portal is decided in
[ADR-PORTAL-AUTH-001](ADR-PORTAL-AUTH-001.md): OpenID Connect with PKCE, by
cave-auth or an outside provider. That does not change here, and #83 has to
follow it.

## Decision

1. **The interface is the list below.** Other crates use these names of
   cave-auth and no others. The rest is internal and changes without a record,
   also where `lib.rs` makes it public.
2. **What is added** needs a line in the
   [changelog](../../crates/security/cave-auth/CHANGELOG.md) of cave-auth, and a
   place in the list if it has none. It needs no record of its own.
3. **What is removed, changes its meaning or refuses what it took before** needs
   a change of this record, merged first. The pull request then repairs every
   use in the workspace, leaves nothing in the place of the old name (gate 5),
   says in the changelog what a caller does now, and names the open pull
   requests that have to change. A repair under [SECURITY.md](../../SECURITY.md)
   goes in at once, and the record follows it.
4. **SCIM adds, changes, deactivates and removes people, and is no way to sign
   in.** It keeps `userName`, `active`, `name` and `emails`, and leaves out
   anything else without an error, because a provider sends all it knows.
   `active` is not required ([RFC 7643][rfc7643], section 8.7.1): a new user is
   active, and a PUT without it leaves a user as before.
5. **A SCIM request counts whole or not at all** ([RFC 7644][rfc7644], section
   3.5.2). If one value in it cannot be read, or it has more than 1000 of them,
   the answer is 400 and nothing has changed. That goes for a request that
   deactivates somebody too: the provider has to send it again.
6. **Groups of a provider give no right.** Which roles and which tenant somebody
   has is for cave-auth to say (ADR-PORTAL-AUTH-001, section 1). The `groups` of
   a user are read only (RFC 7643, section 4.1.2), and a PATCH of them is 400.
7. **There is one list of people.** SCIM changes the list that the sign-in
   reads. From #83 on, which lets people sign in, the program serves the SCIM
   routes only if that is so. Until then they keep their users in memory, and
   nobody signs in from there.
8. **The logins of the vault let nobody into the portal, and none gives
   `root`.** `userpass`, `approle`, `jwt`, `oidc` and `kubernetes` give a token
   of the vault, so ADR-PORTAL-AUTH-001 is not about them.
9. **Whoever writes a login of the vault gives only policies that their own
   token has,** or `default`. For others they need `sudo` on
   `auth/token/create`, as they do for a new token. That goes for users, roles,
   groups, passwords and the keys of a login.
10. **A token from a login of the vault ends 32 days after the sign-in at the
    latest,** also if nobody has set a time. Only an approle with a `period`
    goes on for as long as it is renewed.
11. **There is one kind of record of a password,** for people and for
    `userpass`: Argon2id with the parameters of [OWASP][owasp] (19 MiB, two
    passes, one lane), made and checked by `cave_auth::passwords`. The users of
    etcd keep bcrypt, because etcd has it so.

12. **`oauth_endpoints` and `keycloak` go to Keycloak 26.8.4,** measured beside
    a running server of that release. No name of the list goes away or gets
    another signature. What they answer changes:
    - Introspection says of an access token that it is active only to a client
      in its `aud`, and of a refresh token only to the client it was issued to.
      A client gets a list of audiences for its tokens. A public client gets
      403.
    - A wrong password is 400 `invalid_grant` and no longer 401. A wrong secret
      of a client stays 401.
    - The claim `session_state` of the tokens is `sid`. The answer of the token
      endpoint keeps `session_state`.
    - The answer of the authorization endpoint has `iss` ([RFC 9207][rfc9207]).
      A redirect address that has a parameter of that answer in it, like `code`
      or `state`, is refused, and so is a pushed request with a value of more
      than 4000 characters.
    - Tokens that were given back stay so after a restart, if the server has a
      folder for them.

    Each comes as a pull request of its own, with the comparison. A refresh
    token stays good for one use, which Keycloak has as an option.

### The interface

- `access` and `jwt_middleware`: for cave-runtime, cave-portal, and
  cave-dashboard with #83.
- `signing_key`, `local_token`, `registry_token` and `webhook_signature`: for
  cave-runtime.
- `auth_routes`, `admin_idp` and `admin_flows`: routes that cave-runtime serves.
  Until #83 `okta::scim_router` with `tokens::TokenStore` was one of them; it is
  one again when SCIM changes the list of the people (point 7).
- `auth_middleware::AuthContext`, `rbac::BindingScope` and `rbac::RoleBinding`:
  for cave-artifacts.
- `passwords`: for cave-vault with #96.
- `people`: for cave-runtime and cave-portal with #83.
- `pace`, `address`, `cookies`, and for OpenID Connect `oauth_endpoints`, `oidc`
  and `keycloak`: for cave-runtime with #83.

New names in the first four are `access::is_tenant` and
`registry_token::subject` (#96), and `okta::ScimEmail::kind`, which is `type` in
SCIM (#99). #83 changes what `jwt_middleware::token_of`, `auth_routes` and
`registry_token` do, and its changelog says how. `private_file` is a module of
cave-core that cave-auth passes on.

## Alternatives considered

- **All public modules are the interface.** Then a repair of the SAML code,
  which no other crate uses, would wait for a record.
- **The rest is private, so that the compiler keeps point 1.** The tests in
  `crates/security/cave-auth/tests` reach 12 more modules and would have to move
  into `src/`. It stays possible, one module at a time.
- **No SCIM, or a list of people in each module.** SCIM is how an outside
  provider says that somebody has left, and with one list it is enough to
  deactivate them once.
- **The vault as OpenBao 2.7.4 has it.** There the policies are compared when a
  token makes a token ([token_store.go][bao-token]), and not when somebody
  writes a login ([path_users.go][bao-users]). Who may give which policies would
  have two answers in one vault. That no login gives `root`
  ([request_handling.go][bao-request]) and the 32 days
  ([expiration.go][bao-lease]) are as in OpenBao.

## Consequences

### Positive

- The list says whether a change needs a record. #96 and #99 need no other one.

### Negative / accepted cost

- Some requests that were answered with 200 get 400, 403 or 422: those that
  points 5, 6, 8 and 9 refuse, and logins with a setting that the vault does not
  have. The changelogs of cave-auth and cave-vault say what a client changes.
- Point 9 differs from OpenBao on purpose. A program that writes logins with a
  token of few policies needs `sudo` on `auth/token/create` here.
- Each check of a password takes 19 MiB of memory while it runs.
- Point 12: a client that introspects tokens needs its name in their `aud`.
  Whoever reads `session_state` from a token reads `sid`.
- The list is kept by hand. Nothing in CI compares it with the code.

### Open questions

- For the owner: does point 9 stay, or does the vault follow OpenBao to the
  letter?

## Affected crates and rollout

This record goes in first. Then come #96 (cave-auth, cave-runtime, and
cave-vault, which gets cave-auth as a new dependency) and #99 (cave-auth), in
any order. After them comes #83, which corrects the list if its names have
changed by then. The tests of points 4 to 6 are in `tests/scim_user.rs` of
cave-auth (#99), those of points 9 to 11 in `tests/logins.rs` of cave-vault
(#96).

Point 12 goes in after #83 or before it. #83 changes the authorization endpoint
and its codes, so whichever comes second repairs both, and its own sign-in has
to take an answer with `iss`.

## Looked at again

- with #83, which has to keep point 7;
- when somebody outside of this repository uses cave-auth;
- when OpenBao changes who may write a login, or the 32 days;
- before v1.0 in any case.

[71]: https://github.com/LordGnomish/cave-runtime/pull/71
[83]: https://github.com/LordGnomish/cave-runtime/pull/83
[85]: https://github.com/LordGnomish/cave-runtime/pull/85
[92]: https://github.com/LordGnomish/cave-runtime/pull/92
[95]: https://github.com/LordGnomish/cave-runtime/pull/95
[96]: https://github.com/LordGnomish/cave-runtime/pull/96
[99]: https://github.com/LordGnomish/cave-runtime/pull/99
[rfc7643]: https://www.rfc-editor.org/rfc/rfc7643#section-8.7.1
[rfc7644]: https://www.rfc-editor.org/rfc/rfc7644#section-3.5.2
[rfc9207]: https://www.rfc-editor.org/rfc/rfc9207
[owasp]: https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html
[bao-token]: https://github.com/openbao/openbao/blob/v2.7.4/internal/vault/token_store.go#L4362-L4379
[bao-users]: https://github.com/openbao/openbao/blob/v2.7.4/internal/builtin/credential/userpass/path_users.go
[bao-request]: https://github.com/openbao/openbao/blob/v2.7.4/internal/vault/request_handling.go#L2215-L2218
[bao-lease]: https://github.com/openbao/openbao/blob/v2.7.4/internal/vault/expiration.go#L58
