// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Workspace-wide parity manifest discovery.
//!
//! Finds the crates of a workspace, parses the `parity.manifest.toml` of each and
//! runs the calculator against that crate's source tree. Used by the portal to
//! populate the parity cache with every module that ships a manifest — no
//! hard-coded whitelist.
//!
//! A crate is looked for in an area folder (`crates/<area>/<crate>`) and directly
//! below `crates` (`crates/<crate>`, the layout before the workspace was grouped),
//! and nowhere else: not inside a crate, not in `target` or a hidden folder, and
//! not behind a symbolic link.

use super::calculator::{FsResolver, ParityCalculator};
use super::manifest::ParityManifest;
use super::types::ParityReport;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "parity.manifest.toml";

/// One discovery result. `manifest_path` is the absolute path to the manifest
/// that produced this report, useful for logging / cache invalidation.
#[derive(Debug, Clone)]
pub struct DiscoveredReport {
    pub manifest_path: PathBuf,
    pub report: ParityReport,
}

/// Something that is there and gives no report: a manifest that cannot be read
/// or parsed, or a folder that cannot be listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestProblem {
    pub path: PathBuf,
    /// Why, in one line.
    pub reason: String,
}

impl fmt::Display for ManifestProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}

/// What a walk over the workspace found.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceParity {
    /// Sorted by the name of the module.
    pub reports: Vec<DiscoveredReport>,
    /// Sorted by path.
    pub problems: Vec<ManifestProblem>,
}

/// Read every parity manifest of the workspace and run the calculator against
/// each crate. A crate without a manifest is left out; a manifest that gives no
/// report is returned in `problems`.
pub fn scan_workspace(workspace_root: impl AsRef<Path>) -> WorkspaceParity {
    let mut found = WorkspaceParity::default();
    for crate_root in list_crates(workspace_root.as_ref(), &mut found.problems) {
        let manifest_path = crate_root.join(MANIFEST);
        match read_manifest(&manifest_path) {
            Ok(None) => {}
            Ok(Some(manifest)) => {
                let resolver = FsResolver::new(&crate_root);
                let report = ParityCalculator::new(resolver).calculate(&manifest);
                found.reports.push(DiscoveredReport {
                    manifest_path,
                    report,
                });
            }
            Err(reason) => found.problems.push(ManifestProblem {
                path: manifest_path,
                reason,
            }),
        }
    }
    found
        .reports
        .sort_by(|a, b| a.report.module.cmp(&b.report.module));
    found.problems.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// The reports of [`scan_workspace`] alone. For a caller that has no place to
/// show the problems; they are written to the log.
pub fn discover_workspace(workspace_root: impl AsRef<Path>) -> Vec<DiscoveredReport> {
    let found = scan_workspace(workspace_root);
    log(&found.problems);
    found.reports
}

/// The folders of all crates of the workspace, sorted. A folder that cannot be
/// listed is written to the log.
pub fn crate_dirs(workspace_root: impl AsRef<Path>) -> Vec<PathBuf> {
    let mut problems = Vec::new();
    let crates = list_crates(workspace_root.as_ref(), &mut problems);
    log(&problems);
    crates
}

fn log(problems: &[ManifestProblem]) {
    for problem in problems {
        tracing::warn!(
            path = %problem.path.display(),
            reason = %problem.reason,
            "left out of the parity manifests"
        );
    }
}

/// The folder of the crate with this name. `crate_name` is compared with the
/// names of the folders and never used as a path, so it can come from outside.
pub fn find_crate_dir(workspace_root: impl AsRef<Path>, crate_name: &str) -> Option<PathBuf> {
    let unused = &mut Vec::new();
    let top = subfolders(&workspace_root.as_ref().join("crates"), unused);
    let wanted = |dir: &PathBuf| dir.file_name().is_some_and(|n| n == crate_name) && is_crate(dir);
    if let Some(flat) = top.iter().find(|dir| wanted(dir)) {
        return Some(flat.clone());
    }
    top.iter()
        .filter(|dir| may_hold_crates(dir))
        .flat_map(|area| subfolders(area, unused))
        .find(wanted)
}

/// The crates directly below `crates` and those one folder deeper.
fn list_crates(workspace_root: &Path, problems: &mut Vec<ManifestProblem>) -> Vec<PathBuf> {
    let mut crates = Vec::new();
    for dir in subfolders(&workspace_root.join("crates"), problems) {
        if may_hold_crates(&dir) {
            crates.extend(
                subfolders(&dir, problems)
                    .into_iter()
                    .filter(|d| is_crate(d)),
            );
        }
        if is_crate(&dir) {
            crates.push(dir);
        }
    }
    crates.sort();
    crates
}

/// A crate has sources of its own, so what lies in it (tests, fixtures, a
/// `target`) is not looked at. A manifest alone does not say that: one that has
/// strayed into an area folder must not hide the crates of the area.
fn may_hold_crates(dir: &Path) -> bool {
    !has_sources(dir)
}

fn is_crate(dir: &Path) -> bool {
    has_sources(dir) || dir.join(MANIFEST).symlink_metadata().is_ok()
}

fn has_sources(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file() || dir.join("src").is_dir()
}

/// The folders in `dir`, sorted, without `target`, hidden folders and links. A
/// link would lead out of the workspace or to a crate that is counted already.
fn subfolders(dir: &Path, problems: &mut Vec<ManifestProblem>) -> Vec<PathBuf> {
    let mut problem = |e: std::io::Error| {
        problems.push(ManifestProblem {
            path: dir.to_path_buf(),
            reason: e.to_string(),
        });
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            // Without a folder there is no crate that could be left out.
            if e.kind() != ErrorKind::NotFound {
                problem(e);
            }
            return Vec::new();
        }
    };
    let mut folders = Vec::new();
    for entry in entries {
        // The type of the entry itself; `Path::is_dir` would follow a link.
        match entry.and_then(|e| Ok((e.file_type()?, e))) {
            Ok((kind, entry)) => {
                let name = entry.file_name();
                let skipped = name == "target" || name.as_encoded_bytes().starts_with(b".");
                if kind.is_dir() && !skipped {
                    folders.push(entry.path());
                }
            }
            Err(e) => problem(e),
        }
    }
    folders.sort();
    folders
}

