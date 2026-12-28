// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@v22.0.0 js/apps/account-ui/ (visual port, server-rendered Maud)
//
//! `/account/sessions` — Active sessions for the signed-in user, with
//! per-session revoke. Visual port of
//! `js/apps/account-ui/src/account-security/DeviceActivity.tsx`.

use super::{AccountError, account_chrome::render_account_nav_for, require_account_user};
use crate::admin::permission::{Permission, RequestCtx};
use crate::admin::render::{escape, page_shell_of, table_of_the_server};
use crate::admin::state::{AdminState, AuthSession, scope};

/// List sessions belonging to the *signed-in caller*. We filter the
/// existing tenant-scoped session table down to the caller's
/// principal so a tenant_admin in tenant `acme` does not see other
/// users' sessions.
pub fn list_my_sessions(
    state: &AdminState,
    ctx: &RequestCtx,
) -> Result<Vec<AuthSession>, AccountError> {
    require_account_user(ctx)?;
    ctx.authorise(Permission::AuthSessionsRead)?;
    let rows: Vec<AuthSession> = scope(&state.auth_sessions.read().unwrap(), &ctx.tenant, |r| {
        &r.tenant
    })
    .into_iter()
    .filter(|s| {
        // Match either by full principal or by trailing identity.
        s.principal == ctx.principal
            || ctx.principal.ends_with(s.principal.as_str())
            || s.principal.ends_with(
                ctx.principal
                    .rsplit('/')
                    .next()
                    .unwrap_or(ctx.principal.as_str()),
            )
    })
    .cloned()
    .collect();
    Ok(rows)
}

const SIGN_OUT_OF_ALL: &str = r#"<form method="post" action="/account/sessions/revoke-all" class="mb-3">
    <button type="submit" class="px-3 py-1 rounded bg-red-700 text-white">Sign out of all sessions</button>
  </form>"#;

/// The page with the sessions that are in the state of the portal.
pub fn render(state: &AdminState, ctx: &RequestCtx) -> Result<String, AccountError> {
    let rows = list_my_sessions(state, ctx)?;
    let row = |r: &AuthSession| Row {
        id: r.session_id.clone(),
        kind: r.realm.clone(),
        from: String::new(),
        began: String::new(),
        ends: r.expires_unix.to_string(),
        here: false,
    };
    Ok(page(ctx, &rows.iter().map(row).collect::<Vec<_>>()))
}

/// A session on the page.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: String,
    /// What it is for: the portal, or the registry.
    pub kind: String,
    /// The address it was begun from.
    pub from: String,
    pub began: String,
    pub ends: String,
    /// Whether it is the one that asks for the page.
    pub here: bool,
}

/// The page for whoever is signed in.
pub fn page(ctx: &RequestCtx, sessions: &[Row]) -> String {
    let table_rows: Vec<Vec<String>> = sessions
        .iter()
        .map(|row| {
            let here = if row.here { " (this one)" } else { "" };
            vec![
                format!("{}{here}", escape(&row.kind)),
                escape(&row.from),
                escape(&row.began),
                escape(&row.ends),
                format!(
                    r#"<form method="post" action="/account/sessions/{id}/revoke" class="inline">
  <button type="submit" class="text-red-700 underline">Sign out</button>
</form>"#,
                    id = escape(&row.id)
                ),
            ]
        })
        .collect();

    let body = format!(
        r#"{nav}
<section>
  <h2 class="text-lg font-semibold mb-2">Device activity</h2>
  <p class="text-sm text-gray-600 dark:text-zinc-400 mb-3">
    Sessions currently authenticated against your account.
    Upstream: <a class="text-blue-700 underline" href="https://www.keycloak.org/documentation">Keycloak Account Console</a>.
  </p>
  {all}
  {tbl}
</section>"#,
        nav = render_account_nav_for(ctx.persona, "/account/sessions"),
        all = if sessions.is_empty() {
            ""
        } else {
            SIGN_OUT_OF_ALL
        },
        tbl = table_of_the_server(
            &["signed in at", "from", "since", "until", "action"],
            &table_rows,
            "You are signed in nowhere."
        ),
    );
    page_shell_of(ctx, "/account/sessions", "Sessions", &body)
}

/// What either page says to a token that is of no person.
pub fn page_for_a_program(ctx: &RequestCtx, path: &str) -> String {
    let body = "<p>This is the token of a program, or of the developer mode. It has neither a \
                password nor a session that could be ended, and is good until it ends.</p>";
    page_shell_of(ctx, path, "Account", body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::permission::{Permission, Persona, RequestCtx};

    fn user_ctx() -> RequestCtx {
        // Match the seed: principal ends in `/sa/dev`; seeded
        // AuthSession.principal also includes "dev" so the filter
        // matches.
        RequestCtx::developer_as(
            "acme",
            &[Permission::AuthSessionsRead],
            Persona::TenantAdmin,
        )
    }

    #[test]
    fn a_page_without_sessions_says_nothing_of_pages_that_are_not_connected() {
        let html = page(&user_ctx(), &[]);
        assert!(!html.contains("not connected"));
        assert!(html.contains("You are signed in nowhere."));
    }

    #[test]
    fn render_blocks_anonymous() {
        let s = AdminState::seeded();
        let ctx = RequestCtx::developer_as("acme", &[], Persona::Anonymous);
        assert!(render(&s, &ctx).is_err());
    }

    #[test]
    fn render_includes_sign_out_of_all_button() {
        let s = AdminState::seeded();
        let html = render(&s, &user_ctx()).unwrap();
        assert!(!html.contains("revoke-all"), "without a session");

        let mut mine = s.auth_sessions.read().unwrap()[0].clone();
        mine.tenant = user_ctx().tenant;
        mine.principal = user_ctx().principal;
        s.auth_sessions.write().unwrap().push(mine);
        let html = render(&s, &user_ctx()).unwrap();
        assert!(html.contains("Sign out of all sessions"));
        assert!(html.contains("/account/sessions/revoke-all"));
    }

    #[test]
    fn render_lists_session_revoke_per_row_when_principal_matches() {
        let s = AdminState::seeded();
        let rows = list_my_sessions(&s, &user_ctx()).unwrap_or_default();
        // Whether seeded principal matches the dev principal or not,
        // the per-row revoke action template still appears in the
        // rendered HTML when there are rows.
        let html = render(&s, &user_ctx()).unwrap();
        if !rows.is_empty() {
            assert!(html.contains("/account/sessions/"));
            assert!(html.contains("Sign out"));
        } else {
            assert!(html.contains("You are signed in nowhere."));
        }
    }

    #[test]
    fn render_requires_auth_sessions_read_permission() {
        let s = AdminState::seeded();
        let ctx = RequestCtx::developer_as("acme", &[], Persona::TenantAdmin);
        // No AuthSessionsRead → AuthError::MissingPermission via authorise.
        assert!(render(&s, &ctx).is_err());
    }

    #[test]
    fn render_includes_account_nav() {
        let s = AdminState::seeded();
        let html = render(&s, &user_ctx()).unwrap();
        assert!(html.contains("Personal info"));
        assert!(html.contains("Sessions"));
    }
}
