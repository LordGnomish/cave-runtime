// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Where the parity manifests of a workspace are looked for, and what becomes
//! of one that gives no report.
//!
//! The crates sit in area folders (`crates/<area>/<crate>`) since the workspace
//! was grouped; the flat layout (`crates/<crate>`) is still read, as
//! `scripts/build-parity-index.py` does.

use cave_kernel::parity::{crate_dirs, discover_workspace, find_crate_dir, scan_workspace};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A folder of its own for one test, removed at the end.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "parity-discovery-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("crates")).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// A manifest for `module` in `folder`.
    fn manifest(&self, folder: &str, module: &str) -> PathBuf {
        self.write(
            &format!("{folder}/parity.manifest.toml"),
            &format!("[module]\nname = \"{module}\"\n"),
        )
    }

    /// What a crate folder holds, without a manifest.
    fn crate_folder(&self, folder: &str) {
        self.write(&format!("{folder}/Cargo.toml"), "[package]\n");
        self.write(&format!("{folder}/src/lib.rs"), "pub fn placeholder() {}\n");
    }

    fn modules(&self) -> Vec<String> {
        scan_workspace(&self.0)
            .reports
            .into_iter()
            .map(|d| d.report.module)
            .collect()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The root of the repository this test is compiled in.
fn repository() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !(dir.join("Cargo.lock").is_file() && dir.join("crates").is_dir()) {
        assert!(
            dir.pop(),
            "no workspace above {}",
            env!("CARGO_MANIFEST_DIR")
        );
    }
    dir
}

#[test]
fn crates_are_found_in_area_folders_and_directly_below_crates() {
    let ws = Workspace::new();
    ws.crate_folder("crates/compute/cave-grouped");
    let grouped = ws.manifest("crates/compute/cave-grouped", "grouped");
    ws.crate_folder("crates/cave-flat");
    let flat = ws.manifest("crates/cave-flat", "flat");

    let found = scan_workspace(&ws.0);
    let paths: Vec<_> = found.reports.iter().map(|d| &d.manifest_path).collect();
    assert_eq!(paths, [&flat, &grouped], "sorted by the name of the module");
    assert!(found.problems.is_empty(), "{:?}", found.problems);
}

#[test]
fn a_manifest_is_enough_to_make_a_folder_a_crate() {
    let ws = Workspace::new();
    ws.manifest("crates/ops/cave-only-a-manifest", "only");
    assert_eq!(ws.modules(), ["only"]);
}

#[test]
fn manifests_in_other_places_are_not_parity_manifests_of_the_workspace() {
    let ws = Workspace::new();
    ws.crate_folder("crates/ops/cave-grouped");
    ws.manifest("crates/ops/cave-grouped", "grouped");
    ws.crate_folder("crates/cave-flat");
    ws.manifest("crates/cave-flat", "flat");
    // A crate that ships no manifest, but has some among its tests: its
    // folders are one level below `crates`, where an area has its crates.
    ws.crate_folder("crates/cave-without");

    for (n, folder) in [
        "crates",
        "crates/ops/cave-grouped/tests",
        "crates/ops/cave-grouped/tests/fixtures",
        "crates/ops/cave-grouped/target/package",
        "crates/cave-flat/tests",
        "crates/cave-flat/fixtures/cave-sample",
        "crates/cave-without/tests",
        "crates/target",
        "crates/target/debug",
        "crates/ops/target",
        "crates/.cache/cave-copy",
        "crates/ops/.cave-copy",
        "tools/cave-tool",
        "target/package/cave-grouped",
    ]
    .iter()
    .enumerate()
    {
        ws.manifest(folder, &format!("elsewhere-{n}"));
    }

    assert_eq!(ws.modules(), ["flat", "grouped"]);
}

