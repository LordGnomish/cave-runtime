// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may use the S3 side.

/// The access key id that goes with the key of the store.
pub const ACCESS_KEY: &str = "cave-access-key";

/// Put in the extensions of a request by a server that has already asked who
/// it is from and has let it in.
#[derive(Debug, Clone, Copy)]
pub struct Admitted;
