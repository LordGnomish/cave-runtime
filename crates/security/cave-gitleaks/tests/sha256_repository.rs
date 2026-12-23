// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The history of a repository whose objects have SHA-256 names
//! (`git init --object-format=sha256`) is scanned like any other.

use cave_gitleaks::detect::Detector;
use cave_gitleaks::git_walker::scan_repo_history;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=test", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
    String::from_utf8(done.stdout).unwrap().trim().to_string()
}

#[test]
fn the_history_of_a_sha256_repository_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "--object-format=sha256"]);
    std::fs::write(repo.join("ok.txt"), "nothing here\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "first"]);
    std::fs::write(repo.join("leak.txt"), "leak = AKIAIOSFODNN7EXAMPLE\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "second"]);
    // Gone from the working tree, still in the history.
    git(repo, &["rm", "-q", "leak.txt"]);
    git(repo, &["commit", "-q", "-m", "third"]);
    let second = git(repo, &["rev-parse", "HEAD~1"]);
    assert_eq!(second.len(), 64);

    let findings = scan_repo_history(repo, &Detector::with_builtins(), None).unwrap();
    let aws: Vec<_> = findings
        .iter()
        .filter(|f| f.rule_id == "aws-access-token")
        .collect();
    assert_eq!(aws.len(), 1, "{findings:?}");
    assert_eq!(aws[0].commit, second);
    assert_eq!(aws[0].file, "leak.txt");
    assert_eq!(aws[0].start_line, 1);
    assert!(aws[0].message.starts_with("second"));
}
