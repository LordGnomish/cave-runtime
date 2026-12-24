// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who signs in at the authorization endpoint, when that is not up to the
//! store of the users.

use crate::address::Address;
use crate::somebody::Holder;
use async_trait::async_trait;
use axum::http::StatusCode;

/// What somebody has sent with the sign-in page.
pub struct Attempt<'a> {
    pub username: &'a str,
    pub password: &'a str,
    /// Another password for whoever has to change theirs.
    pub new_password: Option<&'a str>,
    pub from: Address,
}

/// What has come of it.
#[derive(Debug)]
pub enum Checked {
    Right {
        /// `sub`: the person, whatever their name is.
        sub: String,
        holder: Option<Holder>,
    },
    /// The password is right and has to be changed first. The text is what was
    /// wrong with the new one.
    ChangeIt(Option<String>),
    /// Why nobody is signed in, and after how many seconds to try again.
    No {
        status: StatusCode,
        text: String,
        again: Option<u64>,
    },
}

#[async_trait]
pub trait Users: Send + Sync {
    async fn check(&self, attempt: Attempt<'_>) -> Checked;

    /// More ways to sign in that the page shows above the form. `hidden` has
    /// the fields that each form of the page needs, and `state` is the one of the
    /// request.
    fn more(&self, hidden: &str, state: &str) -> String {
        let _ = (hidden, state);
        String::new()
    }
}
