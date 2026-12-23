// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `/admin/compliance` and `/admin/upstream` on a workspace whose crates sit in
//! area folders (`crates/<area>/<crate>`), and what becomes of a parity manifest
//! that gives no report.

use cave_kernel::parity::scan_workspace;
use cave_portal::admin::compliance::{
    ComplianceViewError, analyse_crate, build_crate_detail, build_snapshot, discover_crate_names,
    recent_commits_for_crate, scan_ignored_tests, workspace_root,
};
use cave_portal::admin::permission::{Permission, Persona, RequestCtx};
use cave_portal::admin::state::AdminState;
use cave_portal::admin::upstream::{
    build_parity_index_at, build_tracker_rows, render, render_manifest_problems,
    render_tracker_section,
};
use cave_upstream::TRACKED_PROJECTS;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const TOY_MANIFEST: &str = "\
[upstream]
org = \"example\"
repo = \"toy\"
version = \"v1.2.3\"

[module]
name = \"toy\"

[parity]
fill_ratio = 0.5
";

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// `cave-toy` in an area, `cave-flat` directly below `crates`, and the two
/// crates the page looks into for the other tracks.
fn workspace() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(root, "crates/data/cave-toy/Cargo.toml", "[package]\n");
    write(
        root,
        "crates/data/cave-toy/src/lib.rs",
        "#[test]\n#[ignore = \"needs a server\"]\nfn later() {}\n",
    );
    write(
        root,
        "crates/data/cave-toy/parity.manifest.toml",
        TOY_MANIFEST,
    );
    write(root, "crates/cave-flat/Cargo.toml", "[package]\n");
    write(root, "crates/cave-flat/src/lib.rs", "\n");
    write(root, "crates/ops/cave-portal/Cargo.toml", "[package]\n");
    write(root, "crates/ops/cave-portal/src/admin/toy.rs", "\n");
    write(root, "crates/ops/cave-cli/Cargo.toml", "[package]\n");
    write(
        root,
        "crates/ops/cave-cli/src/main.rs",
        "const TOY: &str = \"/api/toy/list\";\n",
    );
    write(root, "observability/alerts/cave-toy.yml", "\n");
    write(root, "observability/dashboards/cave-toy.json", "{}\n");
    dir
}

fn platform() -> RequestCtx {
    RequestCtx::developer_as(
        "platform",
        &[Permission::UpstreamRead],
        Persona::PlatformAdmin,
    )
}

#[test]
fn the_matrix_has_the_crates_of_every_area_and_no_area() {
    let ws = workspace();
    assert_eq!(
        discover_crate_names(ws.path()),
        ["cave-cli", "cave-flat", "cave-portal", "cave-toy"]
    );
}

#[test]
fn the_tracks_of_a_crate_in_an_area_are_found() {
    let ws = workspace();
    let toy = analyse_crate(ws.path(), "cave-toy").unwrap();
    assert_eq!(toy.backend_test_count, 1);
    assert_eq!(toy.upstream_version.as_deref(), Some("v1.2.3"));
    assert_eq!(toy.upstream_org_repo.as_deref(), Some("example/toy"));
    assert!(toy.portal_admin_present, "crates/ops/cave-portal");
    assert!(toy.cavectl_subcommand_present, "crates/ops/cave-cli");
    assert_eq!(toy.four_track_score, 100);

    let flat = analyse_crate(ws.path(), "cave-flat").unwrap();
    assert!(!flat.portal_admin_present && !flat.cavectl_subcommand_present);
}

#[test]
fn a_snapshot_leaves_no_crate_of_an_area_out() {
    let ws = workspace();
    let names = discover_crate_names(ws.path());
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let snapshot = build_snapshot(ws.path(), &names).unwrap();
    assert_eq!(snapshot.crates.len(), names.len());
}

#[test]
fn the_detail_page_of_a_crate_in_an_area_has_its_manifest_and_its_files() {
    let ws = workspace();
    let detail = build_crate_detail(ws.path(), "cave-toy").unwrap();
    assert_eq!(detail.parity_manifest_raw.as_deref(), Some(TOY_MANIFEST));

    let ignored = scan_ignored_tests(ws.path(), "cave-toy");
    assert_eq!(ignored, detail.ignored_tests);
    assert_eq!(ignored.len(), 1);
    assert_eq!(ignored[0].name, "later");
    assert_eq!(ignored[0].file, "crates/data/cave-toy/src/lib.rs");
}

