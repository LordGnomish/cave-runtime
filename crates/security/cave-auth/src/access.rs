// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may use a route: the roles a token names, and what each may do.
//!
//! The names are those of [`crate::claims`], [`crate::rbac`] and the portal,
//! with a hyphen or an underscore. `platform_*`, `module_admin`, `developer`,
//! `viewer` and `auditor` are roles for the whole platform. `tenant_*` are
//! roles in the tenant that the token names, and without a tenant they give
//! nothing. `anonymous`, `default` and `fake` are not names of a tenant.

use crate::jwt_middleware::JwtClaims;

/// A role that means something to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    PlatformAdmin,
    /// Reads and writes in the modules, like a developer: a token does not say
    /// which module it is for.
    ModuleAdmin,
    Developer,
    Viewer,
    Auditor,
    TenantAdmin,
    TenantDeveloper,
    TenantViewer,
}

impl Role {
    /// The role with this name; `None` is a name that gives nothing.
    pub fn named(name: &str) -> Option<Self> {
        if name == "CAVE_PLATFORM_ADMIN" {
            return Some(Self::PlatformAdmin);
        }
        let name = name.replace('_', "-");
        Some(match name.strip_prefix("cave-").unwrap_or(&name) {
            "platform-admin" => Self::PlatformAdmin,
            "module-admin" => Self::ModuleAdmin,
            "developer" => Self::Developer,
            "platform-viewer" | "viewer" => Self::Viewer,
            "auditor" => Self::Auditor,
            "tenant-admin" => Self::TenantAdmin,
            "tenant-developer" => Self::TenantDeveloper,
            "tenant-viewer" => Self::TenantViewer,
            _ => return None,
        })
    }

    /// The one of its names that is written down.
    pub fn name(self) -> &'static str {
        match self {
            Self::PlatformAdmin => "platform_admin",
            Self::ModuleAdmin => "module_admin",
            Self::Developer => "developer",
            Self::Viewer => "viewer",
            Self::Auditor => "auditor",
            Self::TenantAdmin => "tenant_admin",
            Self::TenantDeveloper => "tenant_developer",
            Self::TenantViewer => "tenant_viewer",
        }
    }
}

/// Who may use a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Access {
    /// Everybody, without a token.
    Everybody,
    /// Whoever has a token that is good, with any role or none.
    SignedIn,
    /// Whoever reads in one tenant, and the readers of the platform.
    TenantReader,
    /// Whoever writes in one tenant, and the writers of the platform.
    TenantWriter,
    /// The administrator of a tenant, and the one of the platform.
    TenantAdmin,
    /// An auditor, and everybody who reads.
    Auditor,
    /// Whoever reads in the whole platform.
    Reader,
    /// Whoever writes in the modules of the platform.
    Writer,
    /// The administrator of the platform.
    PlatformAdmin,
}

impl Access {
    /// Whether one of the roles of `claims` is enough.
    pub fn is_for(self, claims: Option<&JwtClaims>) -> bool {
        if self == Self::Everybody {
            return true;
        }
        let Some(claims) = claims else {
            return false;
        };
        let has_tenant = tenant_of(claims).is_some();
        let mut roles = claims.roles.iter().filter_map(|name| Role::named(name));
        self == Self::SignedIn || roles.any(|role| self.is_for_role(role, has_tenant))
    }

    fn is_for_role(self, role: Role, has_tenant: bool) -> bool {
        use Role::*;
        let of_the_platform = match self {
            Self::Everybody | Self::SignedIn => return true,
            Self::PlatformAdmin | Self::TenantAdmin => role == PlatformAdmin,
            Self::Writer | Self::TenantWriter => {
                matches!(role, PlatformAdmin | ModuleAdmin | Developer)
            }
            Self::Reader | Self::TenantReader => {
                matches!(role, PlatformAdmin | ModuleAdmin | Developer | Viewer)
            }
            Self::Auditor => {
                matches!(
                    role,
                    PlatformAdmin | ModuleAdmin | Developer | Viewer | Auditor
                )
            }
        };
        let of_a_tenant = match self {
            Self::TenantAdmin => role == TenantAdmin,
            Self::TenantWriter => matches!(role, TenantAdmin | TenantDeveloper),
            Self::TenantReader => matches!(role, TenantAdmin | TenantDeveloper | TenantViewer),
            _ => false,
        };
        of_the_platform || (has_tenant && of_a_tenant)
    }
}

/// The names under which the logs, the traces and the metrics keep what is of
/// no tenant.
pub(crate) const NO_TENANTS: [&str; 3] = ["anonymous", "default", "fake"];

