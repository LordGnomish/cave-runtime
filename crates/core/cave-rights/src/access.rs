// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What each role may do.
//!
//! The names have a hyphen or an underscore. `platform_*`, `module_admin`,
//! `developer`, `viewer` and `auditor` are roles for the whole platform.
//! `tenant_*` are roles in the tenant that somebody is in, and without a tenant
//! they give nothing. `anonymous`, `default` and `fake` are not names of a
//! tenant.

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
    ///
    /// Each role is known by its [`name`](Self::name), with a hyphen for each
    /// underscore if you like, and with `cave-` in front of it.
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

/// Whoever is signed in: the names of the roles, and the tenant.
#[derive(Debug, Clone, Copy)]
pub struct Somebody<'a> {
    pub roles: &'a [String],
    pub tenant: Option<&'a str>,
}

impl Access {
    /// True if and only if it is for everybody, or for whoever is signed in and
    /// `who` is, or one of the roles of `who` is enough.
    ///
    /// A role in a tenant gives nothing without a valid tenant, and nothing that
    /// is for the whole platform. A name that is no role gives nothing. `None`
    /// is nobody.
    pub fn is_for(self, who: Option<&Somebody>) -> bool {
        if self == Self::Everybody {
            return true;
        }
        let Some(who) = who else {
            return false;
        };
        let has_tenant = tenant_of(who).is_some();
        if self == Self::SignedIn {
            return true;
        }
        for name in who.roles {
            if Role::named(name).is_some_and(|role| self.is_for_role(role, has_tenant)) {
                return true;
            }
        }
        false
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
pub const NO_TENANTS: [&str; 3] = ["anonymous", "default", "fake"];

/// The tenant that somebody is in. An empty name, one with blanks around it or a
/// character that cannot be in a header, and a reserved one are none.
fn tenant_of<'a>(who: &Somebody<'a>) -> Option<&'a str> {
    who.tenant.filter(|name| is_tenant(name))
}

/// True if and only if a tenant can have this name: it is not empty and not one
/// of [`NO_TENANTS`], has no blank at its beginning or end, and no control
/// character.
pub fn is_tenant(name: &str) -> bool {
    if name.is_empty() || name.trim() != name {
        return false;
    }
    for letter in name.chars() {
        if letter.is_control() {
            return false;
        }
    }
    for reserved in NO_TENANTS {
        if name == reserved {
            return false;
        }
    }
    true
}

/// The tenant that somebody is bound to who is let in with `access`. Whoever is
/// bound to one gets that one and no other: it is the one they are in, and it is
/// valid. Whoever may do the same in the whole platform is bound to none, and may
/// name one.
///
/// So whoever reads in the whole platform and writes in one tenant writes in that
/// one, and reads in each.
pub fn bound_to<'a>(who: &Somebody<'a>, access: Access) -> Option<&'a str> {
    let in_all = match access {
        Access::TenantWriter | Access::Writer => Access::Writer,
        Access::TenantAdmin | Access::PlatformAdmin => Access::PlatformAdmin,
        Access::Everybody
        | Access::SignedIn
        | Access::TenantReader
        | Access::Auditor
        | Access::Reader => Access::Reader,
    };
    match in_all.is_for(Some(who)) {
        true => None,
        false => tenant_of(who),
    }
}
