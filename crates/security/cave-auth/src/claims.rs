// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! JWT claims extraction — maps Okta and Keycloak tokens to CaveIdentity.

use cave_core::types::{CaveIdentity, CaveRole, TokenType};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// Raw JWT claims from the OIDC provider.
/// Supports both Okta (groups, custom claims) and Keycloak (realm_access.roles) formats.
#[derive(Debug, Serialize, Deserialize)]
pub struct RawClaims {
    /// IdP-specific subject (varies per provider)
    pub sub: String,
    /// Platform-generated stable UUID
    pub cave_uid: Option<String>,
    /// Tenant ID
    pub tenant_id: Option<String>,
    /// Environment
    pub env: Option<String>,
    /// User email
    pub email: Option<String>,
    /// Okta groups or Keycloak realm roles
    pub groups: Option<Vec<String>>,
    /// Keycloak realm_access.roles
    pub realm_access: Option<RealmAccess>,
    /// Okta custom authorization server scopes (space-separated)
    pub scp: Option<String>,
    /// Token expiry (Unix timestamp)
    pub exp: i64,
    /// Not valid before (Unix timestamp)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    /// Audience: a text, or a list of texts (RFC 7519 section 4.1.3)
    #[serde(deserialize_with = "audience")]
    pub aud: serde_json::Value,
    /// Issuer
    pub iss: String,
    /// The kind of token in Keycloak: `Bearer`, `ID`, `Refresh`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typ: Option<String>,
    /// The key the token is bound to (RFC 7800)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cnf: Option<serde_json::Value>,
}

/// How far the clock of the issuer may be ahead, in seconds.
const NBF_LEEWAY: i64 = 60;

