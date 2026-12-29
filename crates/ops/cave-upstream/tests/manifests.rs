// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The list of watched projects and the manifests of the crates say the same.

use cave_kernel::parity::crate_dirs;
use cave_upstream::projects::{ONLY_WATCHED, TRACKED_PROJECTS};
use std::collections::BTreeSet;
use std::path::PathBuf;
use toml::Value;

type Pair = (String, String);

const OWN: &str = "lordgnomish/cave-runtime";

/// Every (crate, project) of the manifests: `[upstream]`, the lists of more of
/// them, and tables such as `[upstream_trivy]`.
fn of_the_manifests() -> BTreeSet<Pair> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut found = BTreeSet::new();
    for folder in crate_dirs(&root) {
        let Ok(text) = std::fs::read_to_string(folder.join("parity.manifest.toml")) else {
            continue;
        };
        let name = folder.file_name().unwrap().to_str().unwrap();
        for (key, value) in text.parse::<toml::Table>().unwrap() {
            if !key.starts_with("upstream") && key != "secondary_upstreams" {
                continue;
            }
            let tables = match value {
                Value::Array(tables) => tables,
                one => vec![one],
            };
            for table in tables {
                let part = |key: &str| table.get(key).and_then(Value::as_str);
                if let (Some(org), Some(repo)) = (part("org"), part("repo")) {
                    let project = format!("{org}/{repo}").to_lowercase();
                    if project != OWN {
                        found.insert((name.to_string(), project));
                    }
                }
            }
        }
    }
    assert!(found.len() > 100, "the manifests were not found: {found:?}");
    found
}

fn of_the_list() -> BTreeSet<Pair> {
    TRACKED_PROJECTS
        .iter()
        .map(|p| (p.cave_module.to_string(), p.github_repo.to_lowercase()))
        .collect()
}

fn only_watched() -> BTreeSet<Pair> {
    ONLY_WATCHED
        .iter()
        .map(|(name, project)| (name.to_string(), project.to_lowercase()))
        .collect()
}

#[test]
fn every_project_of_a_manifest_is_watched_for_its_crate() {
    let list = of_the_list();
    let missing: Vec<_> = of_the_manifests().difference(&list).cloned().collect();
    assert!(
        missing.is_empty(),
        "not in TRACKED_PROJECTS of src/projects.rs: {missing:#?}"
    );
}

#[test]
fn a_project_that_no_manifest_names_is_only_watched() {
    let manifests = of_the_manifests();
    let beside: BTreeSet<_> = of_the_list().difference(&manifests).cloned().collect();
    assert_eq!(
        beside,
        only_watched(),
        "left: in the list, right: ONLY_WATCHED"
    );
}

#[test]
fn a_project_is_there_once_for_a_crate() {
    assert_eq!(of_the_list().len(), TRACKED_PROJECTS.len());
}
