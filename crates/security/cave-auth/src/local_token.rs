// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The token for the administrator at this computer.
//!
//! Whoever can read the files of the user the server runs as has the signing
//! key, and with it everything a token can give. So the server keeps a token
//! beside the key, where `cavectl` finds it. It is good for a limited time,
//! and there is always a good one while the server runs.

use crate::jwt_middleware::JwtClaims;
use crate::private_file;
use crate::signing_key::SigningKey;
use cave_core::data_dir;
use chrono::Utc;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The token, and the file it is in.
pub struct LocalToken {
    key: SigningKey,
    file: PathBuf,
    /// In seconds, like the times below.
    lifetime: i64,
    /// When the token in the file ends, once this has written one.
    ends: Option<i64>,
}

impl LocalToken {
    /// A token in the data folder `folder`, signed with `key`, each good for
    /// `lifetime`. Nothing is written yet.
    pub fn new(key: SigningKey, folder: &Path, lifetime: Duration) -> Self {
        Self {
            key,
            file: folder.join(data_dir::LOCAL_TOKEN),
            lifetime: lifetime.as_secs() as i64,
            ends: None,
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Writes a token if there is a need for one at the time `now`: the first
    /// one, the next one when half of the time is over, and one for a file
    /// that is gone. The first one also makes the folder if it is not there.
    pub fn keep(&mut self, now: i64) -> io::Result<()> {
        if let Some(ends) = self.ends {
            // More than there can be is left when the clock was set back.
            let enough = self.lifetime / 2 + 1..=self.lifetime;
            if enough.contains(&(ends - now)) && self.file.exists() {
                return Ok(());
            }
        } else if let Some(folder) = self.file.parent() {
            private_file::make_folder(folder)?;
        }
        let ends = now + self.lifetime;
        let claims = JwtClaims {
            sub: "local-admin".into(),
            email: "local-admin@localhost".into(),
            // The role the server asks for where a valid token is not enough.
            roles: vec!["platform_admin".into()],
            exp: ends as usize,
        };
        let token = self.key.sign(&claims).map_err(io::Error::other)?;
        private_file::replace(&self.file, &format!("{token}\n"))?;
        self.ends = Some(ends);
        Ok(())
    }

    /// Keeps a good token in the file for as long as the server runs, and looks
    /// every `period` whether there is a need for the next one. `failed` hears
    /// of the first of several failures in a row, unless there was no token to
    /// begin with.
    ///
    /// The clock is asked every time instead of waiting for the end of a token,
    /// because a timer stands still while a computer is asleep.
    pub async fn look_after(mut self, period: Duration, failed: impl Fn(io::Error)) {
        let mut working = self.ends.is_some();
        loop {
            tokio::time::sleep(period).await;
            let kept = self.keep(Utc::now().timestamp());
            let worked = std::mem::replace(&mut working, kept.is_ok());
            if let (Err(e), true) = (kept, worked) {
                failed(e);
            }
        }
    }
}