#[test]
fn a_manifest_in_an_area_folder_does_not_hide_the_crates_of_the_area() {
    let ws = Workspace::new();
    ws.crate_folder("crates/ops/cave-grouped");
    ws.manifest("crates/ops/cave-grouped", "grouped");
    ws.manifest("crates/ops", "ops");
    assert_eq!(ws.modules(), ["grouped", "ops"]);
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    use std::os::unix::fs::symlink;
    let ws = Workspace::new();
    ws.crate_folder("crates/ops/cave-real");
    ws.manifest("crates/ops/cave-real", "real");
    // Back to the top, to the area, and to the crate under a second name.
    symlink("..", ws.0.join("crates/up")).unwrap();
    symlink("../ops", ws.0.join("crates/ops/again")).unwrap();
    symlink("cave-real", ws.0.join("crates/ops/cave-second-name")).unwrap();
    symlink("ops/cave-real", ws.0.join("crates/cave-third-name")).unwrap();

    assert_eq!(ws.modules(), ["real"]);
    assert_eq!(crate_dirs(&ws.0), [ws.0.join("crates/ops/cave-real")]);
}

#[test]
fn a_manifest_that_does_not_parse_is_returned_with_the_reason() {
    let ws = Workspace::new();
    ws.manifest("crates/ops/cave-good", "good");
    let broken = ws.write(
        "crates/ops/cave-broken/parity.manifest.toml",
        "[module]\nname = \"broken\"\n\nthis is not = valid [[ toml\n",
    );
    let incomplete = ws.write(
        "crates/ops/cave-incomplete/parity.manifest.toml",
        "[parity]\nfill_ratio = 1.0\n",
    );

    let found = scan_workspace(&ws.0);
    assert_eq!(found.reports.len(), 1);
    assert_eq!(found.reports[0].report.module, "good");

    let paths: Vec<_> = found.problems.iter().map(|p| &p.path).collect();
    assert_eq!(paths, [&broken, &incomplete], "sorted by path");
    assert!(
        found.problems[0].reason.starts_with("line 4: "),
        "names the line: {}",
        found.problems[0].reason
    );
    assert!(
        found.problems[1].reason.contains("missing field `module`"),
        "says what is missing: {}",
        found.problems[1].reason
    );
    for p in &found.problems {
        assert!(!p.reason.contains('\n'), "one line: {:?}", p.reason);
        let shown = p.to_string();
        assert!(shown.contains(&p.path.display().to_string()), "{shown}");
        assert!(shown.contains(&p.reason), "{shown}");
    }
}

#[test]
fn a_manifest_that_cannot_be_read_is_returned_with_the_reason() {
    let ws = Workspace::new();
    // Not text, and not a file. (No case with file permissions: the tests may
    // run as root, whom they do not stop.)
    let bytes = ws.0.join("crates/ops/cave-bytes/parity.manifest.toml");
    fs::create_dir_all(bytes.parent().unwrap()).unwrap();
    fs::write(&bytes, [0xff, 0xfe, 0x00]).unwrap();
    let folder = ws.0.join("crates/ops/cave-folder/parity.manifest.toml");
    fs::create_dir_all(&folder).unwrap();

    let found = scan_workspace(&ws.0);
    assert!(found.reports.is_empty());
    let paths: Vec<_> = found.problems.iter().map(|p| &p.path).collect();
    assert_eq!(paths, [&bytes, &folder]);
    assert!(found.problems.iter().all(|p| !p.reason.is_empty()));
}

#[cfg(unix)]
#[test]
fn a_manifest_that_is_a_link_to_nothing_is_returned_with_the_reason() {
    let ws = Workspace::new();
    ws.crate_folder("crates/ops/cave-dangling");
    let link = ws.0.join("crates/ops/cave-dangling/parity.manifest.toml");
    std::os::unix::fs::symlink("gone.toml", &link).unwrap();

    let found = scan_workspace(&ws.0);
    assert!(found.reports.is_empty());
    assert_eq!(found.problems.len(), 1);
    assert_eq!(found.problems[0].path, link);
}

