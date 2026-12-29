// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@v22.0.0 services/.../protocol/oidc/grants/+ RFC 9449 §11.1
//
//! In-memory `jti` replay-guard for DPoP proofs.
//!
//! Per RFC 9449 §11.1, a server MUST reject a DPoP proof whose `jti` has been
//! seen within the acceptance window. This implementation:
//!
//!   - Keeps for every `jti` the time until which it is remembered. The
//!     key is the SHA-256 digest of the `jti`, so that an entry has the same
//!     size for every length of it.
//!   - Garbage-collects expired entries on each `record_or_replay()` call.
//!   - Default window of 60 seconds, matching Keycloak's `dpop.lifespan`.

use std::collections::HashMap;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

/// Result of attempting to record a `jti` against the replay window.
#[derive(Debug, PartialEq, Eq)]
pub enum ReplayResult {
    /// First time we've seen this `jti` — proceed.
    Fresh,
    /// Within the window AND we've seen this `jti` before — REJECT.
    Replayed,
}

/// In-memory replay guard. `window_seconds` is the least time a `jti` is
/// remembered.
pub struct ReplayGuard {
    window_seconds: i64,
    /// Digest of the `jti`, and the last second it is remembered in.
    seen: Mutex<HashMap<[u8; 32], i64>>,
}

impl ReplayGuard {
    pub fn new(window_seconds: i64) -> Self {
        Self {
            window_seconds,
            seen: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_default_window() -> Self {
        Self::new(60)
    }

    /// Records a `jti` observation. Returns [`ReplayResult::Replayed`] if the
    /// `jti` is already in the table AND the observation is still within the
    /// window.
    ///
    /// `now_seconds` is taken explicitly so tests can drive a deterministic
    /// clock — production callers pass `chrono::Utc::now().timestamp()`.
    pub fn record_or_replay(&self, jti: &str, now_seconds: i64) -> ReplayResult {
        self.record_until(jti, now_seconds, now_seconds)
    }

    /// Like [`Self::record_or_replay`], and remembers a new `jti` up to and
    /// including the second `until`, if that is later than the end of the
    /// window. `until` is the last second a proof is accepted in.
    pub fn record_until(&self, jti: &str, now_seconds: i64, until: i64) -> ReplayResult {
        let key: [u8; 32] = Sha256::digest(jti.as_bytes()).into();
        let mut guard = self.seen.lock().expect("ReplayGuard mutex poisoned");
        guard.retain(|_, until| now_seconds <= *until);
        if guard.contains_key(&key) {
            return ReplayResult::Replayed;
        }
        let window = now_seconds.saturating_add(self.window_seconds);
        guard.insert(key, until.max(window));
        ReplayResult::Fresh
    }

    /// Number of `jti`s currently tracked (after GC).
    #[cfg(test)]
    pub fn len(&self, now_seconds: i64) -> usize {
        let mut guard = self.seen.lock().unwrap();
        guard.retain(|_, until| now_seconds <= *until);
        guard.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_observation_is_fresh() {
        let g = ReplayGuard::with_default_window();
        assert_eq!(g.record_or_replay("jti-1", 100), ReplayResult::Fresh);
    }

    #[test]
    fn repeat_within_window_is_replay() {
        let g = ReplayGuard::with_default_window();
        assert_eq!(g.record_or_replay("jti-1", 100), ReplayResult::Fresh);
        assert_eq!(g.record_or_replay("jti-1", 110), ReplayResult::Replayed);
    }

    #[test]
    fn distinct_jtis_are_independent() {
        let g = ReplayGuard::with_default_window();
        assert_eq!(g.record_or_replay("a", 100), ReplayResult::Fresh);
        assert_eq!(g.record_or_replay("b", 100), ReplayResult::Fresh);
        assert_eq!(g.record_or_replay("c", 100), ReplayResult::Fresh);
    }

    #[test]
    fn observation_outside_window_evicts_old_jti() {
        let g = ReplayGuard::new(60);
        g.record_or_replay("jti-old", 100);
        // 200 - 100 = 100s > 60s window → should be evicted on next call.
        assert_eq!(g.record_or_replay("jti-new", 200), ReplayResult::Fresh);
        assert_eq!(
            g.record_or_replay("jti-old", 200),
            ReplayResult::Fresh,
            "old jti should be considered evicted"
        );
    }

    #[test]
    fn gc_shrinks_storage() {
        let g = ReplayGuard::new(10);
        for i in 0..5 {
            g.record_or_replay(&format!("jti-{i}"), 100);
        }
        assert_eq!(g.len(100), 5);
        // Move past the window
        assert_eq!(g.len(200), 0);
    }
}
