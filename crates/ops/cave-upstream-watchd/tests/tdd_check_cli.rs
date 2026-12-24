// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The command line of `cave-tdd-check`, run as the program it is, and the
//! command lines the CI job "TDD-strict gate" has for it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) {
    let done = Command::new("git")
        .current_dir(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
}

/// A repository with a `main` and one commit per file on the branch `work`,
/// which is checked out.
fn branch_with(files: &[&str]) -> TempDir {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
    git(repo, &["checkout", "-q", "-b", "work"]);
    for file in files {
        let path = repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "// text\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", file]);
    }
    dir
}

/// A test first, then the code.
fn good_branch() -> TempDir {
    branch_with(&[
        "crates/ops/cave-foo/tests/foo.rs",
        "crates/ops/cave-foo/src/lib.rs",
    ])
}

fn check(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cave-tdd-check"))
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap()
}

fn report(done: &Output) -> serde_json::Value {
    serde_json::from_slice(&done.stdout).unwrap_or_else(|e| panic!("{e}: {done:?}"))
}

#[test]
fn tests_pass_takes_a_value() {
    let repo = good_branch();
    for (args, passed) in [
        (&["--json"][..], true),
        (&["--json", "--tests-pass"], true),
        (&["--tests-pass", "--json"], true),
        (&["--json", "--tests-pass=true"], true),
        (&["--json", "--tests-pass", "true"], true),
        (&["--json", "--tests-pass=false"], false),
        (&["--json", "--tests-pass", "false"], false),
    ] {
        let done = check(repo.path(), args);
        let report = report(&done);
        assert_eq!(report["tests_pass"], passed, "{args:?}: {report}");
        assert_eq!(report["pass"], passed, "{args:?}: {report}");
        assert_eq!(report["tdd"]["test_first"], true, "{args:?}: {report}");
        let code = if passed { 0 } else { 1 };
        assert_eq!(done.status.code(), Some(code), "{args:?}");
    }
}

#[test]
fn another_value_is_refused() {
    let repo = good_branch();
    for arg in ["--tests-pass=maybe", "--tests-pass=1", "--tests-pass="] {
        let done = check(repo.path(), &[arg]);
        assert_eq!(done.status.code(), Some(2), "{arg}: {done:?}");
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        assert!(said.contains("true, false"), "{arg}: {said}");
    }
}

/// `--soft` says that the parity ratio is not part of the verdict. It must not
/// let anything else through.
#[test]
fn soft_does_not_change_the_verdict() {
    let good = good_branch();
    let code_first = branch_with(&["crates/ops/cave-foo/src/lib.rs"]);
    for (repo, code) in [(&good, 0), (&code_first, 1)] {
        for args in [&[][..], &["--soft"], &["--soft", "--json"]] {
            let done = check(repo.path(), args);
            assert_eq!(done.status.code(), Some(code), "{args:?}: {done:?}");
        }
    }
    let done = check(good.path(), &["--soft", "--tests-pass=false"]);
    assert_eq!(done.status.code(), Some(1), "{done:?}");
}

/// The calls of the program in `.github/workflows/parity-tdd.yml`, each as its
/// arguments, with `main` for the base that the job looks up and `tests_pass` for
/// the result of the tests that it has run.
fn calls_of_the_ci_job(tests_pass: &str) -> Vec<Vec<String>> {
    let workflow = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .map(|dir| dir.join(".github/workflows/parity-tdd.yml"))
        .find(|path| path.is_file())
        .expect("the workflow of the TDD gate");
    let text = std::fs::read_to_string(workflow).unwrap();
    assert!(text.contains("TESTS_PASS: ${{ steps.tests.outcome == 'success' }}"));
    let joined = text.replace("\\\n", " ");
    joined
        .lines()
        .filter_map(|line| line.trim().strip_prefix("./target/debug/cave-tdd-check "))
        .map(|call| {
            call.split('>')
                .next()
                .unwrap()
                .replace("${{ steps.base.outputs.base }}", "main")
                .replace("$BASE", "main")
                .replace("$TESTS_PASS", tests_pass)
                .replace('"', "")
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
        .collect()
}

#[test]
fn the_calls_of_the_ci_job_are_understood() {
    let calls = calls_of_the_ci_job("true");
    assert_eq!(calls.len(), 2, "{calls:?}");
    let good = good_branch();
    let code_first = branch_with(&["crates/ops/cave-foo/src/lib.rs"]);
    for call in &calls {
        let args: Vec<&str> = call.iter().map(String::as_str).collect();
        assert!(args.contains(&"--tests-pass=true"), "{args:?}");
        let done = check(good.path(), &args);
        assert_eq!(done.status.code(), Some(0), "{args:?}: {done:?}");
        let done = check(code_first.path(), &args);
        assert_eq!(done.status.code(), Some(1), "{args:?}: {done:?}");
    }
    // The first call has the result of the tests that the job runs itself.
    let after_a_failure = &calls_of_the_ci_job("false")[0];
    let args: Vec<&str> = after_a_failure.iter().map(String::as_str).collect();
    let done = check(good.path(), &args);
    assert_eq!(done.status.code(), Some(1), "{args:?}: {done:?}");
}
