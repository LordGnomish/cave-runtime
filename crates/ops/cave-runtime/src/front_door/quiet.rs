// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The lines of the log about what becomes of a request, [`Said`], and how
//! those are kept few that anybody can cause.
//!
//! What somebody does who has shown who they are has a line each time, and so
//! has what is done for somebody who has not. The other requests without a
//! session have one line for the same client, route and answer: the first is
//! written at once, and when a minute has passed there is another with how many
//! more there were (`again`), if there were any.

use super::AUDIT;
use crate::sign_in::Address;
use axum::http::Method;
use prometheus_client::metrics::counter::Counter;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::runtime::Handle;

const MINUTE: Duration = Duration::from_secs(60);

/// So many lines are looked after at once. Those of more clients count as one.
pub const MOST: usize = 1000;

/// What has become of a request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Said {
    pub what: &'static str,
    pub method: Method,
    /// The pattern, or nothing where there is no route.
    pub route: String,
    pub status: Option<u16>,
    pub why: Option<&'static str>,
}

impl Said {
    /// Writes the line, for the first time or for how many `again`.
    pub fn write(&self, by: Option<&str>, again: Option<u64>) {
        let Self {
            what,
            method,
            route,
            status,
            why,
        } = self;
        tracing::info!(target: AUDIT, by, %method, route, status, why, again, "{what}");
    }
}

/// One line and who has caused it, or, without that, all for which there is no
/// place any more.
type Key = Option<(Option<IpAddr>, Said)>;

/// The lines of the last minute about requests without a session.
#[derive(Debug, Default)]
pub struct Quiet {
    /// How many more there were since the line was written.
    lines: Mutex<HashMap<Key, u64>>,
    /// How many requests have no line of their own, since the start.
    pub folded: Counter,
}

impl Quiet {
    fn lines(&self) -> MutexGuard<'_, HashMap<Key, u64>> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes the line, or counts it if there was one like it a moment ago.
    pub fn say(self: &Arc<Self>, Address(from): Address, said: Said) {
        // Nobody could wait for the end of the minute.
        let Ok(runtime) = Handle::try_current() else {
            return said.write(None, None);
        };
        let mut key = Some((from.map(network), said.clone()));
        {
            let mut lines = self.lines();
            if lines.len() >= MOST && !lines.contains_key(&key) {
                key = None;
            }
            if let Some(again) = lines.get_mut(&key) {
                *again += 1;
                self.folded.inc();
                return;
            }
            lines.insert(key.clone(), 0);
        }
        said.write(None, None);
        let minute = Minute {
            quiet: self.clone(),
            key,
        };
        runtime.spawn(async move {
            tokio::time::sleep(MINUTE).await;
            drop(minute);
        });
    }

    /// Writes the numbers of the minutes that are not over yet. The program
    /// calls it when it ends, because nothing is dropped then.
    pub fn end(&self) {
        let lines = std::mem::take(&mut *self.lines());
        for (key, again) in lines {
            write_more(&key, again);
        }
    }
}

/// Writes how many more there were, if there were any.
fn write_more(key: &Key, again: u64) {
    match key {
        _ if again == 0 => {}
        Some((_, said)) => said.write(None, Some(again)),
        None => tracing::info!(
            target: AUDIT,
            again,
            "requests without a session that have no line of their own"
        ),
    }
}

/// The time in which a line is not written again. It is over when this is
/// dropped.
struct Minute {
    quiet: Arc<Quiet>,
    key: Key,
}

impl Drop for Minute {
    fn drop(&mut self) {
        let again = self.quiet.lines().remove(&self.key);
        write_more(&self.key, again.unwrap_or(0));
    }
}

/// Who has one address of IPv6 mostly has all with the same first 64 bits.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => Ipv6Addr::from_bits(address.to_bits() >> 64 << 64).into(),
        address => address,
    }
}
