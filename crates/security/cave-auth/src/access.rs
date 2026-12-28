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
pub(crate) use cave_rights::access::NO_TENANTS;
use cave_rights::access::{self as rights, Somebody};
pub use cave_rights::access::{Role, is_tenant};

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
        self.decided().is_for(claims.map(somebody).as_ref())
    }

    /// The same for [`cave_rights`], which knows no claims.
    fn decided(self) -> rights::Access {
        match self {
            Self::Everybody => rights::Access::Everybody,
            Self::SignedIn => rights::Access::SignedIn,
            Self::TenantReader => rights::Access::TenantReader,
            Self::TenantWriter => rights::Access::TenantWriter,
            Self::TenantAdmin => rights::Access::TenantAdmin,
            Self::Auditor => rights::Access::Auditor,
            Self::Reader => rights::Access::Reader,
            Self::Writer => rights::Access::Writer,
            Self::PlatformAdmin => rights::Access::PlatformAdmin,
        }
    }
}

fn somebody(claims: &JwtClaims) -> Somebody<'_> {
    Somebody {
        roles: &claims.roles,
        tenant: claims.tenant_id.as_deref(),
    }
}

/// The tenant that somebody is bound to who is let in with `access`: whoever may do
/// the same in the whole platform is bound to none, and may name one.
pub fn bound_to(claims: &JwtClaims, access: Access) -> Option<&str> {
    rights::bound_to(&somebody(claims), access.decided())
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
    fn only_who_may_do_it_everywhere_may_name_a_tenant() {
        let [reads, writes] = [Access::TenantReader, Access::TenantWriter];
        for (roles, access, expected) in [
            (&["tenant_admin"][..], writes, Some("acme")),
            (&["platform_admin"], writes, None),
            (&["viewer"], reads, None),
            // Whoever reads everywhere and writes in one tenant writes in that one.
            (&["viewer", "tenant_developer"], reads, None),
            (&["viewer", "tenant_developer"], writes, Some("acme")),
        ] {
            let claims = claims(roles, Some("acme"));
            assert_eq!(bound_to(&claims, access), expected, "{roles:?} {access:?}");
        }
        assert_eq!(bound_to(&claims(&[], None), reads), None);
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
            assert_eq!(bound_to(&claims, Access::TenantAdmin), None, "{name:?}");
        }
        // For the platform the name plays no part.
        assert_eq!(may(&["platform_admin"], Some("default")), ALL);
    }
}
