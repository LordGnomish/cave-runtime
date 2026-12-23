// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What time it is.

use chrono::{DateTime, Utc};
use tokio::time::Instant;

/// The time for everything that is decided here.
#[derive(Debug, Clone, Default)]
pub struct Clock(Option<(DateTime<Utc>, Instant)>);

impl Clock {
    /// The clock of the computer.
    pub fn of_computer() -> Self {
        Self(None)
    }

    /// One that goes with the timers of tokio. A test that pauses those
    /// lives through hours in no time.
    pub fn of_tokio() -> Self {
        Self(Some((Utc::now(), Instant::now())))
    }

    pub fn now(&self) -> DateTime<Utc> {
        match self.0 {
            None => Utc::now(),
            Some((begin, since)) => begin + since.elapsed(),
        }
    }

    /// Wait until `at`; for ever if there is no time.
    pub(super) async fn until(&self, at: Option<DateTime<Utc>>) {
        let Some(at) = at else {
            return std::future::pending().await;
        };
        while let Ok(left) = (at - self.now()).to_std() {
            if left.is_zero() {
                return;
            }
            // The clock of the computer can be set meanwhile.
            tokio::time::sleep(left.min(std::time::Duration::from_secs(60))).await;
        }
    }
}
