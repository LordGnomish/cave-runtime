# Changelog — cave-auth

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `outside::Provider` is a provider elsewhere that people sign in at, from its
  document to the account.
- `people::People::link` gives a person an account at a provider elsewhere, by its
  issuer and its subject; `with_account` finds the person, and `unlink` ends the
  sessions as well.
- A start that finds a draft in the data folder waits for the lock for a second at
  most, also on a share whose server is away.
- The authorization endpoint is compared with Keycloak 26.8.4. An answer has
  `iss` where the request has an `Issuer`, and no cache keeps it. An address of a
  client with a parameter that the answer has, or with a fragment, is refused, and
  so is a `response_mode` other than `query`. The names of the PKCE methods are
  compared as they are written.
- `AuthorizationCodeStore::has_begun` and `begun_by` keep for ten minutes which
  session a code has begun, and whether the code came again. A code that nobody
  redeems goes with the next one that is issued after its time. A realm with `with_users` takes `S256` only. The
  scope of a code is empty when none was asked for.
- The authorization endpoint has a real page, `sign_in.html`, without a script.
  `OAuthEndpointsState::with_users` gives a realm other users than those of
  `UserStore`; one of them can have to change the password first. A redirect
  address at `127.0.0.1`, `[::1]` or `localhost` can have any port (RFC 8252,
  section 7.3), as in Keycloak.
- `oauth_endpoints::id_token` signs ID tokens with Ed25519, and has the key set
  and the discovery document of a realm.
- `cookies` encrypts what a browser keeps, and makes the token of a page.
- `people::People::go_on` moves the end of a session that is in use.
- `auth_routes::router` has `/api/auth/me` only. `/api/auth/token` is in
  `auth_routes::for_developers`.
- `jwt_middleware::token_of` reads the header `Authorization` and no cookie.
- `pace`: the addresses take turns with one try of each, and a network of IPv6
  with 56 bits counts as well.
- `people`: `anonymous`, `default` and `fake` are not taken as a tenant. A
  password that many people have had, or that is the same again and again, is
  refused. The list of the former is in `people/known_passwords.txt`, with its
  source. Changes wait for each other instead of a thread for each.
- `passwords` uses half of the processors at most, and
  `Passwords::with_records` shares them with other records. `Passwords::check`
  takes the place of `is_right`, and `UserStore::sign_in` that of
  `verify_password`: those two said that a password is wrong when too many
  waited for the check.
- What is kept in a file of the data folder waits ten seconds at most for others
  who change it, and a start removes the drafts that an ended process has left.
- `pace` makes later tries of a password wait longer, by the address and for
  everybody together, up to some seconds, and locks nobody out.
- `people` keeps the people who use the server in the data folder: name, address
  for mail, roles, tenant, the record of the password, disabled or not. The
  first start makes an administrator. `people::Gate` reads tokens and knows
  which sessions go on; the end of a session holds after a restart. `nix`,
  which was in the lock file, is a dependency of this crate now, for the lock
  on that file.
- `registry_token::issue` and `issue_refresh` take a `Somebody`, who is a person
  with a session or a program, and `allows` asks whether that goes on.
- `registry_token`: a token and a refresh token end with what somebody has
  signed in with, also when they are renewed.
- `webhook_signature::can_be_good` says by the headers alone that a request is
  not good.
- `token_exchange` follows Keycloak 26.8.4. A new token ends with the subject
  token at the latest. An access token is exchanged by a client in its `aud`, or
  by the one it was issued to; one that is bound to a key by that one alone,
  with a proof, and the new token is bound to the same key. A proof with a token
  that is bound to nothing binds the new one. A subject token is an access token
  or an assertion. An ID token is for the client that asks, and a JWT cannot be
  asked for. A client asks for the scopes that `ExchangePolicy::allow_scope` has
  given it, and for `openid`. An actor is the one that `may_act` of the subject
  token names, shows an access token for the client, and gets one; a subject
  token that names an actor is exchanged by nobody else. A
  `SubjectTokenVerifier` says all this in `VerifiedToken`, the caller names the
  key in `ExchangeRequest::proven_key`, and `ExchangeError::answer` has the
  status and the code of the answer.
