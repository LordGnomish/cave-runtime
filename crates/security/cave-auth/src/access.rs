// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may use a route: the roles a token names, and what each may do.
//!
//! The names are those of [`crate::claims`], [`crate::rbac`] and the portal,
//! with a hyphen or an underscore. `platform_*`, `module_admin`, `developer`,
//! `viewer` and `auditor` are roles for the whole platform. `tenant_*` are
//! roles in the tenant that the token names, and without a tenant they give
//! nothing.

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
}