/// `Ok(None)` when there is no manifest, the reason when it cannot be used.
fn read_manifest(path: &Path) -> Result<Option<ParityManifest>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        // A link that leads nowhere is there, and cannot be read.
        Err(e) if e.kind() == ErrorKind::NotFound && path.symlink_metadata().is_err() => {
            return Ok(None);
        }
        Err(e) => return Err(e.to_string()),
    };
    toml::from_str(&text).map(Some).map_err(|e| {
        let message = e.message().replace('\n', ", ");
        match e.span().and_then(|span| text.get(..span.start)) {
            Some(before) => format!("line {}: {message}", before.matches('\n').count() + 1),
            None => message,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_manifest(crate_dir: &Path, module_name: &str) {
        fs::create_dir_all(crate_dir.join("src")).unwrap();
        fs::write(
            crate_dir.join("src").join("lib.rs"),
            "pub fn placeholder() {}\n",
        )
        .unwrap();
        let toml = format!(
            r#"
[upstream]
org = "u-org"
repo = "u-repo"
version = "v0.1.0"

[module]
name = "{module_name}"
description = "test"
source_root = "src"
"#
        );
        fs::write(crate_dir.join("parity.manifest.toml"), toml).unwrap();
    }

    #[test]
    fn discover_finds_all_manifests() {
        let tmp = tempdir();
        let crates = tmp.join("crates");
        fs::create_dir_all(&crates).unwrap();
        write_manifest(&crates.join("cave-foo"), "foo");
        write_manifest(&crates.join("cave-bar"), "bar");
        // crate without a manifest — must be skipped
        fs::create_dir_all(crates.join("cave-noparity").join("src")).unwrap();

        let results = discover_workspace(&tmp);
        assert_eq!(results.len(), 2);
        let names: Vec<_> = results.iter().map(|r| r.report.module.as_str()).collect();
        assert_eq!(names, vec!["bar", "foo"]); // sorted
        cleanup(&tmp);
    }

    #[test]
    fn discover_skips_malformed_manifest() {
        let tmp = tempdir();
        let crates = tmp.join("crates");
        let bad = crates.join("cave-broken");
        fs::create_dir_all(bad.join("src")).unwrap();
        fs::write(
            bad.join("parity.manifest.toml"),
            "this is not = valid [[ toml",
        )
        .unwrap();
        write_manifest(&crates.join("cave-good"), "good");

        let results = discover_workspace(&tmp);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].report.module, "good");
        cleanup(&tmp);
    }

    #[test]
    fn discover_returns_empty_for_missing_crates_dir() {
        let tmp = tempdir();
        // no crates/ dir at all
        let results = discover_workspace(&tmp);
        assert!(results.is_empty());
        cleanup(&tmp);
    }

    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "cave-parity-discover-{}-{}",
            std::process::id(),
            unique_suffix(),
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn cleanup(p: &Path) {
        let _ = std::fs::remove_dir_all(p);
    }

    fn unique_suffix() -> u128 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }
}