- `tests/keycloak` has scripts that write down what a real Keycloak answers, and
  `tests/keycloak_answers.rs` compares it with this crate.
- `access::is_tenant` says whether a tenant can have a name, and
  `registry_token::subject` whose token of the registry it is.
- `access`: an empty `tenant_id`, one with blanks around it, and the reserved
  names `anonymous`, `default` and `fake` count as no tenant.
- `passwords` keeps passwords as Argon2id records (RFC 9106) with the
  parameters of OWASP, each with a salt of its own, and makes a record anew at
  a sign-in when the parameters have changed. `PasswordRecords` is the
  interface for a store on disk. A password has one form in Unicode (RFC 8265
  4.2.2). `keycloak::user::UserStore` uses it, and has `with_passwords`, `put`,
  `set_password`, which ends the sessions from before, and `sign_in`. When
  many wait for a check already, the answer is 503 and not the one for a wrong
  password. New dependency: `argon2`
  (RustCrypto, Apache-2.0 or MIT, pure Rust, Rust 1.85), because nothing in the
  workspace had a function for passwords.
- `tokens`: a personal token has the permissions that the roles of its owner
  allow, and a limited one those of its scopes among them and no role; what is
  on it is also the limit for bindings (`AuthContext::is_within_limits`,
  `RbacEngine::is_allowed_for`). A token is 32 random bytes and has nothing in
  common with its ID, and one that is over is not rotated.
  `TokenStore::in_folder` keeps the tokens in `tokens.json` of a folder, for
  several servers at once, so they and their end are there after a restart;
  `TokenStore::read` says who has a token in the form of a session. What
  changes a token returns a `Result` now, and the SCIM routes answer when the
  tokens of a user are revoked, or with 500;
  `set_roles` carries a change of roles over to tokens that are there. A
  service token has its scopes, and a role only with
  `create_service_token_with_role`.
- `keycloak::token_endpoint`: a confidential client authenticates for
  introspection (RFC 7662 2.1; the tests send its secret now), and a token is
  active while its realm, its client and its user are there and enabled and its
  session goes on. A session has one name, which any of its tokens ends it by,
  and a refresh token that comes a second time ends it (RFC 9700 4.14.2).
  `with_revocations` lets it ask the list of `oauth_endpoints::revoke`, where a
  token counts as given back for its own client, and a refresh token takes its
  session with it (RFC 7009 2.1). The
  test with a stored token has the user that the token is about now.
- `passwords`: `check` is the one question about a password, and says an error
  when the record cannot be read; the answer to a sign-in is 503 then.
  `UserStore::check_password` takes the place of `verify_password`.
- `tokens`: a read waits for nobody, and the last use of a token is noted a
  moment later, once for all requests that come together. A change waits ten
  seconds for another server and is an error after that. A token is good for
  `LONGEST_DAYS` at most, `list_pats` returns a `Result`, and entries go 30 days
  after their end in memory too. What a process has left that ended in the
  middle of a write is removed at the next start.
- `keycloak`: a user has the number of changes of the password (`changes`, in
  the place of `not_before`), and a session is of the number it began with. A
  logout ends the session of the refresh token and the one of `session_state`,
  also with a refresh token whose time is over.
- `oauth_endpoints::revoke` keeps a token that this server has given to the
  client (RFC 7009 2.1). `RevocationStore::revoke` ends a token for every
  client; `revoke_for` has the realm and the client.
- The SCIM routes read all that a user has here (`userName`, `active`, `name`,
  `emails` with their `type`) with names in small and capital letters, and a
  PATCH changes it (RFC 7644 3.5.2). The groups of a user are read only (RFC 7643
  4.1.2). A user without `active` is active, or as before. A request that cannot
  be read, or that has more than 1000 values, is 400 with the kind of 3.12 and is
  in the log, and a change that waits holds up no other request.
- `rbac`: `is_allowed_for` and `is_allowed_on_resource_for`, which know the
  limits of a token, are the questions of the engine; the two that take only the
  ID of a user are not public any more, and `effective_permissions` is gone.
