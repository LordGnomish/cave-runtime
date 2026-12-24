# CAVE Runtime Architecture

## Overview

CAVE Runtime is a single Rust binary that boots an Internal Developer Platform (IDP) on port 8080. It reimplements 70+ upstream open-source tools as lightweight modules, each exposed via REST API and unified under JWT authentication.

## Design Principles

1. **Single binary, zero dependencies** — no Docker, no Kubernetes, no external databases required to boot
2. **Sovereign by default** — every component self-hosted, zero vendor lock-in
3. **Wire-compatible** — MongoDB (port 27017) and PostgreSQL (port 5432) wire protocols for native client compatibility
4. **Lazy initialization** — modules boot with mock pools when no database is configured
5. **Module isolation** — each cave-* crate owns its routes, state, and storage

## Binary Architecture

```
                    ┌─────────────────────────────────┐
                    │        cave-runtime (main)       │
                    │    axum 0.8 + tower middleware    │
                    │         JWT auth layer           │
                    ├─────────────────────────────────┤
                    │   /api/auth/*    (cave-auth)     │
                    │   /api/tracker/* (cave-tracker)  │
                    │   /api/registry/*(cave-registry)  │
                    │   /api/scan/*   (cave-scan)      │
                    │   /api/vault/*  (cave-vault)     │
                    │   /api/deploy/* (cave-deploy)    │
                    │   /api/flags/*  (cave-flags)     │
                    │   /portal/*     (cave-portal)    │
                    │   ... 70+ module routers ...     │
                    ├─────────────────────────────────┤
                    │  Wire Protocol Servers (tokio)   │
                    │  :27017 MongoDB (cave-docdb)     │
                    │  :5432  PostgreSQL (cave-rdbms)  │
                    └─────────────────────────────────┘
```

## Workspace Structure

```
cave-runtime/
├── crates/
│   ├── cave-runtime/     # Binary entry point, router assembly
│   ├── cave-auth/        # JWT middleware, OIDC, dev token
│   ├── cave-db/          # Database pool (CavePool, mock support)
│   ├── cave-core/        # Shared config, platform profile
│   ├── cave-tracker/     # Issue tracking (Jira/Linear reimpl)
│   ├── cave-registry/    # Container registry + scan pipeline
│   ├── cave-scan/        # SAST scanner (50 rules, 6 languages)
│   ├── cave-vault/       # Secrets management (OpenBao-compatible)
│   ├── cave-deploy/      # Deployment orchestration
│   ├── cave-flags/       # Feature flags (Unleash-compatible)
│   ├── cave-portal/      # Developer portal UI
│   ├── cave-pipelines/   # CI/CD pipeline engine
│   ├── cave-docdb/       # MongoDB wire protocol
│   ├── cave-rdbms/       # PostgreSQL wire protocol
│   ├── cave-crossplane/  # Infrastructure provisioning
│   └── ... (78 crates total)
├── docs/
│   └── adr/              # 123 Architecture Decision Records
├── .github/workflows/    # CI (cargo check + test + clippy)
└── Cargo.toml            # Workspace manifest
```

## Authentication Flow

The server listens on 127.0.0.1 unless `--bind` or `CAVE_BIND` names another
address. Every request goes through the front door
(`crates/ops/cave-runtime/src/front_door`) before a module sees it:
- `table.rs` says who may use which route, by the names of the routes and not
  by what is in the address. What is not in it is for the administrator of the
  platform. `tests/fixtures/routes.txt` is the list of all routes, made by a
  test that fails for a route nobody has decided about.
- `origin.rs` looks at which page a request is from (`Origin`, `Host`,
  `CAVE_ALLOWED_ORIGINS`) and sets the headers for the browser.
- `registry.rs` has the token challenge of the image registry.

Without a session or a token there are the rows of section 5 of
`docs/adr/ADR-PORTAL-AUTH-001.md`: `/`, which leads to the sign-in, `/auth/login`,
`/auth/callback`, `/auth/logout`, `/healthz`, `/readyz` and
`/.well-known/openid-configuration`. The endpoints of the realm that the last one
names, and `/service/token` of the image registry, look themselves at who asks.
The roles and what each may do are in `cave_auth::access`.

`src/sign_in/portal.rs` is the sign-in of the portal: OpenID Connect with an
authorization code and PKCE, at the realm `cave-runtime` in the same program,
whose users are the people in the data folder. `src/sign_in/session.rs` has the
two cookies: the session, encrypted with ChaCha20-Poly1305 under a key that is
another one every week, and the token that a page sends with every change.

JWT tokens use HS256. Claims include `sub`, `email`, `roles`, `exp`, and for the
roles in a tenant `tenant_id`. One key
signs and checks all of them, and the tokens of the realms in
`cave_auth::keycloak` as well; every place that does gets it from
`cave_auth::signing_key::current()`. The tokens of service accounts, and those
that the gateway and the mesh check for the services behind them, are other
tokens with other keys.

The key is the value of `CAVE_JWT_SECRET` (at least 32 bytes, RFC 7518 section
3.2), or else the file `jwt.key` in the data folder, which the first start
makes. The data folder is `--data-dir`, `$CAVE_DATA_DIR` or `$HOME/.cave`. It
has to belong to the user the server runs as, or to root, and a file with a
secret has to be that user's own and closed to everybody else:
`cave_auth::private_file` looks before the secret is in it.

Who gets a token:
- The administrator at the same computer: while the server runs it keeps a
  token with the role `platform_admin` beside the key. It is for one address
  and one port, and the file is named for them:
  `local-admin-127.0.0.1-8080.token`. There is one when the server listens on
  a loopback address or on all addresses. The token is good for two minutes
  and renewed when half of that is over, and the server takes the file away
  when it ends by SIGINT or SIGTERM. `cavectl` sends it to that address and
  that port only.
- With `CAVE_DEV_MODE=true`, in a program that is built with the feature
  `developer-mode`, everyone:
  `POST /api/auth/token` signs a token for any name and any role without a
  password, and the sign-in page takes the two users that are shown on it.
  In this mode the key is another one, made from the one above, so that what
  it gives out does not count after a start without it.

## Module Pattern

Each module follows the same pattern:

```rust
// State initialization
let state = cave_module::ModuleState::default(); // uses CavePool::mock() if no DB

// Router creation
let router = cave_module::router(state);

// Merged into main app
let app = Router::new()
    .merge(router)
    .layer(auth_middleware);
```

## Wire Protocols

- **cave-docdb**: MongoDB OP_MSG (opcode 2013) on port 27017. Supports `find`, `insert`, `aggregate`, `createIndexes`.
- **cave-rdbms**: PostgreSQL v3 wire protocol on port 5432. Supports simple query, extended query, transactions.

## Related Documents

- [ADR Index](./docs/adr/README.md) — 123 Architecture Decision Records
- [CONTRIBUTING.md](./CONTRIBUTING.md) — How to contribute
