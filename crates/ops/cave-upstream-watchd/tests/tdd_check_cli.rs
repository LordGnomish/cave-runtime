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

/// The workflow of the gate, or another one.
fn workflow(name: &str) -> String {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .map(|dir| dir.join(".github/workflows").join(name))
        .find(|path| path.is_file())
        .expect(name);
    std::fs::read_to_string(file).unwrap()
}

/// Runs the script of a step of the CI job in `repo` as GitHub does, with a
/// `cargo` that only says what it is asked for, and ends as `cargo_ends` says.
fn run_step(repo: &Path, step: &str, base: &str, cargo_ends: u8) -> Output {
    let text = workflow("parity-tdd.yml");
    let (_, step) = text.split_once(&format!("- name: {step}\n")).unwrap();
    let (_, script) = step.split_once("run: |\n").unwrap();
    let script: Vec<&str> = script
        .lines()
        .map_while(|line| line.strip_prefix("          "))
        .collect();
    let script = script
        .join("\n")
        .replace("${{ steps.base.outputs.base }}", base)
        .replace(
            "./target/debug/cave-tdd-check",
            env!("CARGO_BIN_EXE_cave-tdd-check"),
        );
    Command::new("bash")
        .current_dir(repo)
        .envs([("BASE", base), ("TESTS_PASS", "true"), ("TESTED", "a b")])
        .env("GITHUB_OUTPUT", repo.join(".git/output"))
        .args([
            "-e",
            "-c",
            &format!("cargo() {{ echo cargo \"$@\"; return {cargo_ends}; }}\n{script}"),
        ])
        .output()
        .unwrap()
}

#[test]
fn the_ci_job_shows_its_report_when_it_refuses() {
    let step = "Run cave-tdd-check (soft mode)";
    let code_first = branch_with(&["crates/ops/cave-foo/src/lib.rs"]);
    for (repo, code) in [(&good_branch(), 0), (&code_first, 1)] {
        let done = run_step(repo.path(), step, "main", 0);
        assert_eq!(done.status.code(), Some(code), "{done:?}");
        assert_eq!(report(&done)["pass"], code == 0, "{done:?}");
        assert_eq!(report(&done)["tested"], serde_json::json!(["a", "b"]));
    }
}

#[test]
fn the_ci_job_tests_the_crates_that_change() {
    let step = "Tests of the crates that the pull request changes";
    let repo = good_branch();
    let handed_on = || std::fs::read_to_string(repo.path().join(".git/output")).unwrap();
    // The crate has no manifest yet, so there is nothing to test.
    let done = run_step(repo.path(), step, "main", 1);
    assert!(done.status.success(), "{done:?}");
    assert_eq!(handed_on(), "crates=\npassed=true\n");
    std::fs::write(
        repo.path().join("crates/ops/cave-foo/Cargo.toml"),
        "name = \"foo\"\n",
    )
    .unwrap();
    // A test that fails is handed on, so that the report of the gate has it.
    for (cargo_ends, passed) in [(0, true), (101, false)] {
        let done = run_step(repo.path(), step, "main", cargo_ends);
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success(), "{done:?}");
        let asked = format!("cargo test --locked --no-fail-fast -p=foo\npassed={passed}\n");
        assert!(said.ends_with(&asked), "{said}");
        let end = format!("\ncrates=foo\npassed={passed}\n");
        assert!(handed_on().ends_with(&end), "{}", handed_on());
    }
    // Nothing to compare with is a failure, and not a change of no crate.
    let done = run_step(repo.path(), step, "not-there", 0);
    assert!(!done.status.success(), "{done:?}");
}

/// It runs tests as the job "Test" of ci.yml does.
#[test]
fn the_ci_job_installs_what_the_tests_need() {
    let packages = |name: &str| -> Vec<String> {
        let text = workflow(name);
        let (_, list) = text.split_once("--no-install-recommends ").unwrap();
        let list = list.lines().next().unwrap();
        list.split_whitespace().map(str::to_string).collect()
    };
    let here = packages("parity-tdd.yml");
    for package in packages("ci.yml") {
        assert!(here.contains(&package), "{package} is not in {here:?}");
    }
}

#[test]
fn the_report_says_what_was_tested() {
    let repo = good_branch();
    let tested = |args: &[&str]| report(&check(repo.path(), args))["tested"].clone();
    assert_eq!(tested(&["--json"]), serde_json::Value::Null);
    assert_eq!(tested(&["--json", "--tested="]), serde_json::json!([]));
    assert_eq!(
        tested(&["--json", "--tested=a b"]),
        serde_json::json!(["a", "b"])
    );
    let done = check(repo.path(), &["--tested="]);
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(
        said.contains("no crate changed, so no test has run"),
        "{said}"
    );
}

/// Only the jobs of ci.yml write a cache of the workspace.
#[test]
fn the_ci_job_writes_no_cache_of_its_own() {
    let text = workflow("parity-tdd.yml");
    let caches = text.matches("Swatinem/rust-cache").count();
    assert!(caches > 0);
    for line in ["shared-key: ci-1.95", "save-if: false"] {
        assert_eq!(text.matches(line).count(), caches, "{line}");
    }
}

#[test]
fn a_stub_is_named() {
    let repo = good_branch();
    let file = "crates/ops/cave-foo/src/lib.rs";
    std::fs::write(repo.path().join(file), "fn later() {\n    todo!()\n}\n").unwrap();
    git(repo.path(), &["commit", "-q", "-a", "-m", "later"]);
    let done = check(repo.path(), &["--check-stubs", "--json"]);
    assert_eq!(done.status.code(), Some(1), "{done:?}");
    let stub = &report(&done)["stubs"][0];
    assert_eq!((&stub["path"], &stub["line"]), (&file.into(), &2.into()));
    let done = check(repo.path(), &["--check-stubs"]);
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains(&format!("{file}:2: todo!()")), "{said}");
}

/// The calls of the program in `.github/workflows/parity-tdd.yml`, each as its
/// arguments, with `main` for the base that the job looks up and `tests_pass` for
/// the result of the tests that it has run.
fn calls_of_the_ci_job(tests_pass: &str) -> Vec<Vec<String>> {
    let text = workflow("parity-tdd.yml");
    assert!(text.contains("TESTS_PASS: ${{ steps.tests.outputs.passed }}"));
    assert!(text.contains("TESTED: ${{ steps.tests.outputs.crates }}"));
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