- A file of tokens that is refused is read once and is in the log once, until it
  is another file or has other rights. One that cannot be opened is asked for
  again each time. A realm token is good until its `exp`, with nothing added.
- `IssuerKeys::new` makes the key of an issuer of credentials from a
  `cave_core::secret_key::SecretKey`, in the place of `IssuerKeys::test`.
- `signing_key` gets the key in the data folder from
  `cave_core::secret_key::in_file`, and `private_file` is the module of
  cave-core. What is taken and what is refused is the same.

- Checks of signatures, keys and the values around them. Where a check cannot
  be made in full, the function refuses and its documentation says so. New
  dependency: `ml-dsa` (RustCrypto, Apache-2.0 or MIT, pure Rust), for the
  ML-DSA-65 half of hybrid signatures; `zeroize`, `subtle` and `x509-parser`
  are named directly where the crate uses them.
  - Tokens: a key is taken from the JWKS by `kid`, `kty`, `use`, `key_ops`
    and `alg`, RSA keys have 2048 bits or more, and `crit`, `nbf`, `aud`,
    `iss` and `typ` are checked. A token bound to a key (`cnf`) is not taken
    as a bearer token. `OidcClient` verifies ID tokens when it has a key set.
  - DPoP proofs are verified with the key in their header; JWE has
    `decrypt_compact`; hybrid signatures are Ed25519 with ML-DSA-65 of FIPS
    204, and keys and signatures of earlier builds do not verify.
  - WebAuthn: `packed` attestation with certificates needs trust anchors
    (`verify_with_trust`); the statements of `tpm` and `android-key` are not
    supported and are refused.
  - `oauth_endpoints`: a confidential client authenticates with its secret
    for pushed requests, the device grant, CIBA and revocation, and addresses
    are compared whole. A public client sends a PKCE challenge, unless
    `pkce_optional` is set for it. An error in the parameters goes back to
    the client as a redirect. One of several polls for a device code or a
    CIBA request gets the token. `AuthorizationCodeStore::redeem` checks
    client, address and PKCE value, for an endpoint that does not exist yet;
    the list of revoked tokens is not asked by anything yet either.
  - `keycloak::token_endpoint`: the client authenticates for every grant and
    for a logout, a disabled client or user gets no token, and a refresh
    token is for its client and used once. `refresh_grant` and `logout` take
    the ID of the client.
  - Token exchange needs a `SubjectTokenVerifier`, and the subject and the
    actor are the ones it returns.
  - `AuthLayer` and `CaveAuthLayer` choose the key in the same way, and
    neither takes a token without an issuer and an audience to compare.
    Whoever waits for a key set gets the outcome of the fetch that runs.
  - SAML: `saml::web_sso::verify_response` and
    `SamlBroker::process_signed_response` verify a signed response and read
    only what the signature covers. Encrypted assertions are not supported.
    A document has limits for elements, attributes and namespaces.
  - Expectations of tests that changed, with the section: a session token
    before its `nbf` is refused (RFC 7519 4.1.5); a COSE RSA key of 1024 bits
    is refused (RFC 8812 2); DPoP proofs in tests are signed, and one with an
    access token states the thumbprint (RFC 9449 4.3); an RS256 proof has an
    RSA key (RFC 7518 3.1); a CIBA client authenticates (CIBA Core 7.1);
    token exchange names a verifier (RFC 8693 2.1); an LDAP bind has a
    password (RFC 4513 5.1.2); exclusive C14N declares a prefix where it is
    first used (Exclusive XML Canonicalization 3); in the password and
    refresh grants and for a logout the client sends its secret (RFC 6749
    4.3.2 and 6); an unknown `response_type` is answered with a redirect
    (RFC 6749 4.1.2.1); a public client sends a challenge (RFC 9700 2.1.1).

- `access` has the roles of the server, read by one function, and what each may
  do. `registry_token` has the tokens of the image registry, `webhook_signature`
  checks the signature of a webhook. `JwtClaims` can have a `tenant_id`, which
  `POST /api/auth/token` takes too. `jwt_middleware` also reads a token that is
  the password of `Authorization: Basic`.