#[test]
fn a_folder_that_is_missing_or_empty_gives_nothing() {
    let ws = Workspace::new();
    let found = scan_workspace(&ws.0);
    assert!(found.reports.is_empty() && found.problems.is_empty());

    let found = scan_workspace(ws.0.join("no-such-folder"));
    assert!(found.reports.is_empty() && found.problems.is_empty());
}

#[test]
fn a_crates_entry_that_is_not_a_folder_is_a_problem() {
    let ws = Workspace::new();
    fs::remove_dir(ws.0.join("crates")).unwrap();
    let crates = ws.write("crates", "a file");
    let found = scan_workspace(&ws.0);
    assert!(found.reports.is_empty());
    assert_eq!(found.problems.len(), 1, "{:?}", found.problems);
    assert_eq!(found.problems[0].path, crates);
}

#[test]
fn discover_workspace_gives_the_reports_of_the_scan() {
    let ws = Workspace::new();
    ws.manifest("crates/ops/cave-b", "b");
    ws.manifest("crates/cave-a", "a");
    ws.write("crates/ops/cave-broken/parity.manifest.toml", "=");
    let names: Vec<_> = discover_workspace(&ws.0)
        .into_iter()
        .map(|d| d.report.module)
        .collect();
    assert_eq!(names, ["a", "b"]);
}

#[test]
fn a_crate_is_found_by_its_name() {
    let ws = Workspace::new();
    ws.crate_folder("crates/ops/cave-grouped");
    ws.crate_folder("crates/cave-flat");
    ws.manifest("crates/data/cave-only-a-manifest", "only");
    let dir = |name: &str| find_crate_dir(&ws.0, name);

    let at = |path: &str| Some(ws.0.join(path));
    assert_eq!(dir("cave-grouped"), at("crates/ops/cave-grouped"));
    assert_eq!(dir("cave-flat"), at("crates/cave-flat"));
    assert_eq!(
        dir("cave-only-a-manifest"),
        at("crates/data/cave-only-a-manifest")
    );
    assert_eq!(dir("cave-unknown"), None);
    assert_eq!(dir("ops"), None, "an area is not a crate");
}

#[test]
fn a_crate_name_is_a_name_and_not_a_path() {
    let ws = Workspace::new();
    ws.crate_folder("crates/ops/cave-grouped");
    ws.crate_folder("outside");
    for name in [
        "",
        ".",
        "..",
        "ops/cave-grouped",
        "../outside",
        "ops/../../outside",
        "cave-grouped/",
        "cave-grouped/src",
    ] {
        assert_eq!(find_crate_dir(&ws.0, name), None, "{name:?}");
    }
    let absolute = ws.0.join("outside");
    assert_eq!(find_crate_dir(&ws.0, absolute.to_str().unwrap()), None);
}

/// Every manifest of this repository is either a report or a problem. The list
/// to compare with is made without the code under test.
#[test]
fn no_manifest_of_this_repository_is_left_out() {
    fn folders(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect()
    }
    let root = repository();
    let on_disk: BTreeSet<PathBuf> = folders(&root.join("crates"))
        .iter()
        .flat_map(|area| folders(area))
        .map(|dir| dir.join("parity.manifest.toml"))
        .filter(|p| p.is_file())
        .collect();
    assert!(on_disk.len() > 100, "{} manifests on disk", on_disk.len());

    let found = scan_workspace(&root);
    let seen: Vec<PathBuf> = found
        .reports
        .iter()
        .map(|d| d.manifest_path.clone())
        .chain(found.problems.iter().map(|p| p.path.clone()))
        .collect();
    assert_eq!(seen.len(), on_disk.len(), "each of them once");
    assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), on_disk);
    assert!(
        found.reports.len() > found.problems.len(),
        "most of them give a report; {} do not: {:?}",
        found.problems.len(),
        found.problems
    );
}
