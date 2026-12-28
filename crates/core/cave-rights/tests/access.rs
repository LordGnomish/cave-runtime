// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `access` promises, for every choice of roles.

use cave_rights::access::{Access, NO_TENANTS, Role, Somebody, bound_to, is_tenant};

/// Each role: its name, whether it is one in a tenant, and what it is enough for
/// besides what is for everybody and for whoever is signed in.
const ROLES: [(Role, &str, bool, &[Access]); 8] = {
    use Access::*;
    [
        (
            Role::PlatformAdmin,
            "platform_admin",
            false,
            &[
                TenantReader,
                TenantWriter,
                TenantAdmin,
                Auditor,
                Reader,
                Writer,
                PlatformAdmin,
            ],
        ),
        (
            Role::ModuleAdmin,
            "module_admin",
            false,
            &[TenantReader, TenantWriter, Auditor, Reader, Writer],
        ),
        (
            Role::Developer,
            "developer",
            false,
            &[TenantReader, TenantWriter, Auditor, Reader, Writer],
        ),
        (
            Role::Viewer,
            "viewer",
            false,
            &[TenantReader, Auditor, Reader],
        ),
        (Role::Auditor, "auditor", false, &[Auditor]),
        (
            Role::TenantAdmin,
            "tenant_admin",
            true,
            &[TenantReader, TenantWriter, TenantAdmin],
        ),
        (
            Role::TenantDeveloper,
            "tenant_developer",
            true,
            &[TenantReader, TenantWriter],
        ),
        (Role::TenantViewer, "tenant_viewer", true, &[TenantReader]),
    ]
};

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

#[test]
fn every_choice_of_roles_with_and_without_a_tenant() {
    for bits in 0..1_usize << ROLES.len() {
        let chosen = || {
            (0..ROLES.len())
                .filter(|i| bits >> i & 1 == 1)
                .map(|i| &ROLES[i])
        };
        let mut roles: Vec<String> = chosen().map(|(_, name, ..)| name.to_string()).collect();
        // A name that is no role changes nothing.
        roles.push("operator".into());
        for tenant in [None, Some("acme"), Some("default"), Some("")] {
            let who = Somebody {
                roles: &roles,
                tenant,
            };
            let is_in_one = tenant == Some("acme");
            for access in ALL {
                let expected = matches!(access, Access::Everybody | Access::SignedIn)
                    || chosen().any(|(_, _, in_a_tenant, enough)| {
                        enough.contains(&access) && (is_in_one || !in_a_tenant)
                    });
                assert_eq!(access.is_for(Some(&who)), expected, "{access:?} {who:?}");
            }
            for access in ALL {
                let everywhere = match access {
                    Access::TenantWriter | Access::Writer => Access::Writer,
                    Access::TenantAdmin | Access::PlatformAdmin => Access::PlatformAdmin,
                    _ => Access::Reader,
                };
                let is_in_all = chosen().any(|(.., enough)| enough.contains(&everywhere));
                let expected = tenant.filter(|_| is_in_one && !is_in_all);
                assert_eq!(bound_to(&who, access), expected, "{access:?} {who:?}");
            }
            // Whoever is let in only by a role in a tenant is in that tenant.
            for access in [
                Access::TenantReader,
                Access::TenantWriter,
                Access::TenantAdmin,
            ] {
                let by_the_platform = chosen()
                    .any(|(_, _, in_a_tenant, enough)| !in_a_tenant && enough.contains(&access));
                if access.is_for(Some(&who)) && !by_the_platform {
                    assert_eq!(bound_to(&who, access), tenant, "{access:?} {who:?}");
                }
            }
        }
    }
    for access in ALL {
        assert_eq!(access.is_for(None), access == Access::Everybody);
    }
}

#[test]
fn a_role_has_its_names_and_no_others() {
    for (role, name, ..) in ROLES {
        assert_eq!(role.name(), name);
        let hyphens = name.replace('_', "-");
        for name in [
            name,
            &hyphens,
            &format!("cave-{hyphens}"),
            &format!("cave_{name}"),
        ] {
            assert_eq!(Role::named(name), Some(role), "{name}");
        }
        for name in [
            format!(" {name}"),
            format!("{name}s"),
            format!("cave-cave-{name}"),
            name[1..].into(),
            name.to_uppercase(),
        ] {
            assert_eq!(Role::named(&name), None, "{name}");
        }
    }
    assert_eq!(
        Role::named("CAVE_PLATFORM_ADMIN"),
        Some(Role::PlatformAdmin)
    );
    assert_eq!(Role::named("platform-viewer"), Some(Role::Viewer));
    assert_eq!(Role::named(""), None);
}

/// Every name of up to four letters, from letters of each sort.
#[test]
fn a_tenant_has_a_name_without_blanks_around_it() {
    const LETTERS: [char; 7] = ['a', '-', '\u{e4}', ' ', '\u{a0}', '\n', '\u{85}'];
    let is_blank = |letter: &char| LETTERS[3..].contains(letter);
    let is_control = |letter: &char| LETTERS[5..].contains(letter);
    let mut names = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..4 {
        let to = names.len();
        for i in from..to {
            for letter in LETTERS {
                let mut name = names[i].clone();
                name.push(letter);
                names.push(name);
            }
        }
        from = to;
    }
    let mut good = 0;
    for name in names {
        let ends = [name.first(), name.last()];
        let expected = ends.iter().all(|end| end.is_some_and(|end| !is_blank(end)))
            && !name.iter().any(is_control);
        let name: String = name.iter().collect();
        assert_eq!(is_tenant(&name), expected, "{name:?}");
        good += usize::from(expected);
    }
    assert!(good > 100);
    for name in NO_TENANTS {
        assert!(!is_tenant(name));
        assert!(is_tenant(&format!("{name}s")));
    }
}