/// The tenant in the token. An empty name, one with blanks around it or a
/// character that cannot be in a header, and a reserved one are none.
fn tenant_of(claims: &JwtClaims) -> Option<&str> {
    claims.tenant_id.as_deref().filter(|name| is_tenant(name))
}

/// Whether a tenant can have this name.
pub fn is_tenant(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.chars().any(char::is_control)
        && !NO_TENANTS.contains(&name)
}

/// The tenant that somebody is bound to: whoever reads in the whole platform
/// is bound to none, and may name one.
pub fn bound_to(claims: &JwtClaims) -> Option<&str> {
    match Access::Reader.is_for(Some(claims)) {
        true => None,
        false => tenant_of(claims),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Access; 9] = [
        Access::Everybody,
        Access::SignedIn,
        Access::TenantReader,
        Access::TenantWriter,
        Access::TenantAdmin,
        Access::Auditor,
        Access::Reader,
        Access::Writer,
        Access::PlatformAdmin,
    ];

    fn claims(roles: &[&str], tenant: Option<&str>) -> JwtClaims {
        JwtClaims {
            sub: "somebody".into(),
            email: "somebody@example.com".into(),
            roles: roles.iter().map(|role| role.to_string()).collect(),
            tenant_id: tenant.map(str::to_owned),
            exp: 0,
        }
    }

    fn may(roles: &[&str], tenant: Option<&str>) -> Vec<Access> {
        let claims = claims(roles, tenant);
        let may = |access: &Access| access.is_for(Some(&claims));
        ALL.into_iter().filter(may).collect()
    }

    #[test]
    fn without_a_token_only_what_is_for_everybody() {
        let may: Vec<_> = ALL.into_iter().filter(|a| a.is_for(None)).collect();
        assert_eq!(may, [Access::Everybody]);
    }

    #[test]
    fn a_role_nobody_knows_is_no_role() {
        for roles in [&[][..], &["admin"], &["root", ""], &["Platform_Admin"]] {
            let may = may(roles, Some("acme"));
            assert_eq!(may, [Access::Everybody, Access::SignedIn], "{roles:?}");
        }
    }

    #[test]
    fn the_roles_of_the_platform() {
        for name in [
            "platform_admin",
            "platform-admin",
            "cave-platform-admin",
            "CAVE_PLATFORM_ADMIN",
        ] {
            assert_eq!(may(&[name], None), ALL, "{name}");
        }
        for name in ["developer", "module_admin"] {
            let not: Vec<_> = ALL
                .into_iter()
                .filter(|access| !may(&[name], None).contains(access))
                .collect();
            assert_eq!(not, [Access::TenantAdmin, Access::PlatformAdmin], "{name}");
        }
        for name in ["viewer", "platform-viewer"] {
            let expected = [
                Access::Everybody,
                Access::SignedIn,
                Access::TenantReader,
                Access::Auditor,
                Access::Reader,
            ];
            assert_eq!(may(&[name], None), expected, "{name}");
        }
        let expected = [Access::Everybody, Access::SignedIn, Access::Auditor];
        assert_eq!(may(&["auditor"], None), expected);
    }

    #[test]
    fn a_role_in_a_tenant_needs_the_tenant() {
        let signed_in = [Access::Everybody, Access::SignedIn];
        for (name, more) in [
            ("tenant_viewer", &ALL[2..3]),
            ("tenant-developer", &ALL[2..4]),
            ("tenant_admin", &ALL[2..5]),
        ] {
            assert_eq!(may(&[name], None), signed_in, "{name}");
            let expected = [&signed_in, more].concat();
            assert_eq!(may(&[name], Some("acme")), expected, "{name}");
        }
    }

    #[test]
    fn only_who_reads_everywhere_may_name_a_tenant() {
        assert_eq!(
            bound_to(&claims(&["tenant_admin"], Some("acme"))),
            Some("acme")
        );
        assert_eq!(bound_to(&claims(&["platform_admin"], Some("acme"))), None);
        assert_eq!(bound_to(&claims(&[], None)), None);
    }

    #[test]
    fn a_tenant_has_a_name_of_its_own() {
        for name in [
            "",
            " ",
            "\t",
            " acme",
            "acme ",
            "fake",
            "anonymous",
            "default",
            "a\nb",
        ] {
            let signed_in = [Access::Everybody, Access::SignedIn];
            assert_eq!(may(&["tenant_admin"], Some(name)), signed_in, "{name:?}");
            let claims = claims(&["tenant_admin"], Some(name));
            assert_eq!(bound_to(&claims), None, "{name:?}");
        }
        // For the platform the name plays no part.
        assert_eq!(may(&["platform_admin"], Some("default")), ALL);
    }
}
