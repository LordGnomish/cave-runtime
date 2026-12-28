// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `/admin/people` — who can sign in to the server, and what they may do.
//!
//! What is on the page comes from the server, which also takes the forms.

use crate::admin::permission::RequestCtx;
use crate::admin::render::{escape, page_shell_full, table_of_the_server};
use cave_auth::people::{About, LEAST_CHARACTERS};

/// The roles there are, and what each may do ([`cave_auth::access`]).
const ROLES: [(&str, &str); 8] = [
    ("platform_admin", "everything"),
    ("module_admin", "reads and writes in the modules"),
    ("developer", "reads and writes in the modules"),
    ("viewer", "reads"),
    ("auditor", "reads logs, findings and incidents"),
    ("tenant_admin", "the pages, logs and traces of one tenant"),
    (
        "tenant_developer",
        "reads and writes logs and traces of one tenant",
    ),
    ("tenant_viewer", "reads logs and traces of one tenant"),
];

const FIELD: &str = "mt-1 block w-full rounded border-gray-300 dark:bg-zinc-800";
const BUTTON: &str = "px-3 py-1 rounded bg-blue-600 text-white";
const SMALL: &str = "text-blue-700 underline";
const DANGER: &str = "text-red-700 underline";

/// Something that went wrong, above a form.
pub fn problem(text: &str) -> String {
    format!(
        r#"<p role="alert" class="rounded border border-red-300 bg-red-50 px-4 py-3 mb-3 text-red-800">{}</p>"#,
        escape(text)
    )
}

fn role_boxes(has: &[String]) -> String {
    let one = |(name, may): &(&str, &str)| {
        let checked = match has.iter().any(|role| role.replace('-', "_") == *name) {
            true => " checked",
            false => "",
        };
        format!(
            r#"<label class="block text-sm"><input type="checkbox" name="role" value="{name}"{checked}> {name}: {may}</label>"#
        )
    };
    ROLES.iter().map(one).collect()
}

fn field(label: &str, name: &str, kind: &str, more: &str) -> String {
    format!(
        r#"<label class="block"><span class="block text-sm font-medium">{label}</span>
  <input class="{FIELD}" name="{name}" type="{kind}" {more}></label>"#
    )
}

fn new_password() -> String {
    let more = format!(r#"minlength="{LEAST_CHARACTERS}" autocomplete="new-password" required"#);
    let label = format!("Password, {LEAST_CHARACTERS} characters or more");
    field(&label, "password", "password", &more)
}

fn tenant(value: &str) -> String {
    let more = format!(r#"value="{}" autocomplete="off""#, escape(value));
    field("Tenant, for the tenant_ roles", "tenant", "text", &more)
}

/// A form for one person.
fn form(name: &str, what: &str, fields: &str, label: &str, class: &str) -> String {
    // The names have no character that means something in an address.
    format!(
        r#"<form method="post" action="/admin/people/{name}/{what}" class="my-2">{fields}<button type="submit" class="{class}">{label}</button></form>"#,
        name = escape(name),
    )
}

fn actions(person: &About) -> String {
    let button = |what: &str, label: &str, class: &str| form(&person.name, what, "", label, class);
    let roles = role_boxes(&person.roles) + &tenant(person.tenant.as_deref().unwrap_or_default());
    let (what, label) = match person.disabled {
        true => ("enable", "Let them sign in again"),
        false => ("disable", "Do not let them sign in"),
    };
    let forms = [
        form(&person.name, "roles", &roles, "Set the roles", BUTTON),
        form(
            &person.name,
            "password",
            &new_password(),
            "Set the password",
            BUTTON,
        ),
        button("end", "Sign them out everywhere", SMALL),
        match &person.account {
            Some(account) => {
                let label = format!("Take away their account at {}", escape(&account.issuer));
                button("unlink", &label, SMALL)
            }
            None => String::new(),
        },
        button(what, label, SMALL),
        button("remove", "Remove", DANGER),
    ];
    format!(
        r#"<details><summary class="cursor-pointer">Change</summary>{}</details>"#,
        forms.concat()
    )
}

/// The page, with what went wrong with the last form.
pub fn page(ctx: &RequestCtx, people: &[About], wrong: Option<&str>) -> String {
    let rows: Vec<Vec<String>> = (people.iter())
        .map(|person| {
            vec![
                escape(&person.name),
                escape(&person.email),
                escape(&person.roles.join(", ")),
                escape(person.tenant.as_deref().unwrap_or_default()),
                match person.disabled {
                    true => "disabled".into(),
                    false => "can sign in".into(),
                },
                person.sessions.to_string(),
                actions(person),
            ]
        })
        .collect();
    let headers = ["name", "mail", "roles", "tenant", "state", "sessions", ""];
    let name = field(
        "Name",
        "name",
        "text",
        r#"required maxlength="64" autocomplete="off""#,
    );
    let mail = field("Mail", "email", "email", r#"autocomplete="off""#);
    let body = format!(
        r#"{wrong}
<section class="mb-6">
  <p class="text-sm mb-3">These people can sign in to this server. A change of the roles or of the
  password signs the person out everywhere.</p>
  {table}
</section>
<section>
  <h2 class="text-lg font-semibold mb-2">Add a person</h2>
  <form method="post" action="/admin/people" class="space-y-3 max-w-lg">
    {name}{mail}
    <fieldset><legend class="text-sm font-medium">Roles</legend>{roles}</fieldset>
    {tenant}{password}
    <button type="submit" class="{BUTTON}">Add</button>
  </form>
</section>"#,
        wrong = wrong.map(problem).unwrap_or_default(),
        table = table_of_the_server(&headers, &rows, "Nobody can sign in yet."),
        roles = role_boxes(&[]),
        tenant = tenant(""),
        password = new_password(),
    );
    page_shell_full(ctx, "/admin/people", "People", &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cave_auth::access::Role;

    fn somebody(name: &str) -> About {
        About {
            name: name.into(),
            email: "\"><script>".into(),
            roles: vec!["tenant-admin".into()],
            tenant: Some("acme".into()),
            disabled: true,
            account: None,
            added: 0,
            sessions: 2,
        }
    }

    #[test]
    fn a_page_without_people_says_nothing_of_pages_that_are_not_connected() {
        let html = page(&RequestCtx::developer("acme", &[]), &[], None);
        assert!(!html.contains("not connected"));
        assert!(html.contains("Nobody can sign in yet."));
    }

    #[test]
    fn every_role_on_the_page_is_one_of_the_server() {
        for (name, _) in ROLES {
            assert!(Role::named(name).is_some(), "{name}");
        }
    }

    #[test]
    fn the_page_shows_a_person_and_escapes_what_is_theirs() {
        let ctx = RequestCtx::developer("acme", &[]);
        let html = page(&ctx, &[somebody("ada")], Some("<b>wrong</b>"));
        assert!(html.contains("&quot;&gt;&lt;script&gt;"));
        assert!(html.contains("&lt;b&gt;wrong"));
        assert!(html.contains(r#"action="/admin/people/ada/enable""#));
        assert!(!html.contains(r#"action="/admin/people/ada/disable""#));
        // The role is written with a hyphen here.
        assert!(html.contains(r#"value="tenant_admin" checked"#));
    }
}
