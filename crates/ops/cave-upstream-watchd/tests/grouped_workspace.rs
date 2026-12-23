// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The daemon and its gates on a workspace whose crates sit in area folders
//! (`crates/<area>/<crate>`).

use cave_upstream_watchd::changelog::Changelog;
use cave_upstream_watchd::diff::Severity;
use cave_upstream_watchd::event::GapEvent;
use cave_upstream_watchd::prompt::{PortContext, build_prompt};
use cave_upstream_watchd::tdd::classifier::module_of;
use cave_upstream_watchd::tdd::{ShellGitInspector, TddFinding, analyze_tdd_compliance};
use cave_upstream_watchd::tracked::load_from_workspace;
use cave_upstream_watchd::{CharterV2Gate, TrackedProject};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn upstream(repo: &str, version: &str) -> String {
    format!("[upstream]\norg = \"example\"\nrepo = \"{repo}\"\nversion = \"{version}\"\n")
}

fn tracked(root: &Path) -> Vec<(String, String, Option<String>)> {
    load_from_workspace(root)
        .unwrap()
        .into_iter()
        .map(
            |TrackedProject {
                 cave_module,
                 github_repo,
                 current_pin,
                 ..
             }| (cave_module, github_repo, current_pin),
        )
        .collect()
}

#[test]
fn upstreams_of_crates_in_area_folders_are_tracked() {
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        "crates/compute/cave-grouped/parity.manifest.toml",
        &upstream("grouped", "v1.0.0"),
    );
    write(
        ws.path(),
        "crates/cave-flat/parity.manifest.toml",
        &upstream("flat", "v2.0.0"),
    );
    // Not a crate of the workspace, but a sample in the tests of one.
    write(ws.path(), "crates/ops/cave-tool/Cargo.toml", "\n");
    write(
        ws.path(),
        "crates/ops/cave-tool/tests/parity.manifest.toml",
        &upstream("sample", "v3.0.0"),
    );

    let project = |name: &str, repo: &str, pin: &str| {
        (name.to_string(), repo.to_string(), Some(pin.to_string()))
    };
    assert_eq!(
        tracked(ws.path()),
        [
            project("cave-flat", "example/flat", "v2.0.0"),
            project("cave-grouped", "example/grouped", "v1.0.0"),
        ]
    );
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
fn this_repository_has_upstreams_to_watch() {
    let found = tracked(&repository());
    assert!(found.len() > 50, "{} projects: {found:?}", found.len());
    let etcd = found.iter().find(|(name, ..)| name == "cave-etcd");
    assert_eq!(etcd.map(|(_, repo, _)| repo.as_str()), Some("etcd-io/etcd"));
}

/// Takes what is written to the log.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_manifest_that_cannot_be_read_is_named_in_the_log() {
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        "crates/ops/cave-good/parity.manifest.toml",
        &upstream("good", "v1.0.0"),
    );
    let bytes = ws.path().join("crates/ops/cave-bytes/parity.manifest.toml");
    std::fs::create_dir_all(bytes.parent().unwrap()).unwrap();
    std::fs::write(&bytes, [0xff, 0xfe, 0x00]).unwrap();

    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let found = tracing::subscriber::with_default(subscriber, || tracked(ws.path()));

    assert_eq!(found.len(), 1, "the others are still tracked: {found:?}");
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("WARN"), "{log:?}");
    assert!(log.contains(&bytes.display().to_string()), "{log:?}");
}

#[test]
fn the_gate_reads_the_ratio_of_a_crate_in_an_area_folder() {
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        "crates/compute/cave-grouped/parity.manifest.toml",
        "[parity]\nfill_ratio = 0.25\n",
    );
    let gate = CharterV2Gate::new(ws.path().to_path_buf());
    assert_eq!(gate.read_fill_ratio("cave-grouped").unwrap(), Some(0.25));
    assert!(gate.read_fill_ratio("cave-unknown").is_err());
    assert!(gate.read_fill_ratio("compute/cave-grouped").is_err());
}

#[test]
fn the_prompt_names_the_folder_the_crates_are_in() {
    let event = GapEvent::new(
        "cave-etcd",
        "etcd-io/etcd",
        Some("v3.6.0".into()),
        "v3.7.0",
        Severity::Minor,
        None,
        None,
        Changelog::default(),
        chrono::Utc::now(),
    );
    let prompt = build_prompt(
        &event,
        &PortContext {
            crate_name: "cave-etcd".into(),
            current_fill_ratio: Some(0.5),
            upstream_org_repo: "etcd-io/etcd".into(),
            unmapped_modules: vec![],
            target_branch: None,
        },
    );
    assert!(
        prompt.contains("crates/<area>/cave-etcd/parity.manifest.toml"),
        "{prompt}"
    );
    assert!(!prompt.contains("crates/cave-etcd"), "{prompt}");
}

#[test]
fn the_module_of_a_file_is_its_crate_and_not_its_area() {
    for (file, module) in [
        ("crates/ops/cave-foo/src/lib.rs", "crates/ops/cave-foo"),
        (
            "crates/ops/cave-foo/tests/sub/bar.rs",
            "crates/ops/cave-foo",
        ),
        ("crates/ops/cave-foo/build.rs", "crates/ops/cave-foo"),
        ("crates/ops/cave-foo/Cargo.toml", "crates/ops/cave-foo"),
        // The layout before the workspace was grouped.
        ("crates/cave-foo/src/lib.rs", "crates/cave-foo"),
        ("crates/cave-foo/src/inner/m.rs", "crates/cave-foo"),
        ("crates/cave-foo/tests/bar.rs", "crates/cave-foo"),
        ("crates/cave-foo/benches/b.rs", "crates/cave-foo"),
        ("crates/cave-foo/examples/e.rs", "crates/cave-foo"),
        ("crates/cave-foo/build.rs", "crates/cave-foo"),
    ] {
        assert_eq!(module_of(file), module, "{file}");
    }
}

/// With the area taken for the module, a test in one crate vouched for the code
/// of every other crate of its area.
#[test]
fn a_test_in_one_crate_does_not_cover_another_crate_of_the_area() {
    let repo = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .current_dir(repo.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {done:?}");
    };
    let commit = |path: &str| {
        write(repo.path(), path, "// text\n");
        git(&["add", "."]);
        git(&["commit", "-q", "-m", path]);
    };
    git(&["init", "-q", "-b", "main"]);
    commit("README.md");
    git(&["checkout", "-q", "-b", "work"]);
    commit("crates/ops/cave-one/tests/one.rs");
    commit("crates/ops/cave-one/src/lib.rs");
    commit("crates/ops/cave-two/src/lib.rs");

    let inspector = ShellGitInspector::new(repo.path());
    let verdict = analyze_tdd_compliance(&inspector, "main", "work", true).unwrap();
    assert!(!verdict.test_first);
    let without_test: Vec<&str> = verdict
        .details
        .violations
        .iter()
        .filter_map(|v| match v {
            TddFinding::ImplWithoutPriorTest { module, .. } => Some(module.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(without_test, ["crates/ops/cave-two"]);
}