- `private_file` is public, for other crates that write files with a secret, and
  has `close`, which takes a file or a folder away from everybody but its owner.
- `signing_key` is where the key of the HS256 tokens comes from, those of
  `auth_routes`, of `keycloak::token_endpoint` and of the portal of
  cave-runtime: `current()` has the key that the program chose with `load` and
  `install`, or else the value of `CAVE_JWT_SECRET`, as before. `load` makes a
  key of 32 random bytes in the data folder if there is none, and takes no
  secret below 32 bytes, no file that is damaged, open to other users or
  another user's, and no folder of another user. `for_dev_mode()` makes the key
  for developer mode from a key. `POST /api/auth/token` without any key is
  answered with 500; before, the request ended in a panic.
  `AuthLayer::dev_bypass` has no built-in key any more; nothing used it.
- `keycloak::token_endpoint` signs and checks the tokens of the realms with
  that key. Before, it had one in its source, so tokens from before are not
  taken any more. No program of this repository serves these routes yet.
- `local_token` keeps a token for the administrator at the same computer in the
  data folder, in a file for one address and one port, renews it, and takes the
  file away.
- `private_file` makes files with a secret for their owner only, and folders
  for them. It looks at the owner and the permissions of a new file before the
  secret is in it, because some file systems do not keep them.

- Elliptic curve libraries: `p256` 0.13.2 -> 0.14.0, `p384` 0.13.1 -> 0.14.0
  and `p521` 0.13.3 -> 0.14.1; the `crypto-bigint` they build on now is not
  one that RUSTSEC-2026-0387 applies to. What `webauthn::cose::verify`
  (ES256 keys), `jwe::key_agreement` (ECDH-ES+A256KW) and `saml::signature`
  (ECDSA keys) accept and refuse is unchanged, and so is the wording of
  their errors; `tests/ec_pins` states both with the values of RFC 6979
  A.2.5 to A.2.7 and RFC 7518 Appendix C. Two things that the library
  refused before and takes now go on being refused, by this crate: a SHA-256
  digest under a P-521 key, and a private key followed by a public key that
  is not whole octets. `EcdsaSigningKey`, `EcdsaVerifyingKey` and the two
  ECDH-ES functions hold and take the key types of 0.14. Behaviour that
  changed with the library, all of it in `saml::signing_ecdsa`:
  - A signature with a P-521 key is deterministic, as the ones with P-256
    and P-384 keys were already: the nonce is the one of RFC 6979 section
    3.2; before, it was a random number. Signatures made before are accepted
    as they were.
  - A P-256 key gives another signature, as valid as the one before, for a
    document whose digest, cut to 256 bits, is not below the order of the
    curve, which is so for one digest in 2^32: the nonce is drawn from the
    digest modulo the order, as RFC 6979 has it.
  - `EcdsaSigningKey::from_pkcs8_pem` refuses a private key whose inner
    structure (`ECPrivateKey`) names another curve than the outer one or has
    a second field for the curve, and one whose attributes are not a
    constructed field. It refuses a second field of attributes that stands
    in front of a public key or does not hold exactly one element of a type
    DER has. Before, these fields were not looked at.
  - The same function skips further fields behind the private key, as RFC
    5958 leaves room for them, and did so before. It now also skips a field
    with a tag number above 30, and a field with an element that has such a
    number or is a RELATIVE-OID or a GeneralString. Before, a key with one
    of these was refused, because the library did not know the tag. The key
    that is read is the one in the text in any case.
  - Some messages of the two PEM readers for a text they refuse. For a key
    of another curve or another algorithm they give the object identifier
    that stands in the key, before the expected one; for another label they
    say `expecting "BEGIN PUBLIC KEY"` or `expecting "BEGIN PRIVATE KEY"`,
    before without BEGIN; for a private key that is not a number from 1 to
    the order minus 1 they name the OCTET STRING, before the SEQUENCE; for a
    tag that does not belong where it stands they use other words; and the
    position "at DER byte ..." stands in other cases than before, or gives
    another number.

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
