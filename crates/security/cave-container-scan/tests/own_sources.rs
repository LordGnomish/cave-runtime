// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The sources of this crate, its tests included, hold no text that the crate's
//! own rules take for a GitHub token. Test values that need the shape of one
//! are put together from parts (`concat!`), so that neither this scanner nor
//! the one in CI has to be told to look away.

use cave_container_scan::Scanner;
use cave_container_scan::models::{ScanKind, ScanRequest, ScanTarget};
use cave_container_scan::scanners::secret::SecretScanner;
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

#[tokio::test]
async fn the_sources_hold_nothing_that_looks_like_a_github_token() {
    let mut found = Vec::new();
    for file in sources() {
        let request = ScanRequest {
            kind: ScanKind::Secret,
            target: ScanTarget::Content(std::fs::read(&file).unwrap()),
            options: Default::default(),
        };
        for hit in SecretScanner.scan(&request).await.unwrap() {
            // SEC-002 is the rule for GitHub tokens.
            if hit.rule_id == "SEC-002" {
                found.push(format!("{}: {hit:?}", file.display()));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}
