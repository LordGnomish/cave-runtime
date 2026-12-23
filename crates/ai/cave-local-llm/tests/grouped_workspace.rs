// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The manifest of a crate is found in the area folder the crate sits in.

use cave_local_llm::manifest::{ManifestError, read_crate_manifest};
use std::path::Path;

const MANIFEST: &str = "[module]\nname = \"sample\"\n";

fn workspace_with(folder: &str) -> tempfile::TempDir {
    let ws = tempfile::tempdir().unwrap();
    let dir = ws.path().join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("parity.manifest.toml"), MANIFEST).unwrap();
    ws
}

#[test]
fn a_crate_is_found_in_its_area_and_directly_below_crates() {
    for folder in ["crates/ai/cave-sample", "crates/cave-sample"] {
        let ws = workspace_with(folder);
        let (manifest, crate_root) = read_crate_manifest("cave-sample", ws.path())
            .unwrap_or_else(|e| panic!("{folder}: {e}"));
        assert_eq!(manifest.module.name, "sample");
        assert_eq!(crate_root, ws.path().join(folder));
    }
}

#[test]
fn a_crate_that_is_not_there_is_not_found() {
    let ws = workspace_with("crates/ai/cave-sample");
    for name in ["cave-other", "ai", "ai/cave-sample"] {
        let answer = read_crate_manifest(name, ws.path());
        match answer {
            Err(ManifestError::NotFound { path, .. }) => {
                assert!(path.starts_with(ws.path().join("crates")), "{path:?}")
            }
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn the_crates_of_this_repository_are_found() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = here
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").is_file())
        .expect("the root of the workspace");
    let (manifest, crate_root) = read_crate_manifest("cave-local-llm", root).unwrap();
    assert_eq!(crate_root, here);
    assert!(!manifest.module.name.is_empty());
}
