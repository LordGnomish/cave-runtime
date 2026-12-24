# cave-auth

Comprehensive authentication and authorization subsystem for the cave-runtime sovereign Cloud OS.

## Status

This crate is currently in a pre-open-source-launch phase, with feature parity tracked against the internal reference implementation. It provides the foundational identity layer for multi-tenant operations within the cave-runtime ecosystem.

## Upstream

- (internal — no external upstream)

## Surface ported

- Full OIDC (OpenID Connect) compliance for standard authentication flows.
- Role-Based Access Control (RBAC) engine for hierarchical permission management.
- Attribute-Based Access Control (ABAC) engine for fine-grained policy evaluation.
- SCIM 2.0 integration for automated user provisioning and directory synchronization.
- Personal Access Token (PAT) generation, validation, and revocation mechanisms.
- Secure session management with configurable expiration and renewal policies.
- Multi-tenancy support ensuring strict isolation between tenant identities.
- Integration with Okta for enterprise-grade identity provider connectivity.
- Secure storage of credentials and secrets within the cave-runtime stack.
- Extensible middleware for intercepting and validating incoming authentication requests.

## Public API

Other crates use the names in the list of
[ADR-RUNTIME-AUTH-INTERFACE-001](../../../docs/adr/ADR-RUNTIME-AUTH-INTERFACE-001.md)
and no others.

## Tests

The crate includes comprehensive unit tests covering all authentication flows and authorization policies. Integration tests verify SCIM synchronization and OIDC token validation against mock providers.

## License

AGPL-3.0-or-later

## See also

- [cave-runtime](../../ops/cave-runtime)
- [cave-net](../../networking/cave-net)
- [cave-store](../../data/cave-store)