#[test]
fn the_commits_of_a_crate_in_an_area_are_found() {
    let ws = workspace();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .arg("-C")
            .arg(ws.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {done:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "crates/data"]);
    git(&["commit", "-q", "-m", "the toy"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "everything else"]);

    let rows = recent_commits_for_crate(ws.path(), "cave-toy", 10);
    let subjects: Vec<&str> = rows.iter().map(|r| r.subject.as_str()).collect();
    assert_eq!(subjects, ["the toy"]);
    // Without a folder there is no path to ask for, and git would take none
    // to mean the whole history.
    assert_eq!(recent_commits_for_crate(ws.path(), "cave-none", 10), []);
}

#[test]
fn a_crate_name_is_not_taken_for_a_path() {
    let ws = workspace();
    write(ws.path(), "outside/Cargo.toml", "[package]\n");
    write(ws.path(), "outside/parity.manifest.toml", TOY_MANIFEST);
    for name in ["../outside", "data/cave-toy", "data/../../outside", ".."] {
        let answer = build_crate_detail(ws.path(), name);
        assert!(
            matches!(answer, Err(ComplianceViewError::BadRoot(_))),
            "{name}: {answer:?}"
        );
        assert_eq!(scan_ignored_tests(ws.path(), name), [], "{name}");
    }
}

#[test]
fn a_manifest_that_gives_no_report_is_shown_with_the_reason() {
    let ws = workspace();
    // cave-etcd is one of the tracked projects.
    write(ws.path(), "crates/compute/cave-etcd/Cargo.toml", "\n");
    write(
        ws.path(),
        "crates/compute/cave-etcd/parity.manifest.toml",
        "[module]\nname = \"<etcd>\"\n\n[[surfaces]]\nkind = \"http\"\n",
    );
    let index = build_parity_index_at(ws.path());
    assert!(index.reports.contains_key("cave-toy"));
    assert_eq!(index.problems.len(), 1, "{:?}", index.problems);

    let section = render_manifest_problems(&platform(), ws.path(), &index.problems);
    assert!(
        section.contains("crates/compute/cave-etcd/parity.manifest.toml"),
        "{section}"
    );
    assert!(section.contains("missing field"), "{section}");
    assert!(
        !section.contains(&ws.path().display().to_string()),
        "the path is the one in the repository: {section}"
    );

    // In the table such a crate is told from one that has no manifest.
    let rows = build_tracker_rows(TRACKED_PROJECTS, &index);
    let row = |name: &str| {
        let row = rows.iter().find(|r| r.cave_crate == name).unwrap().clone();
        render_tracker_section(&platform(), &[row])
    };
    let etcd = row("cave-etcd");
    assert!(etcd.contains("unusable manifest"), "{etcd}");
    assert!(!etcd.contains("no manifest"), "{etcd}");
    let other = row("cave-net");
    assert!(other.contains("no manifest"), "{other}");
    assert!(!other.contains("unusable manifest"), "{other}");
}

#[test]
fn the_reason_is_shown_as_text() {
    let ws = workspace();
    write(
        ws.path(),
        "crates/ops/cave-odd/parity.manifest.toml",
        "\"<b>\" = 1\n\"<b>\" = 2\n",
    );
    let index = build_parity_index_at(ws.path());
    assert!(index.problems[0].reason.contains("<b>"), "{index:?}");
    let section = render_manifest_problems(&platform(), ws.path(), &index.problems);
    assert!(section.contains("&lt;b&gt;"), "{section}");
    assert!(!section.contains("<b>"), "{section}");
}

#[test]
fn the_problems_are_for_the_platform_admin_and_only_if_there_are_any() {
    let ws = workspace();
    let none = build_parity_index_at(ws.path()).problems;
    assert_eq!(render_manifest_problems(&platform(), ws.path(), &none), "");

    write(ws.path(), "crates/ops/cave-odd/parity.manifest.toml", "=");
    let one = build_parity_index_at(ws.path()).problems;
    assert_ne!(render_manifest_problems(&platform(), ws.path(), &one), "");
    let tenant =
        RequestCtx::developer_as("tenant1", &[Permission::UpstreamRead], Persona::TenantAdmin);
    assert_eq!(render_manifest_problems(&tenant, ws.path(), &one), "");
}

/// The page as it is served, on this repository: what the kernel cannot use is
/// on it, whatever that is at the moment.
#[test]
fn the_page_for_this_repository_has_reports_and_names_every_problem() {
    let root = workspace_root();
    let index = build_parity_index_at(&root);
    assert!(index.reports.contains_key("cave-net"));
    let net = build_tracker_rows(TRACKED_PROJECTS, &index)
        .into_iter()
        .find(|r| r.cave_crate == "cave-net")
        .unwrap();
    assert!(net.parity_overall >= 0.0, "{net:?}");

    let html = render(&AdminState::seeded(), &platform()).unwrap();
    for problem in scan_workspace(&root).problems {
        let path = problem.path.strip_prefix(&root).unwrap();
        assert!(html.contains(path.to_str().unwrap()), "{problem}");
    }
}
