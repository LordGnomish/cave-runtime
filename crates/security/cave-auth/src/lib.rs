// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CAVE Auth — full enterprise authentication & authorization layer.
//!
//! ## What's included
//!
//! | Module | Responsibility |
//! |--------|---------------|
//! | [`jwks`] | JWKS fetching, caching, background rotation |
//! | [`claims`] | JWT claims → `CaveIdentity` mapping (Okta + Keycloak) |
//! | [`middleware`] | Original `CaveAuthLayer` (simple AuthN only, kept for compat) |
//! | [`auth_middleware`] | Full `AuthLayer` (Tower Layer): JWT + PAT + service tokens, `AuthContext`, `AuthCtx` extractor, `require_permission!` macro |
//! | [`access`] | Who may use a route: the roles a token names, and what each may do |
//! | [`registry_token`] | The tokens of the image registry (OCI distribution, Docker token authentication) |
//! | [`webhook_signature`] | Whether a webhook is from somebody who has the secret |
//! | [`rbac`] | Role-Based Access Control: `Role`, `RoleBinding`, `ResourcePolicy`, `RbacEngine` |
//! | [`abac`] | Attribute-Based Access Control: policy engine, OPA-compatible policy format |
//! | [`tokens`] | PAT + service-to-service token management |
//! | [`passwords`] | Stored passwords: Argon2id, brought up to date at a sign-in |
//! | [`pace`] | How fast somebody can try passwords |
//! | [`people`] | The people who use the server, on disk, and their sessions |
//! | [`signing_key`] | The key of the HS256 tokens the server signs and checks itself |
//! | [`local_token`] | The token the server keeps for the administrator at the same computer |
//! | [`private_file`] | Files that only their owner reads, from the moment they exist |
//! | [`audit`] | Structured audit logging of every auth decision |
//! | [`okta`] | Okta Authorization Server client, group sync, SCIM 2.0 handlers |

#[cfg(unix)]
pub use cave_core::private_file;

pub mod abac;
pub mod access;
pub mod address;
pub mod admin_flows;
pub mod admin_idp;
pub mod audit;
pub mod auth_middleware;
pub mod auth_routes;
pub(crate) mod checks;
pub mod claims;
pub mod cookies;
pub mod dpop;
pub mod email_listener;
pub mod jwe;
pub mod jwks;
pub mod jwt_middleware;
#[cfg(unix)]
pub(crate) mod kept_file;
pub mod kerberos;
pub mod keycloak;
pub mod ldap;
#[cfg(unix)]
pub mod local_token;
#[cfg(test)]
pub(crate) mod log_lines;
pub mod middleware;
pub mod oauth_endpoints;
pub mod oid4vc;
pub mod okta;
pub mod outside;
pub mod pace;
pub mod passwords;
#[cfg(unix)]
pub mod people;
pub mod persistence;
pub mod rbac;
pub mod registry_token;
pub mod saml;
pub mod signing_key;
pub mod somebody;
pub mod token_exchange;
pub mod tokens;
pub mod uma;
pub mod webhook_signature;
pub mod wsfed;

use cave_core::config::AuthProvider;

// ── Convenient re-exports for common usage ────────────────────────────────────

/// The full Tower `AuthLayer` — use this in production routers.
pub use auth_middleware::{AuthContext, AuthCtx, AuthLayer, AuthLayerConfig};

/// Original lightweight AuthLayer (AuthN only, no RBAC/ABAC).
pub use middleware::CaveAuthLayer;

// Additional auth modules
pub mod oidc;
pub mod pat;
pub mod scim;
pub(crate) mod scim_request;
pub mod session;
pub mod tenant;
pub mod token;
pub mod webauthn;
pub(crate) mod x509;

/// RBAC engine + models.
pub use rbac::{BindingScope, RbacEngine, ResourcePolicy, Role, RoleBinding};

/// ABAC policy engine + types.
pub use abac::{AbacPolicy, AbacPolicyEngine, PolicyDecision};

/// Token management.
pub use tokens::TokenStore;

/// Audit logger.
pub use audit::{AuditEvent, AuditLogger};

/// Okta client + SCIM router.
pub use okta::{OktaAuthServer, OktaAuthServerConfig};

// ─── Helpers ──────────────────────────────────────────────────────────────────

/// Determine the human-readable IdP name from config.
pub fn provider_name(provider: &AuthProvider) -> &'static str {
    match provider {
        AuthProvider::Okta => "Okta",
        AuthProvider::Keycloak => "Keycloak",
    }
}

/// Build an `AuthLayer` from environment variables — useful in tests and
/// when the full YAML config is not available.
///
/// Environment variables read:
/// - `OKTA_DOMAIN` — e.g. `https://company.okta.com`
/// - `OKTA_AUTH_SERVER_ID` — defaults to `"default"`
/// - `OKTA_AUDIENCE` — OAuth 2.0 audience
pub fn auth_layer_from_env() -> AuthLayer {
    let disabled = std::env::var("CAVE_AUTH_DISABLED")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);

    if disabled {
        tracing::warn!(
            "CAVE_AUTH_DISABLED=true — all requests run as platform-admin. NEVER use in production."
        );
        return AuthLayer::dev_bypass();
    }

    let domain = std::env::var("OKTA_DOMAIN").unwrap_or_default();
    let server_id = std::env::var("OKTA_AUTH_SERVER_ID").unwrap_or_else(|_| "default".to_string());
    let audience = std::env::var("OKTA_AUDIENCE").unwrap_or_default();

    AuthLayer::new(AuthLayerConfig {
        jwks_uri: format!("{domain}/oauth2/{server_id}/v1/keys"),
        audience,
        issuer: format!("{domain}/oauth2/{server_id}"),
    })
}
