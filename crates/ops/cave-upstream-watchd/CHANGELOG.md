# Changelog — cave-upstream-watchd

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- For the TDD gate a change of comments alone, or of how lines are broken, is no
  change of code. What is looked for in the changed files stays the same.
- `cave-tdd-check --tested <crates>` puts into the report whose tests have run;
  an empty list says that there was nothing to test.
- The TDD gate refuses an `#[ignore]` that is new. One that `main` has for the
  same test in the same file stays as it is.
- The TDD gate looks for the stubs that rule 4 of README.md names, `todo!()` and
  `unimplemented!()`. It knows raw strings and both kinds of comments, and
  takes a folder that ends in `_tests` for tests.
- The TDD gate judges a branch that lives on after its work is on `main` as one
  commit by what came after the two had the same content. It names the stubs
  that it finds, and the CI job shows its report also when it refuses.
- The repository of this project is not among the ones that are watched.
- The tests of the queue for `claude` bring a program of their own and need
  none on the computer. They also check the order in which it is looked for.
- **Crates in area folders are seen.** `load_from_workspace` finds the
  manifests in `crates/<area>/<crate>` and in `crates/<crate>`. For this
  repository that is 101 entries with 79 different upstreams, where it was none:
  `poll` asks GitHub about them again, and `dispatch` gets gaps to work on.
  `CharterV2Gate::read_fill_ratio` finds the crate in both layouts, and the
  prompt names the folder that exists.
- A manifest that cannot be read is named in the log.
- The TDD analyzer takes the crate for the module again, not its area: a test in
  one crate no longer counts for the code of another crate of the area.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- `cave-tdd-check --tests-pass` takes `true` or `false` (`--tests-pass=false`);
  alone it means `true`, as before. `--soft` is known and changes nothing. The CI
  job "TDD-strict gate" uses both, and ended with a usage error.
- The TDD analyzer counts a merge commit for what it changes itself (`git show
  --remerge-diff`, git 2.35 or newer). It took all that the merge brings for one
  commit with tests and code together, and the job is given such a commit for
  every pull request.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
