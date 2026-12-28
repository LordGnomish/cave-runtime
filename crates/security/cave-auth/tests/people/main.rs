// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The people who use the server: what is kept of them, who is one of them,
//! and which of their sessions are good.
#![cfg(unix)]

mod accounts;
mod keeping;
mod sessions;

use cave_auth::people::{NewPerson, People};
use cave_auth::signing_key::{SigningKey, in_folder};
use std::path::Path;
use tempfile::TempDir;

pub const PASSWORD: &str = "a long enough password";
pub const ANOTHER: &str = "another password, as long";

/// The people of a new folder, with the first administrator among them.
pub async fn people(folder: &TempDir) -> People {
    People::open(folder.path()).await.unwrap().0
}

pub fn somebody(name: &str, role: &str) -> NewPerson {
    NewPerson {
        name: name.into(),
        email: format!("{name}@example.com"),
        roles: vec![role.into()],
        tenant: None,
        password: PASSWORD.into(),
    }
}

pub fn key(folder: &Path) -> SigningKey {
    in_folder(folder).unwrap().0
}
