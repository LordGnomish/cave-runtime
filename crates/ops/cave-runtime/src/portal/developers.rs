// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Developer mode: two users with passwords that everybody knows. It is there
//! with the cargo feature `developer-mode`, which no release has, and then with
//! `CAVE_DEV_MODE=true`.
//!
//!   * `admin@platform`   → role `platform_admin` (sees everything, all tenants)
//!   * `admin@tenant1`    → role `tenant_admin`   (scoped to tenant `tenant1`)
//!
//! They have no session at the server: the token is good until it ends, also
//! after they have signed out.

use super::auth::dev_mode_enabled;
use cave_auth::jwt_middleware::JwtClaims;
use chrono::Utc;

const LASTS: i64 = 8 * 60 * 60;

struct DevUser {
    username: &'static str,
    email: &'static str,
    password: &'static str,
    role: &'static str,
    tenant: Option<&'static str>,
}

const DEV_USERS: [DevUser; 2] = [
    DevUser {
        username: "admin@platform",
        email: "admin@platform.cave",
        password: "admin",
        role: "platform_admin",
        tenant: None,
    },
    DevUser {
        username: "admin@tenant1",
        email: "admin@tenant1.cave",
        password: "admin",
        role: "tenant_admin",
        tenant: Some("tenant1"),
    },
];

/// The buttons of the two users, for the sign-in page.
pub fn buttons(hidden: &str) -> String {
    include_str!("templates/developers.html").replace("<!-- hidden -->", hidden)
}

/// `sub` of the user with this name and this password.
pub fn sub(name: &str, password: &str) -> Option<&'static str> {
    let mut users = DEV_USERS.iter().filter(|_| dev_mode_enabled());
    let user = users.find(|user| user.username == name && user.password == password);
    user.map(|user| user.email)
}

/// What a session of a user says that begins now.
pub fn claims(sub: &str) -> Option<JwtClaims> {
    let mut users = DEV_USERS.iter().filter(|_| dev_mode_enabled());
    users.find(|user| user.email == sub).map(|user| JwtClaims {
        sub: user.email.into(),
        email: user.email.into(),
        roles: vec![user.role.into()],
        tenant_id: user.tenant.map(str::to_owned),
        exp: usize::try_from(Utc::now().timestamp() + LASTS).unwrap_or(0),
    })
}
