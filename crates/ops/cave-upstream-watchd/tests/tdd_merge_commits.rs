// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Merge commits in the TDD analyzer. On a pull request GitHub checks out a
//! merge commit of its own making, so the last commit of the range is always
//! one. It brings the work of commits that are judged one by one already, and
//! counts only for what it changes itself.

use cave_upstream_watchd::tdd::{
    CommitKind, ShellGitInspector, TddCompliance, TddFinding, analyze_tdd_compliance,
};
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// A file that `main` and the branch both change, at different ends. Git merges
/// that by itself, and the result is that of neither side.
const SHARED: &str = "crates/ops/cave-foo/src/shared.rs";
/// A file that only the merge commit brings, in a folder no branch touches.
const SLIPPED_IN: &str = "crates/data/cave-bar/src/lib.rs";

struct Repo(TempDir);

impl Repo {
    fn new() -> Self {
        let repo = Self(TempDir::new().unwrap());
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit(SHARED, "// 1\n// 2\n// 3\n// 4\n// 5\n// 6\n");
        repo
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn git(&self, args: &[&str]) {
        let done = Command::new("git")
            .current_dir(self.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {done:?}");
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self.git(&["add", file]);
    }

    fn commit(&self, file: &str, text: &str) {
        self.write(file, text);
        self.git(&["commit", "-q", "-m", file]);
    }

    /// A branch from `main` with a test and then the code.
    fn work(&self) {
        self.git(&["checkout", "-q", "-b", "work", "main"]);
        self.commit("crates/ops/cave-foo/tests/foo.rs", "// test\n");
        self.write(SHARED, "// one\n// 2\n// 3\n// 4\n// 5\n// 6\n");
        self.commit("crates/ops/cave-foo/src/lib.rs", "// code\n");
    }

    /// What happens on `main` in the meantime: code without a test.
    fn main_goes_on(&self) {
        self.git(&["checkout", "-q", "main"]);
        self.write(SHARED, "// 1\n// 2\n// 3\n// 4\n// 5\n// six\n");
        self.commit("crates/ops/cave-other/src/lib.rs", "// code\n");
    }

    fn verdict(&self, base: &str, branch: &str) -> TddCompliance {
        let inspector = ShellGitInspector::new(self.path());
        analyze_tdd_compliance(&inspector, base, branch, true).unwrap()
    }
}

/// Whether the one complaint is about the code that the merge commit brings.
fn complains_only_about_what_slipped_in(verdict: &TddCompliance) -> bool {
    let without_test: Vec<_> = verdict
        .details
        .violations
        .iter()
        .filter_map(|v| match v {
            TddFinding::ImplWithoutPriorTest { module, .. } => Some(module),
            _ => None,
        })
        .collect();
    matches!(without_test[..], [module] if module.starts_with("crates/data"))
}

#[test]
fn the_merge_commit_of_a_pull_request_is_nobodys_work() {
    let repo = Repo::new();
    repo.work();
    repo.main_goes_on();
    repo.git(&["checkout", "-q", "--detach", "main"]);
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "Merge work into main",
        "work",
    ]);

    let merged = repo.verdict("main", "HEAD");
    let merge = merged.details.commits.last().unwrap();
    assert_eq!(merge.subject, "Merge work into main");
    assert_eq!(merge.kind, CommitKind::NonCode);
    assert!(merged.is_pass(), "{:?}", merged.details);
}

#[test]
fn a_merge_of_main_into_the_branch_is_not_the_work_of_the_branch() {
    let repo = Repo::new();
    repo.work();
    repo.main_goes_on();
    repo.git(&["checkout", "-q", "work"]);
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "Merge main into work",
        "main",
    ]);

    let verdict = repo.verdict("main", "work");
    let merge = verdict.details.commits.last().unwrap();
    assert_eq!(merge.kind, CommitKind::NonCode);
    assert!(verdict.is_pass(), "{:?}", verdict.details);
}

#[test]
fn what_a_merge_commit_changes_itself_is_judged() {
    let repo = Repo::new();
    repo.work();
    repo.main_goes_on();
    repo.git(&["checkout", "-q", "--detach", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "--no-commit", "work"]);
    repo.commit(SLIPPED_IN, "// slipped in\n");

    let verdict = repo.verdict("main", "HEAD");
    assert!(!verdict.test_first);
    assert!(
        complains_only_about_what_slipped_in(&verdict),
        "{:?}",
        verdict.details
    );
}