/// Reads `aud`. A value of any other form is an error, as nothing can be
/// compared with it.
pub(crate) fn audience<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<serde_json::Value, D::Error> {
    use serde_json::Value;
    let aud = Value::deserialize(deserializer)?;
    let well_formed = match &aud {
        Value::String(_) => true,
        Value::Array(list) => !list.is_empty() && list.iter().all(Value::is_string),
        _ => false,
    };
    if well_formed {
        Ok(aud)
    } else {
        Err(serde::de::Error::custom(
            "aud is neither a text nor a list of texts",
        ))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RealmAccess {
    pub roles: Vec<String>,
}

impl RawClaims {
    /// Convert raw claims to canonical CaveIdentity.
    /// Handles both Okta (groups) and Keycloak (realm_access.roles) formats.
    ///
    /// The claims have to be the ones of an access token that is valid now
    /// and is used as a bearer token. A token with `cnf` is bound to a key
    /// (RFC 8705, RFC 9449); the layers of this crate do not ask for a
    /// proof of that key, so it is refused.
    pub fn to_identity(&self) -> Result<CaveIdentity, String> {
        if let Some(typ) = &self.typ {
            if !typ.eq_ignore_ascii_case("Bearer") {
                return Err("typ is not the one of an access token".to_string());
            }
        }
        if self.cnf.is_some() {
            return Err("the token is bound to a key, which is not supported".to_string());
        }
        if let Some(nbf) = self.nbf {
            if nbf > Utc::now().timestamp().saturating_add(NBF_LEEWAY) {
                return Err("the token is not valid yet".to_string());
            }
        }

        let cave_uid = self
            .cave_uid
            .as_ref()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("Missing or invalid cave_uid claim")?;

        let tenant_id = self
            .tenant_id
            .clone()
            .unwrap_or_else(|| "platform".to_string());

        let env = self.env.clone().unwrap_or_else(|| "prod".to_string());

        // Extract role strings from either Okta groups or Keycloak realm roles
        let group_strings: Vec<String> = if let Some(groups) = &self.groups {
            groups.clone()
        } else if let Some(realm) = &self.realm_access {
            realm.roles.clone()
        } else {
            vec![]
        };

        let roles: Vec<CaveRole> = group_strings
            .iter()
            .filter_map(|r| map_group_to_role(r.as_str()))
            .collect();

        let permissions = resolve_permissions(&roles, self.scp.as_deref());

        let exp = DateTime::<Utc>::from_timestamp(self.exp, 0).ok_or("Invalid exp timestamp")?;

        Ok(CaveIdentity {
            cave_uid,
            tenant_id,
            env,
            roles,
            exp,
            email: self.email.clone(),
            groups: group_strings,
            permissions,
            token_type: TokenType::Jwt,
        })
    }
}

/// Map an Okta group / Keycloak role name to a CaveRole.
fn map_group_to_role(name: &str) -> Option<CaveRole> {
    match name {
        "platform-admin" | "cave-platform-admin" | "CAVE_PLATFORM_ADMIN" => {
            Some(CaveRole::PlatformAdmin)
        }
        "platform-viewer" | "cave-platform-viewer" => Some(CaveRole::PlatformViewer),
        "tenant-admin" | "cave-tenant-admin" => Some(CaveRole::TenantAdmin),
        "module-admin" | "cave-module-admin" => Some(CaveRole::ModuleAdmin),
        "tenant-developer" | "cave-tenant-developer" | "developer" | "cave-developer" => {
            Some(CaveRole::TenantDeveloper)
        }
        "tenant-viewer" | "cave-tenant-viewer" => Some(CaveRole::TenantViewer),
        "auditor" | "cave-auditor" => Some(CaveRole::Auditor),
        _ => None,
    }
}

/// Resolve fine-grained permissions from roles + optional OAuth scopes.
/// This is the default resolver; the RBAC engine can add per-resource bindings on top.
pub(crate) fn resolve_permissions(roles: &[CaveRole], scp: Option<&str>) -> Vec<String> {
    let mut perms: Vec<String> = Vec::new();

    // Coarse permissions derived from role hierarchy
    for role in roles {
        match role {
            CaveRole::PlatformAdmin => {
                perms.push("*".to_string());
                return perms; // wildcard covers everything
            }
            CaveRole::TenantAdmin | CaveRole::ModuleAdmin => {
                for module in ALL_MODULES {
                    perms.push(format!("{module}:read"));
                    perms.push(format!("{module}:write"));
                    perms.push(format!("{module}:manage"));
                }
            }
            CaveRole::TenantDeveloper | CaveRole::Developer => {
                for module in ALL_MODULES {
                    perms.push(format!("{module}:read"));
                    perms.push(format!("{module}:write"));
                }
            }
            CaveRole::TenantViewer | CaveRole::PlatformViewer => {
                for module in ALL_MODULES {
                    perms.push(format!("{module}:read"));
                }
            }
            CaveRole::Auditor => {
                perms.push("cave-logs:read".to_string());
                perms.push("cave-auth:audit".to_string());
                perms.push("cave-vulns:read".to_string());
                perms.push("cave-incidents:read".to_string());
            }
        }
    }

    // Merge explicit OAuth scopes (e.g., "cave-flags:write cave-vulns:read")
    if let Some(scopes) = scp {
        for scope in scopes.split_whitespace() {
            let s = scope.to_string();
            if !perms.contains(&s) {
                perms.push(s);
            }
        }
    }

    perms.sort();
    perms.dedup();
    perms
}

/// All CAVE module slugs — used for bulk permission generation.
const ALL_MODULES: &[&str] = &[
    "cave-flags",
    "cave-secrets",
    "cave-lint",
    "cave-docs",
    "cave-status",
    "cave-changelog",
    "cave-certs",
    "cave-vulns",
    "cave-sbom",
    "cave-uptime",
    "cave-cost",
    "cave-sign",
    "cave-forensics",
    "cave-devlake",
    "cave-ai-obs",
    "cave-pii",
    "cave-incidents",
    "cave-chat",
    "cave-slo",
    "cave-alerts",
    "cave-profiler",
    "cave-registry",
    "cave-workflows",
    "cave-scan",
    "cave-portal",
    "cave-scaffold",
    "cave-chaos",
    "cave-policy",
    "cave-dast",
    "cave-backup",
    "cave-pam",
    "cave-logs",
    "cave-auth",
];

#[cfg(test)]
mod tests {
    use super::*;
    use cave_core::types::CaveRole;

    fn base_claims(cave_uid: &str) -> RawClaims {
        RawClaims {
            sub: "user-sub-123".to_string(),
            cave_uid: Some(cave_uid.to_string()),
            tenant_id: None,
            env: None,
            groups: None,
            realm_access: None,
            exp: 9999999999,
            nbf: None,
            typ: None,
            cnf: None,
            aud: serde_json::Value::String("cave-runtime".to_string()),
            iss: "https://auth.example.com".to_string(),
            email: None,
            scp: None,
        }
    }

    const VALID_UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

    #[test]
    fn test_okta_platform_admin_role() {
        let mut claims = base_claims(VALID_UUID);
        claims.groups = Some(vec!["platform-admin".to_string()]);
        let identity = claims.to_identity().expect("should parse");
        assert!(identity.roles.contains(&CaveRole::PlatformAdmin));
    }

    #[test]
    fn test_okta_tenant_admin_role() {
        let mut claims = base_claims(VALID_UUID);
        claims.groups = Some(vec!["tenant-admin".to_string()]);
        let identity = claims.to_identity().expect("should parse");
        assert!(identity.roles.contains(&CaveRole::TenantAdmin));
    }

    #[test]
    fn test_okta_tenant_developer_role() {
        let mut claims = base_claims(VALID_UUID);
        claims.groups = Some(vec!["tenant-developer".to_string()]);
        let identity = claims.to_identity().expect("should parse");
        assert!(identity.roles.contains(&CaveRole::TenantDeveloper));
    }

    #[test]
    fn test_keycloak_role_mapping() {
        let mut claims = base_claims(VALID_UUID);
        claims.realm_access = Some(RealmAccess {
            roles: vec!["cave-platform-admin".to_string()],
        });
        let identity = claims.to_identity().expect("should parse");
        assert!(identity.roles.contains(&CaveRole::PlatformAdmin));
    }

    #[test]
    fn test_valid_uuid_cave_uid() {
        let claims = base_claims(VALID_UUID);
        let result = claims.to_identity();
        assert!(result.is_ok());
    }

    #[test]
    fn test_invalid_uuid_cave_uid() {
        let claims = base_claims("not-a-uuid");
        let result = claims.to_identity();
        assert!(result.is_err());
    }

    #[test]
    fn test_empty_groups_no_roles() {
        let mut claims = base_claims(VALID_UUID);
        claims.groups = Some(vec![]);
        let identity = claims.to_identity().expect("should parse");
        assert!(identity.roles.is_empty());
    }
}
