// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Workspace parity audit: prints one CSV row per crate.
//!
//! Columns: name,has_manifest,upstream_ref,file_m,file_t,fn_m,fn_t,test_m,test_t,
//!          surf_m,surf_t,overall,stubs,lib_lines
//!
//! `has_manifest` is `yes`, `no`, or `unusable` for a manifest that is there but
//! cannot be read or parsed; standard error says why.
//!
//! Run from the workspace root:
//!   cargo run -p cave-kernel --example parity_audit > /tmp/audit.csv

use cave_kernel::parity::{DiscoveredReport, crate_dirs, scan_workspace};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let root = std::env::current_dir().unwrap();
    let found = scan_workspace(&root);

    // The report names the module; the rows are per crate folder.
    let folder = |manifest: &Path| manifest.parent().unwrap_or(manifest).to_path_buf();
    let reports: HashMap<PathBuf, &DiscoveredReport> = found
        .reports
        .iter()
        .map(|d| (folder(&d.manifest_path), d))
        .collect();
    let unusable: HashSet<PathBuf> = found.problems.iter().map(|p| folder(&p.path)).collect();

    println!(
        "name,has_manifest,upstream_ref,file_m,file_t,fn_m,fn_t,test_m,test_t,surf_m,surf_t,overall,stubs,lib_lines"
    );

    let mut crates = crate_dirs(&root);
    crates.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    for crate_root in crates {
        let name = crate_root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let lib_lines = lib_line_count(&crate_root);
        match reports.get(&crate_root) {
            Some(d) => {
                let r = &d.report;
                println!(
                    "{},yes,{},{},{},{},{},{},{},{},{},{:.4},{},{}",
                    name,
                    r.upstream_ref.replace(',', ";"),
                    r.file_parity.matched,
                    r.file_parity.total,
                    r.function_parity.matched,
                    r.function_parity.total,
                    r.test_parity.matched,
                    r.test_parity.total,
                    r.surface_parity.matched,
                    r.surface_parity.total,
                    r.overall,
                    r.stubs_detected,
                    lib_lines
                );
            }
            None => {
                let has_manifest = if unusable.contains(&crate_root) {
                    "unusable"
                } else {
                    "no"
                };
                println!("{},{},,,,,,,,,,,,{}", name, has_manifest, lib_lines);
            }
        }
    }

    for problem in &found.problems {
        eprintln!("no report: {problem}");
    }
}

fn lib_line_count(crate_root: &Path) -> usize {
    let lib = crate_root.join("src").join("lib.rs");
    let main = crate_root.join("src").join("main.rs");
    let path = if lib.exists() {
        lib
    } else if main.exists() {
        main
    } else {
        return 0;
    };
    fs::read_to_string(&path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}
