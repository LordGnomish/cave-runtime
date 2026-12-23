// SPDX-License-Identifier: AGPL-3.0-or-later
// Source: keycloak/keycloak@v22.0.0 js/apps/account-ui/ (visual port, server-rendered Maud)
//
//! `/account/password` — Change password. Visual port of
//! `js/apps/account-ui/src/account-security/SigningIn.tsx` →
//! `UpdatePasswordPage` form (`currentPassword`, `newPassword`,
//! `confirmation`).

use super::{AccountError, account_chrome::render_account_nav_for, require_account_user};
use crate::admin::people::problem;
use crate::admin::permission::RequestCtx;
use crate::admin::render::{escape, page_shell_of};
use cave_auth::people::LEAST_CHARACTERS;

/// Why somebody is led to this page.
const FIRST: &str = r#"<p class="rounded border border-amber-300 bg-amber-50 px-4 py-3 mb-3">
  The server has made your password at its first start and written it into the file
  <code>first-admin.password</code> in its data folder. Choose one that only you know; the file
  goes away then.
</p>"#;

/// Password policy hints shown next to the input, with the settings of
/// Keycloak's `passwordPolicy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordPolicy {
    pub min_length: usize,
    pub require_digit: bool,
    pub require_upper: bool,
    pub require_lower: bool,
    pub require_special: bool,
}

impl PasswordPolicy {
    /// `length(8) digits(1) upperCase(1) lowerCase(1) specialChars(1)`, which
    /// is usual for a realm.
    pub fn defaults() -> Self {
        Self {
            min_length: 8,
            require_digit: true,
            require_upper: true,
            require_lower: true,
            require_special: true,
        }
    }
    /// What the server asks for, and refuses a password without.
    pub fn of_the_server() -> Self {
        Self {
            min_length: LEAST_CHARACTERS,
            require_digit: false,
            require_upper: false,
            require_lower: false,
            require_special: false,
        }
    }
    pub fn hints(&self) -> Vec<String> {
        let mut h = vec![format!("at least {} characters", self.min_length)];
        if self.require_upper {
            h.push("one upper-case letter".into());
        }
        if self.require_lower {
            h.push("one lower-case letter".into());
        }
        if self.require_digit {
            h.push("one digit".into());
        }
        if self.require_special {
            h.push("one special character".into());
        }
        h
    }
}

pub fn render(ctx: &RequestCtx) -> Result<String, AccountError> {
    require_account_user(ctx)?;
    Ok(page(ctx, false, None))
}

/// The page for whoever is signed in, with what went wrong with the last try.
/// `has_first` is for whoever has the password of the first start.
pub fn page(ctx: &RequestCtx, has_first: bool, wrong: Option<&str>) -> String {
    let policy = PasswordPolicy::of_the_server();
    let hints_html: String = policy
        .hints()
        .iter()
        .map(|h| format!("<li>{}</li>", escape(h)))
        .collect();
    let body = format!(
        r#"{nav}
{first}
{wrong}
<section>
  <h2 class="text-lg font-semibold mb-2">Signing in · Change password</h2>
  <p class="text-sm text-gray-600 mb-3">
    Update the password used to sign in to this account. You are signed out everywhere then,
    and sign in with the new one.
    Upstream: <a class="text-blue-700 underline" href="https://www.keycloak.org/documentation">Keycloak Account Console</a>.
  </p>
  <ul class="text-xs text-gray-600 dark:text-zinc-400 list-disc pl-5 mb-3">
    {hints}
  </ul>
  <form method="post" action="/account/password" class="space-y-3 max-w-lg" data-account-form="password">
    <label class="block">
      <span class="block text-sm font-medium text-gray-700 dark:text-zinc-300">Current password</span>
      <input class="mt-1 block w-full rounded border-gray-300 dark:bg-zinc-800" name="currentPassword" type="password" autocomplete="current-password" required>
    </label>
    <label class="block">
      <span class="block text-sm font-medium text-gray-700 dark:text-zinc-300">New password</span>
      <input class="mt-1 block w-full rounded border-gray-300 dark:bg-zinc-800" name="newPassword" type="password" minlength="{min}" autocomplete="new-password" required>
    </label>
    <label class="block">
      <span class="block text-sm font-medium text-gray-700 dark:text-zinc-300">Confirm new password</span>
      <input class="mt-1 block w-full rounded border-gray-300 dark:bg-zinc-800" name="confirmation" type="password" minlength="{min}" autocomplete="new-password" required>
    </label>
    <div class="pt-2 flex gap-2">
      <button type="submit" class="px-4 py-2 rounded bg-blue-600 text-white">Update password</button>
      <a href="/account/profile" class="px-4 py-2 rounded bg-gray-200 dark:bg-zinc-700">Cancel</a>
    </div>
  </form>
</section>"#,
        nav = render_account_nav_for(ctx.persona, "/account/password"),
        first = if has_first { FIRST } else { "" },
        wrong = wrong.map(problem).unwrap_or_default(),
        hints = hints_html,
        min = policy.min_length,
    );
    page_shell_of(ctx, "/account/password", "Password", &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::permission::{Permission, Persona, RequestCtx};

    fn user_ctx() -> RequestCtx {
        RequestCtx::developer_as(
            "acme",
            &[Permission::AuthSessionsRead],
            Persona::TenantAdmin,
        )
    }

    #[test]
    fn policy_defaults_match_keycloak_typical_settings() {
        let p = PasswordPolicy::defaults();
        assert_eq!(p.min_length, 8);
        assert!(p.require_digit);
        assert!(p.require_special);
    }

    #[test]
    fn hints_include_min_length_and_class_requirements() {
        let p = PasswordPolicy::defaults();
        let hints = p.hints();
        assert!(hints.iter().any(|h| h.contains("8")));
        assert!(hints.iter().any(|h| h.contains("digit")));
    }

    /// NIST SP 800-63B-4, section 3.1.1.2: the length, and no kinds of
    /// characters.
    #[test]
    fn the_page_asks_for_what_the_server_asks_for() {
        let hints = PasswordPolicy::of_the_server().hints();
        assert_eq!(hints, ["at least 15 characters"]);
    }

    #[test]
    fn the_page_says_what_was_wrong_to_whoever_is_signed_in() {
        let mut ctx = RequestCtx::developer_as("acme", &[], Persona::Anonymous);
        ctx.principal = "ada".into();
        let html = page(&ctx, false, Some("<wrong>"));
        assert!(html.contains("&lt;wrong&gt;"));
        assert!(html.contains(">ada<"));
        // Only the pages that are for everybody.
        assert!(html.contains("/account/sessions"));
        assert!(!html.contains("/account/applications"));
        assert!(!html.contains(r#"id="cave-sidebar""#));
    }

    #[test]
    fn render_blocks_anonymous() {
        let ctx = RequestCtx::developer_as("acme", &[], Persona::Anonymous);
        assert!(render(&ctx).is_err());
    }

    #[test]
    fn render_emits_three_password_fields() {
        let html = render(&user_ctx()).unwrap();
        assert!(html.contains(r#"name="currentPassword""#));
        assert!(html.contains(r#"name="newPassword""#));
        assert!(html.contains(r#"name="confirmation""#));
    }

    #[test]
    fn render_emits_policy_hints_list() {
        let html = render(&user_ctx()).unwrap();
        assert!(html.contains("at least 15 characters"));
    }

    #[test]
    fn render_password_inputs_carry_required_min_length() {
        let html = render(&user_ctx()).unwrap();
        assert!(html.contains(r#"minlength="15""#));
        assert!(html.contains(r#"type="password""#));
    }
}