#[test]
fn a_merge_of_three_branches_is_judged_too() {
    let repo = Repo::new();
    for name in ["one", "two"] {
        repo.git(&["checkout", "-q", "-b", name, "main"]);
        repo.commit(&format!("crates/ops/cave-{name}/tests/t.rs"), "// test\n");
        repo.commit(&format!("crates/ops/cave-{name}/src/lib.rs"), "// code\n");
    }
    repo.main_goes_on();
    let merge_with = |more: Option<&str>| {
        repo.git(&["checkout", "-q", "--detach", "main"]);
        repo.git(&["merge", "-q", "--no-ff", "--no-commit", "one", "two"]);
        if let Some(file) = more {
            repo.write(file, "// slipped in\n");
        }
        repo.git(&["commit", "-q", "-m", "three"]);
        repo.verdict("main", "HEAD")
    };
    assert!(merge_with(None).is_pass());
    let verdict = merge_with(Some(SLIPPED_IN));
    assert!(
        complains_only_about_what_slipped_in(&verdict),
        "{:?}",
        verdict.details
    );
}

/// The work of a branch is on `main` as one commit, and the branch is brought
/// to the same content.
fn work_is_on_main() -> Repo {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "work", "main"]);
    // Nobody has written a test for it.
    repo.commit("crates/ops/cave-foo/src/old.rs", "// code\n");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--squash", "work"]);
    repo.git(&["commit", "-q", "-m", "the work of the branch (#1)"]);
    repo.commit("crates/ops/cave-other/src/lib.rs", "// code\n");
    repo.git(&["checkout", "-q", "work"]);
    repo.git(&["merge", "-q", "-s", "ours", "-m", "it is there", "main~"]);
    repo.git(&["merge", "-q", "-m", "and what followed", "main"]);
    repo
}

#[test]
fn a_branch_that_lives_on_is_judged_by_what_is_new() {
    let repo = work_is_on_main();
    repo.commit("crates/ops/cave-foo/tests/new.rs", "// test\n");
    repo.commit("crates/ops/cave-foo/src/new.rs", "// code\n");
    let verdict = repo.verdict("main", "work");
    assert!(verdict.is_pass(), "{:?}", verdict.details.violations);
    assert_eq!(verdict.details.commits.len(), 2);

    // As GitHub joins the two for a pull request.
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("README.md", "main goes on\n");
    repo.git(&["checkout", "-q", "-b", "joined"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "joined", "work"]);
    let verdict = repo.verdict("main", "joined");
    assert!(verdict.is_pass(), "{:?}", verdict.details.violations);

    repo.git(&["checkout", "-q", "work"]);
    repo.commit("crates/data/cave-bar/src/lib.rs", "// code\n");
    assert!(!repo.verdict("main", "work").is_pass());
}

#[test]
fn work_that_is_not_on_main_counts_after_a_merge_with_it() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "work", "main"]);
    repo.commit("crates/ops/cave-foo/src/lib.rs", "// code\n");
    repo.main_goes_on();
    repo.git(&["checkout", "-q", "work"]);
    repo.git(&["merge", "-q", "-m", "with main", "main"]);
    repo.commit("crates/ops/cave-foo/tests/foo.rs", "// test\n");
    assert!(!repo.verdict("main", "work").is_pass());
}

#[test]
fn work_that_comes_by_another_way_counts() {
    let repo = work_is_on_main();
    // Another branch begins at the old commit and brings its work again.
    repo.git(&["checkout", "-q", "-b", "other", "work~2"]);
    repo.commit("crates/data/cave-bar/tests/bar.rs", "// test\n");
    repo.git(&["checkout", "-q", "work"]);
    repo.git(&["merge", "-q", "-m", "the other one", "other"]);
    assert!(!repo.verdict("main", "work").is_pass());

    // The same when the other branch has joined with `main` in between.
    let repo = work_is_on_main();
    repo.git(&["checkout", "-q", "-b", "other", "work~2"]);
    repo.git(&["merge", "-q", "-m", "with main", "main"]);
    repo.commit("crates/ops/cave-foo/src/old.rs", "// more code\n");
    repo.git(&["checkout", "-q", "work"]);
    repo.git(&["merge", "-q", "-m", "the other one", "other"]);
    let verdict = repo.verdict("main", "work");
    assert!(
        verdict.details.commits.len() >= 4,
        "{:?}",
        verdict.details.commits
    );
}
