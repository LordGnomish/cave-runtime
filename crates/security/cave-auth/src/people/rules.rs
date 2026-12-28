// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a person can be called, which roles there are, and which password is
//! good enough.

use super::PeopleError;
use crate::access::{NO_TENANTS, Role};
use crate::passwords::{LONGEST, one_form};

/// NIST SP 800-63B-4, section 3.1.1.2: a password that is all somebody needs
/// has 15 characters or more. It also says to ask for no digits, capitals or
/// the like.
pub const LEAST_CHARACTERS: usize = 15;

fn invalid<T>(why: impl Into<String>) -> Result<T, PeopleError> {
    Err(PeopleError::Invalid(why.into()))
}

/// A name goes before the colon of `Authorization: Basic`, into addresses and
/// into the log.
pub fn name(name: &str) -> Result<(), PeopleError> {
    let good = |c: char| c.is_ascii_alphanumeric() || "._-@+".contains(c);
    let begins = name.starts_with(|c: char| c.is_ascii_alphanumeric());
    if name.len() > 64 || !begins || !name.chars().all(good) {
        return invalid(
            "a name has 1 to 64 letters, digits, or . _ - @ +, and begins with a letter or a digit",
        );
    }
    // The token in the data folder says it is of this one.
    match name.eq_ignore_ascii_case("local-admin") {
        true => invalid("the name local-admin is the server's own"),
        false => Ok(()),
    }
}

pub fn email(email: &str) -> Result<(), PeopleError> {
    match email.len() > 254 || email.chars().any(|c| c.is_control() || c.is_whitespace()) {
        true => invalid("this is not an address for mail"),
        false => Ok(()),
    }
}

/// The roles, each with one name and once. A role has several names, and the
/// pages show one.
pub fn roles(roles: &[String], tenant: Option<&str>) -> Result<Vec<String>, PeopleError> {
    if roles.is_empty() {
        return invalid(format!("a person has a role, one of {ROLES}"));
    }
    let mut kept: Vec<String> = vec![];
    for name in roles {
        let role = Role::named(name);
        match role {
            None => return invalid(format!("there is no role {name:?}, only {ROLES}")),
            Some(Role::TenantAdmin | Role::TenantDeveloper | Role::TenantViewer)
                if tenant.is_none() =>
            {
                return invalid(format!("the role {name} needs a tenant"));
            }
            Some(role) if !kept.iter().any(|name| name == role.name()) => {
                kept.push(role.name().into());
            }
            Some(_) => {}
        }
    }
    if let Some(name) = tenant.filter(|name| NO_TENANTS.contains(name)) {
        return invalid(format!(
            "{name} is no tenant: the logs and the traces keep under this name what is of none"
        ));
    }
    match tenant.is_none_or(is_tenant) {
        true => Ok(kept),
        false => invalid(
            "the name of a tenant has 1 to 63 small letters, digits or hyphens, and neither \
             begins nor ends with a hyphen",
        ),
    }
}

const ROLES: &str = "platform_admin, module_admin, developer, viewer, auditor, tenant_admin, \
                     tenant_developer, tenant_viewer";

/// Whether `text` is one piece, written twice or more; the last time it can break
/// off.
fn is_repeated(text: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    let again = |length: usize| text[length..] == text[..text.len() - length];
    (1..=text.len() / 2).any(again)
}

/// As `cave_kernel::ns::TenantId` has it.
fn is_tenant(name: &str) -> bool {
    let good = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let edges = name.bytes().next().is_some_and(good) && name.bytes().last().is_some_and(good);
    name.len() <= 63 && edges && name.bytes().all(|b| good(b) || b == b'-')
}

pub fn is_administrator(roles: &[String]) -> bool {
    let is = |name: &String| Role::named(name) == Some(Role::PlatformAdmin);
    roles.iter().any(is)
}

pub fn password(name: &str, password: &str) -> Result<(), PeopleError> {
    let form = one_form(password);
    if form.chars().count() < LEAST_CHARACTERS {
        return invalid(format!(
            "a password has {LEAST_CHARACTERS} characters or more, of any kind"
        ));
    }
    if password.len() > LONGEST {
        return invalid(format!("a password has at most {LONGEST} bytes"));
    }
    // The name alone, written as often as it takes, is the first one to try.
    let rest = form.to_lowercase().replace(&name.to_lowercase(), "");
    if !rest.chars().any(char::is_alphanumeric) {
        return invalid("a password is more than the name");
    }
    let known = include_str!("known_passwords.txt").lines();
    let mut known = known.filter(|line| !line.starts_with('#'));
    if known.any(|known| known == form.to_lowercase()) {
        return invalid(
            "many people have had this password, and it is among the first to be tried",
        );
    }
    match is_repeated(&form) {
        true => invalid("a password is more than the same again and again"),
        false => Ok(()),
    }
}
