# Changelog — cave-gitleaks

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The address of the project leads to its repository, `LordGnomish/cave-runtime`.
- `git2` 0.22.0 (libgit2 2.0.0) in place of 0.21.0, for RUSTSEC-2026-0706. The
  affected function, `DiffBinaryFile::data()`, is not used here. The history
  scan reads repositories with SHA-256 object names now, which 0.21 refused to
  open; the findings in other repositories are the same.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
