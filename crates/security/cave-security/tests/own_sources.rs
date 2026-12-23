// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The sources of this crate, its tests included, hold no text that the crate's
//! own rules take for a GitHub token or a JWT. Test values that need the shape
//! of one are put together from parts (`concat!`), so that neither this scanner
//! nor the one in CI has to be told to look away.

use cave_security::trivy::secret::{builtin_patterns, scan_file_for_secrets};
use std::path::{Path, PathBuf};

/// Every Rust file of this crate.
fn sources() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    walk(&root.join("src"), &mut out);
    walk(&root.join("tests"), &mut out);
    assert!(out.len() > 3, "{out:?}");
    out
}

#[test]
fn the_sources_hold_nothing_that_looks_like_a_token() {
    let patterns = builtin_patterns();
    let mut found = Vec::new();
    for file in sources() {
        let text = std::fs::read_to_string(&file).unwrap();
        let name = file.display().to_string();
        for hit in scan_file_for_secrets(&text, &name, &patterns) {
            if hit.rule_id.starts_with("github-") || hit.rule_id == "jwt-token" {
                found.push(format!("{name}:{} {}", hit.line_number, hit.rule_id));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}
