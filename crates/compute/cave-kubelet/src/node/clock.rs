// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What time it is.

use chrono::{DateTime, Duration, Utc};
use std::sync::{Arc, Mutex};
use tokio::time::Instant;

/// The time for everything that is decided here.
#[derive(Debug, Clone, Default)]
pub struct Clock(Option<Arc<Mutex<Begin>>>);

/// The time it was, and when that was.
type Begin = (DateTime<Utc>, Instant);

impl Clock {
    /// The clock of the computer.
    pub fn of_computer() -> Self {
        Self(None)
    }

    /// One that goes with the timers of tokio. A test that pauses those
    /// lives through hours in no time.
    pub fn of_tokio() -> Self {
        Self(Some(Arc::new(Mutex::new((Utc::now(), Instant::now())))))
    }

    pub fn now(&self) -> DateTime<Utc> {
        match &self.0 {
            None => Utc::now(),
            Some(own) => {
                let (begin, since) = *own.lock().unwrap_or_else(|p| p.into_inner());
                begin + since.elapsed()
            }
        }
    }

    /// Set the clock of a test ahead or back. That of the computer is set by
    /// others.
    pub fn put(&self, by: Duration) {
        if let Some(own) = &self.0 {
            own.lock().unwrap_or_else(|p| p.into_inner()).0 += by;
        }
    }

    /// Wait until `at`; for ever if there is no time. If the clock is set
    /// back meanwhile it does not take longer than it was to take.
    pub(super) async fn until(&self, at: Option<DateTime<Utc>>) {
        let Some(at) = at else {
            return std::future::pending().await;
        };
        let begin = Instant::now();
        let whole = (at - self.now()).to_std().unwrap_or_default();
        while let Ok(left) = (at - self.now()).to_std() {
            let left = left.min(whole.saturating_sub(begin.elapsed()));
            if left.is_zero() {
                return;
            }
            // The clock of the computer can be set meanwhile.
            tokio::time::sleep(left.min(std::time::Duration::from_secs(60))).await;
        }
    }
}
