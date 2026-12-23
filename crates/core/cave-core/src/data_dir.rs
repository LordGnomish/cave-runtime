// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The folder where `cave-runtime` keeps what outlives it, and where `cavectl`
//! finds what the server on the same computer has for it.

use std::path::{Path, PathBuf};

/// The file with the key the server signs its tokens with.
pub const SIGNING_KEY: &str = "jwt.key";

/// The file with a token, signed with that key, for the administrator at this
/// computer.
pub const LOCAL_TOKEN: &str = "local-admin.token";

/// The folder `given` (`--data-dir`), or else `$CAVE_DATA_DIR`, or else
/// `$HOME/.cave`. `None` if there is none of the three.
pub fn find(given: Option<&Path>) -> Option<PathBuf> {
    // A variable that is empty names nothing.
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    given
        .map(Path::to_owned)
        .or_else(|| set("CAVE_DATA_DIR").map(PathBuf::from))
        .or_else(|| set("HOME").map(|home| Path::new(&home).join(".cave")))
}
