// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Helpers for the checks of several modules.

use subtle::ConstantTimeEq;

/// Whether two values are equal. The time this takes does not depend on
/// where they differ; it does depend on their lengths.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

#[cfg(test)]
mod tests {
    use super::ct_eq;

    #[test]
    fn equal_values_are_equal() {
        assert!(ct_eq(b"", b""));
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(!ct_eq(b"", b"a"));
    }
}

/// For a line of the log about something that can happen with every request.
#[derive(Default)]
pub(crate) struct OnceAMinute(std::sync::Mutex<Option<std::time::Instant>>);

impl OnceAMinute {
    /// Whether the last line is a minute old. If so, there is one now.
    pub(crate) fn is_time(&self) -> bool {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let is_time = last.is_none_or(|last| last.elapsed().as_secs() >= 60);
        if is_time {
            *last = Some(std::time::Instant::now());
        }
        is_time
    }
}
