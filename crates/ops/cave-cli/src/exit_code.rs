// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the program ends with:
//!   0  — success
//!   1  — generic failure
//!   2  — usage / parse error
//!   3  — auth error (401/403)
//!   4  — not found (404)
//!   5  — conflict (409)
//!   6  — unavailable (5xx, network)
//!   130 — interrupted (Ctrl-C)

use crate::client::HttpError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Success = 0,
    Failure = 1,
    Usage = 2,
    Auth = 3,
    NotFound = 4,
    Conflict = 5,
    Unavailable = 6,
    Interrupted = 130,
}

impl ExitCode {
    pub fn from_http(status: u16) -> Self {
        match status {
            200..=299 => ExitCode::Success,
            401 | 403 => ExitCode::Auth,
            404 => ExitCode::NotFound,
            409 => ExitCode::Conflict,
            500..=599 => ExitCode::Unavailable,
            _ => ExitCode::Failure,
        }
    }

    /// The code for the error that ends a command.
    pub fn from_error(error: &anyhow::Error) -> Self {
        if let Some(answer) = error.downcast_ref::<HttpError>() {
            return Self::from_http(answer.status.as_u16());
        }
        match error.downcast_ref::<reqwest::Error>() {
            // A request that could not be built was never on the network.
            Some(e) if !e.is_builder() => ExitCode::Unavailable,
            _ => ExitCode::Failure,
        }
    }

    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cite: exit-code mapping — 200 OK → 0 success
    #[test]
    fn exit_code_acme_200_ok_is_success() {
        let _tenant_id = "acme";
        assert_eq!(ExitCode::from_http(200), ExitCode::Success);
        assert_eq!(ExitCode::from_http(204), ExitCode::Success);
    }

    /// cite: exit-code mapping — 401/403 → 3 auth
    #[test]
    fn exit_code_globex_401_403_is_auth() {
        let _tenant_id = "globex";
        assert_eq!(ExitCode::from_http(401), ExitCode::Auth);
        assert_eq!(ExitCode::from_http(403), ExitCode::Auth);
    }

    /// cite: exit-code mapping — 404 → 4 not-found
    #[test]
    fn exit_code_initech_404_is_not_found() {
        let _tenant_id = "initech";
        assert_eq!(ExitCode::from_http(404), ExitCode::NotFound);
    }

    /// cite: exit-code mapping — 409 → 5 conflict
    #[test]
    fn exit_code_dunder_409_is_conflict() {
        let _tenant_id = "dunder";
        assert_eq!(ExitCode::from_http(409), ExitCode::Conflict);
    }

    /// cite: exit-code mapping — 5xx → 6 unavailable
    #[test]
    fn exit_code_acme_5xx_is_unavailable() {
        let _tenant_id = "acme";
        assert_eq!(ExitCode::from_http(500), ExitCode::Unavailable);
        assert_eq!(ExitCode::from_http(503), ExitCode::Unavailable);
    }

    /// cite: exit-code mapping — unknown 4xx → 1 generic failure
    #[test]
    fn exit_code_globex_unknown_is_failure() {
        let _tenant_id = "globex";
        assert_eq!(ExitCode::from_http(418), ExitCode::Failure);
    }

    /// cite: exit-code values — sentinel integers preserved
    #[test]
    fn exit_code_as_i32_preserves_sentinel_values() {
        assert_eq!(ExitCode::Success.as_i32(), 0);
        assert_eq!(ExitCode::Interrupted.as_i32(), 130);
    }
}
