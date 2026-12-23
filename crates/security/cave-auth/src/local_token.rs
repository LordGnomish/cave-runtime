// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The token for the administrator at this computer.
//!
//! Whoever can read the files of the user the server runs as has the signing
//! key, and with it everything a token can give. So the server keeps a token
//! beside the key, where `cavectl` finds it.
//!
//! The file is named for the address and the port where the server is: another
//! program on this computer can be somebody else's. The token is good for a
//! short time, there is always a good one while the server runs, and the server
//! takes the file away when it ends.

use crate::jwt_middleware::JwtClaims;
use crate::private_file;
use crate::signing_key::SigningKey;
use cave_core::data_dir;
use chrono::Utc;
use std::convert::Infallible;
use std::fs;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The addresses that only this computer has and that lead to a server that
/// listens on `listens`. There is none if it listens for other computers only:
/// the port on `127.0.0.1` is free for somebody else then.
///
/// `ipv4_too` says what the system does for a server on `[::]`.
pub fn addresses_here(listens: SocketAddr, ipv4_too: bool) -> Vec<SocketAddr> {
    let (v4, v6) = (Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into());
    let ips: Vec<IpAddr> = match listens.ip().to_canonical() {
        ip if ip.is_loopback() => vec![ip],
        IpAddr::V4(ip) if ip.is_unspecified() => vec![v4],
        IpAddr::V6(ip) if ip.is_unspecified() && ipv4_too => vec![v4, v6],
        IpAddr::V6(ip) if ip.is_unspecified() => vec![v6],
        _ => vec![],
    };
    let at_port = |ip| SocketAddr::new(ip, listens.port());
    ips.into_iter().map(at_port).collect()
}

/// The token for one address, and the file it is in.
pub struct LocalToken {
    key: SigningKey,
    file: PathBuf,
    /// In seconds, like the times below.
    lifetime: i64,
    /// The last one this has put into the file.
    written: Option<Written>,
}

struct Written {
    text: String,
    ends: i64,
}

impl LocalToken {
    /// A token for the server at `address`, in the data folder `folder`, signed
    /// with `key`, each good for `lifetime`. Nothing is written yet.
    pub fn new(key: SigningKey, folder: &Path, address: SocketAddr, lifetime: Duration) -> Self {
        Self {
            key,
            file: folder.join(data_dir::local_token(address)),
            lifetime: lifetime.as_secs() as i64,
            written: None,
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Writes a token if there is a need for one at the time `now`: the first
    /// one, the next one when half of the time is over, and one for a file
    /// that is gone. The first one also makes the folder if it is not there,
    /// and there is none in a folder of another user.
    pub fn keep(&mut self, now: i64) -> io::Result<()> {
        if let Some(written) = &self.written {
            // More than there can be is left when the clock was set back.
            let enough = self.lifetime / 2 + 1..=self.lifetime;
            if enough.contains(&(written.ends - now)) && self.file.exists() {
                return Ok(());
            }
        } else if let Some(folder) = self.file.parent() {
            private_file::make_folder(folder)?;
            if let Some(owner) = private_file::stranger_who_has(folder)? {
                let why = format!("the folder belongs to another user (uid {owner})");
                return Err(io::Error::other(why));
            }
        }
        let ends = now + self.lifetime;
        let claims = JwtClaims {
            sub: "local-admin".into(),
            email: "local-admin@localhost".into(),
            // The role the server asks for where a valid token is not enough.
            roles: vec!["platform_admin".into()],
            tenant_id: None,
            exp: ends as usize,
        };
        let token = self.key.sign(&claims).map_err(io::Error::other)?;
        let text = format!("{token}\n");
        private_file::replace(&self.file, &text)?;
        self.written = Some(Written { text, ends });
        Ok(())
    }

    /// Takes the file away, if what this has written is still in it.
    pub fn remove(&mut self) -> io::Result<()> {
        let Some(written) = self.written.take() else {
            return Ok(());
        };
        let removed = fs::read_to_string(&self.file).and_then(|text| {
            if text == written.text {
                fs::remove_file(&self.file)
            } else {
                Ok(())
            }
        });
        match removed {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    }

    /// Keeps a good token in the file for as long as somebody waits for this,
    /// and looks every `period` whether there is a need for the next one.
    /// `failed` hears of the first of several failures in a row, unless there
    /// was no token to begin with.
    ///
    /// The clock is asked every time instead of waiting for the end of a token,
    /// because a timer stands still while a computer is asleep. After it wakes
    /// up, `period` is the longest time without a good one.
    pub async fn look_after(&mut self, period: Duration, failed: impl Fn(io::Error)) -> Infallible {
        let mut working = self.written.is_some();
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
